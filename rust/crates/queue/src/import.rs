//! Turns a parsed NZB into importable files: names from PAR2, segment layouts from yEnc
//! headers, archive members mapped onto volume segments, then filtering, a STAT sample
//! and media checks that fail releases the Arr should replace.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{StreamExt as _, stream};
use infinidysk_archive::crypt::{Derived, Encryption, Kdf};
use infinidysk_archive::{Format, nesting, rar, sevenzip, zip};
use infinidysk_core::crypt::{BLOCK, Cipher, Crypt};
use infinidysk_core::episode::EpisodeTag;
use infinidysk_core::trace::{self, Causes, Probe, Trace};
use infinidysk_core::{
    ArchiveFile, BlobId, ByteRange, Codec, FileMeta, FilePart, MultipartFile, NzbFile, Par2Proof,
    Segment, Segments, Slice, SlicedFile, media, name::fold, repair::Omitted,
};
use infinidysk_db::FirstCheck;
use infinidysk_db::repair::Patched;
use infinidysk_nntp::{ArticleFuture, Articles, Body, Client, Expect, ImportChecks, Workload};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncReadExt as _;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::names::{self, Kind};
use crate::nzb::{self, Nzb};

mod derive;
mod disc;
mod inspect;

pub use inspect::{
    Access, ArchiveSet, ArchiveType, Encrypted, Failure, FailureKind, Inspected, Inspection,
    Inspector, Level, Timings,
};

/// Requests in flight per import for body reads and verification. Existence `STAT`s
/// share the client's check window instead (#812).
const CONCURRENCY: usize = 16;
/// Futures one [`join_all`] runs at once: enough to keep every request slot busy.
const WINDOW: usize = 4 * CONCURRENCY;
/// The bytes PAR2 hashes to identify a file's start.
const HEAD: usize = 16 << 10;
const PAR2_MAGIC: &[u8] = b"PAR2\0PKT";
const PAR2_MAX_BYTES: usize = 32_000_000;
const PAR2_MAX_ARTICLES: usize = 64;
/// Budget across every PAR2 file of a job, for packs that post one index per file.
const PAR2_TOTAL_BYTES: usize = 128_000_000;
const PAR2_TOTAL_ARTICLES: usize = 256;
const STAT_ATTEMPTS: usize = 3;
/// Archive key derivations running at once across all imports: half the cores, at least one,
/// so the rest stay free for playback.
static DERIVATIONS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(derivation_slots()));

fn derivation_slots() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2))
}
/// Requests a first health check expects per file: two random bodies and a box walk; the
/// first segment is usually held already.
const FIRST_CHECK_REQUESTS: usize = 3;
/// Trace events kept per request: a few attempts' steps.
const REQUEST_EVENTS: usize = 64;
/// A video named like a sample and smaller than this fraction of the largest video is dropped.
const SAMPLE_FRACTION: u64 = 5;
/// Time left is not guessed before this share is done and this much time has passed.
const ETA_MIN_PERCENT: u8 = 3;
const ETA_MIN_ELAPSED: Duration = Duration::from_secs(5);
const ETA_MAX: Duration = Duration::from_hours(24);

/// What an import attempt is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Starting,
    Headers,
    Par2,
    Layouts,
    Archives,
    Checking,
    Verifying,
    Saving,
}

impl Step {
    const ALL: [Self; 8] = [
        Self::Starting,
        Self::Headers,
        Self::Par2,
        Self::Layouts,
        Self::Archives,
        Self::Checking,
        Self::Verifying,
        Self::Saving,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Starting => "Starting",
            Self::Headers => "Reading file headers",
            Self::Par2 => "Reading PAR2",
            Self::Layouts => "Measuring files",
            Self::Archives => "Reading archives",
            Self::Checking => "Checking articles",
            Self::Verifying => "Verifying media",
            Self::Saving => "Saving",
        }
    }
}

/// How far one import attempt got: provider requests answered against an estimate that
/// each step revises once it knows its own work.
#[derive(Debug)]
pub struct Progress {
    started: Instant,
    answered: AtomicU64,
    issued: AtomicU64,
    /// Global download slots this attempt's requests hold right now.
    held: Arc<AtomicUsize>,
    /// Existence checks queued for a slot of the client's check window.
    waiting: AtomicUsize,
    expected: AtomicU64,
    step: AtomicU8,
    /// Highest percent reported, so the shown value never goes back.
    shown: AtomicU8,
    /// Article bodies received, and their decoded bytes.
    bodies: AtomicU64,
    body_bytes: AtomicU64,
    /// Volumes whose sizes came from the first and the last article, and those read whole.
    quick: AtomicU64,
    measured: [AtomicU64; 3],
}

/// Why a volume was read whole instead of from its first and last article.
#[derive(Debug, Clone, Copy)]
enum Measured {
    /// The NZB lists an article more than once.
    Repeated,
    /// The last article did not confirm the size the first one implies.
    Tail,
    /// No size to check the last article against: another offset than 0 or no known length.
    Geometry,
}

/// What the planner read of the providers' articles; the summary of an inspection (#957).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reads {
    /// Article bodies received, and their decoded bytes.
    pub bodies: u64,
    pub bytes: u64,
    /// Volumes laid out from their first and last article.
    pub quick_volumes: u64,
    /// Volumes read whole, by why: a repeated article, a last article that did not fit,
    /// a size that could not be checked.
    pub measured_repeated: u64,
    pub measured_tail: u64,
    pub measured_geometry: u64,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            answered: AtomicU64::new(0),
            issued: AtomicU64::new(0),
            held: Arc::default(),
            waiting: AtomicUsize::new(0),
            expected: AtomicU64::new(0),
            step: AtomicU8::new(Step::Starting as u8),
            shown: AtomicU8::new(0),
            bodies: AtomicU64::new(0),
            body_bytes: AtomicU64::new(0),
            quick: AtomicU64::new(0),
            measured: Default::default(),
        }
    }
}

/// A point-in-time view of [`Progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    /// 0 to 99; 100 is only reached by finishing.
    pub percent: u8,
    pub step: Step,
    /// Time left, once there is enough to go on.
    pub eta: Option<Duration>,
    /// Provider requests answered so far. While it and `step` stay the same, the import
    /// stands still.
    pub answered: u64,
}

impl Progress {
    /// What the planner has read so far.
    pub fn reads(&self) -> Reads {
        let at = |i: usize| self.measured[i].load(Ordering::Relaxed);
        Reads {
            bodies: self.bodies.load(Ordering::Relaxed),
            bytes: self.body_bytes.load(Ordering::Relaxed),
            quick_volumes: self.quick.load(Ordering::Relaxed),
            measured_repeated: at(Measured::Repeated as usize),
            measured_tail: at(Measured::Tail as usize),
            measured_geometry: at(Measured::Geometry as usize),
        }
    }

    /// Provider requests answered so far.
    pub fn answered(&self) -> u64 {
        self.answered.load(Ordering::Relaxed)
    }

    /// Provider requests issued but not answered yet.
    pub fn in_flight(&self) -> u64 {
        self.issued
            .load(Ordering::Relaxed)
            .saturating_sub(self.answered.load(Ordering::Relaxed))
    }

    /// Global download slots held by requests in flight; a request still waiting for a
    /// slot holds none.
    pub fn held(&self) -> usize {
        self.held.load(Ordering::Relaxed)
    }

    /// Whether the import only waits for its turn in the check window: some of its checks
    /// are queued and none is out at a provider, so no answer is due and none is hung.
    pub fn only_waiting_for_check(&self) -> bool {
        self.waiting.load(Ordering::Relaxed) > 0 && self.in_flight() == 0
    }

    /// Counts a body received from a provider.
    fn count_body(&self, bytes: usize) {
        self.bodies.fetch_add(1, Ordering::Relaxed);
        self.body_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    fn request(&self) {
        let issued = self.issued.fetch_add(1, Ordering::Relaxed) + 1;
        self.expected.fetch_max(issued, Ordering::Relaxed);
    }

    fn answer(&self) {
        self.answered.fetch_add(1, Ordering::Relaxed);
    }

    /// A probe expanded one file's layout check to its remaining articles.
    fn expect_more(&self, requests: usize) {
        self.expected.fetch_add(requests as u64, Ordering::Relaxed);
    }

    /// Enters `step`, expecting `remaining` more requests after those already sent.
    pub fn plan(&self, step: Step, remaining: usize) {
        self.step.store(step as u8, Ordering::Relaxed);
        let issued = self.issued.load(Ordering::Relaxed);
        self.expected
            .store(issued + remaining as u64, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Snapshot {
        let step = Step::ALL[usize::from(self.step.load(Ordering::Relaxed))];
        let expected = self.expected.load(Ordering::Relaxed).max(1);
        let answered = self.answered();
        let now = u8::try_from(answered.min(expected) * 100 / expected).map_or(99, |p| p.min(99));
        let percent = self.shown.fetch_max(now, Ordering::Relaxed).max(now);
        let elapsed = self.started.elapsed();
        let eta = (percent >= ETA_MIN_PERCENT && elapsed >= ETA_MIN_ELAPSED).then(|| {
            elapsed
                .mul_f64(f64::from(100 - percent) / f64::from(percent))
                .min(ETA_MAX)
        });
        Snapshot {
            percent,
            step,
            eta,
            answered,
        }
    }
}

/// Requests the article sample and the media checks take.
fn checks(segments: usize, media: usize, percent: u8) -> usize {
    media::import_sample_len(segments, percent) + 2 * media
}

/// What an import checks beyond the fixed policy.
#[derive(Debug, Clone)]
pub struct Rules {
    /// Share of segments the existence sample probes.
    pub check_percent: u8,
    /// Verify decoded offsets even when the first and last articles fit.
    pub verify_article_offsets: bool,
    /// Extra filename globs to drop.
    pub blocklist: Vec<String>,
    /// Media kinds the Arrs owning each lowercased category import.
    pub owners: HashMap<String, Vec<media::Kind>>,
    /// Whether compressed archive members (ZIP deflate today) may stream; when off they
    /// fail the import with the stored-only reason.
    pub stream_compressed: bool,
    /// Workload the import's provider requests run under; the on-the-fly archive
    /// inspection of a direct play sets `Workload::Stream` so it is not starved by
    /// background work.
    pub workload: Workload,
    /// Read only the first two and the last volume of a long stored RAR5 set and derive
    /// the ones between, for a reader to check as it reaches them (#1217). Only for
    /// direct play, which holds the result in memory.
    pub derive_volumes: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            check_percent: media::SAMPLE_PERCENT,
            verify_article_offsets: false,
            blocklist: Vec::new(),
            owners: HashMap::new(),
            stream_compressed: true,
            workload: Workload::Queue,
            derive_volumes: false,
        }
    }
}

/// One file to create under the job directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// Sanitized path components below the job directory.
    pub path: Vec<String>,
    pub meta: FileMeta,
    pub origin: Origin,
}

/// What gave an output its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    /// The PAR2 index, matched by the hash of the file's first 16 KB.
    Par2,
    /// The NZB subject.
    Subject,
    /// A RAR or 7z header.
    ArchiveHeader,
}

/// How the planner found an output; an inspection reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    pub source: NameSource,
    /// The inspected archive set it is a member of; always `None` in an import.
    pub set: Option<usize>,
}

/// What an import found.
#[derive(Debug)]
pub enum Imported {
    Files {
        outputs: Vec<Output>,
        /// First health checks by output index.
        checks: Vec<Option<FirstCheck>>,
    },
    /// The job holds this NZB file in place of a release, as posted (plain, gzip or bzip2).
    Nzb(Vec<u8>),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Providers could not answer; the job should be retried later.
    #[error("providers unavailable: {0}")]
    Retry(#[source] infinidysk_nntp::Error),
    /// Articles are gone on every provider.
    #[error("{0}")]
    Missing(String),
    /// An archive is encrypted and the job has no password, or a wrong one.
    #[error("{0}")]
    Password(String),
    /// Archive content that cannot be streamed with any password.
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Failed(String),
    /// A capability or configuration failure that PAR2 cannot fix.
    #[error("{0}")]
    Unrepairable(String),
    /// An inspection reached one of its limits; an import has none.
    #[error("{0}")]
    Limit(&'static str),
}

fn failed(msg: impl Into<String>) -> Error {
    Error::Failed(msg.into())
}

fn missing(name: &str) -> Error {
    Error::Missing(format!(
        "Missing articles: {name} has segments missing on every provider. \
         The NZB is likely taken down or expired."
    ))
}

fn misplaced(name: &str) -> Error {
    Error::Missing(format!(
        "{name}: no provider has a segment posted where the layout puts it"
    ))
}

fn lacks(name: &str) -> Error {
    Error::Missing(format!("{name}: the NZB lacks segments of this file"))
}

/// Runs a file's first health check within its import.
pub trait Verifier: Send + Sync {
    /// The first health check of `output`, posted at `posted` (Unix ms), reading through
    /// `articles`; `None` when the file gets none. Confirmed damage is
    /// [`Error::Missing`], a provider failure [`Error::Retry`].
    fn verify<'a>(
        &'a self,
        articles: &'a dyn Articles,
        output: &'a Output,
        posted: Option<i64>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<FirstCheck>, Error>> + Send + 'a>>;
}

/// A file's first article: where yEnc places it. The job keeps its bytes.
#[derive(Clone)]
struct First {
    /// The entry that supplied byte zero, in the original NZB listing.
    index: usize,
    body: Body,
    /// Set when placement may compare this article without reading it again.
    digest: Option<[u8; 32]>,
}

impl First {
    fn keep(job: &Job, id: String, body: Body, index: usize, verify: bool) -> Self {
        let digest = (index != 0 || verify).then(|| digest(&body.data));
        job.bodies().insert(
            id,
            Held {
                offset: body.offset,
                data: body.data.clone(),
            },
        );
        Self {
            index,
            body,
            digest,
        }
    }

    fn placed(&self) -> Placed {
        Placed {
            offset: self.body.offset,
            len: self.body.data.len() as u64,
            digest: self.digest,
            file_size: self.body.file_size,
            total: self.body.total,
        }
    }
}

/// One NZB file entry.
struct Input {
    name: String,
    source: NameSource,
    kind: Kind,
    /// The archive format `detect` found in the first article, when it is one.
    format: Option<Format>,
    ids: Vec<String>,
    first: Option<First>,
    /// Hash of the first 16 KB, when they were read.
    hash_16k: Option<infinidysk_par2::Id>,
    proof: Option<Par2Proof>,
    /// The length an intact PAR2 packet gives the file when a rescan budget stopped it from
    /// binding a proof. It only confirms where the posted segments end; nothing is stored.
    length_hint: Option<u64>,
}

/// A file read through its segments: a posted file, or an archive member that is itself
/// an archive.
struct Volume {
    name: String,
    parts: Vec<FilePart>,
    /// Where each part's bytes start in the volume.
    starts: Vec<u64>,
    /// Set when the parts hold ciphertext; reads return plaintext.
    crypt: Option<Crypt>,
    /// Set instead of `crypt` when the parts hold several CBC chains.
    slices: Vec<Chain>,
    /// Its NZB entry lists a part number twice, so it can mix the articles of two uploads.
    disputed: bool,
}

/// One slice of a sliced file as the importer reads it.
#[derive(Clone)]
struct Chain {
    /// Plaintext offset in the file where the slice's bytes start.
    start: u64,
    /// Posted offset of the slice's first ciphertext block.
    at: u64,
    crypt: Crypt,
    skip: u64,
}

/// What a job keeps of an article body: the whole decoded body and where yEnc places it in
/// its posted file. An id listed twice can name another part on another provider, so a body
/// serves only this place.
struct Held {
    /// Where yEnc places the body in its posted file.
    offset: u64,
    data: Bytes,
}

/// What reads through the planned layouts said about them, kept across the passes of one
/// import.
#[derive(Default)]
struct Conflicts {
    /// Reads through a planned layout that found only copies at another offset.
    misplaced: HashMap<String, HashSet<u64>>,
    /// NZB files to measure on every subsequent pass.
    remeasure: HashSet<usize>,
    /// NZB files whose byte zero came from a later listed entry.
    displaced: HashMap<usize, usize>,
    /// A fresh random spot check must not hide a separate BODY failure.
    other_failure: bool,
}

/// One import's access to the providers. A request's budget slot is the download permit
/// its transport ticket carries, so a cancelled attempt's draining requests keep their
/// slots and count against the next attempt.
struct Job {
    client: Arc<Client>,
    source: Option<(BlobId, i64)>,
    /// A PAR2 repair may follow; an inner NZB has one but no `source`.
    repair: bool,
    /// Listed articles a stored repair of this NZB rebuilds.
    rebuilt: Patched,
    /// Full offset verification applies to imports only. Dry runs keep their own budget.
    verify_article_offsets: bool,
    progress: Arc<Progress>,
    /// Extra filename globs to drop.
    blocklist: Vec<String>,
    /// Whether compressed archive members may stream.
    stream_compressed: bool,
    /// Workload the job's provider requests run under.
    workload: Workload,
    /// Validated bodies by message-id: first and last segments and archive headers, read
    /// again by later steps.
    bodies: Mutex<HashMap<String, Held>>,
    /// Last articles and pair probes whose sizes were inferred after a missing or corrupt
    /// BODY; [`check_articles`] fails or drops only the outputs that use them.
    unavailable_tails: Mutex<HashSet<String>>,
    conflicts: Mutex<Conflicts>,
    /// Archive password from the NZB name or its metadata.
    password: Option<String>,
    /// Keys derived from `password`, once per KDF: volumes of a set share one salt.
    keys: Mutex<HashMap<Kdf, Arc<tokio::sync::OnceCell<Derived>>>>,
    /// Request time by what it waited on.
    waits: Mutex<Causes>,
    /// Set for a dry run: the inspection's budget and what the planner saw.
    inspection: Option<Arc<inspect::Run>>,
}

impl Job {
    fn blocks(&self, name: &str) -> bool {
        names::is_blocked(name, &self.blocklist)
    }

    fn bodies(&self) -> MutexGuard<'_, HashMap<String, Held>> {
        self.bodies.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unavailable_tails(&self) -> MutexGuard<'_, HashSet<String>> {
        self.unavailable_tails
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn conflicts(&self) -> MutexGuard<'_, Conflicts> {
        self.conflicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks the files whose planned place a read disproved for measurement and forgets
    /// what this pass held. A shared ID can be correct at another offset in a different
    /// file. Only a newly implicated file warrants another pass.
    fn replan(&self, nzb: &Nzb) -> bool {
        let mut conflicts = self.conflicts();
        let mut bodies = self.bodies();
        let before = conflicts.remeasure.len();
        for (i, file) in nzb.files.iter().enumerate() {
            let index = conflicts.displaced.get(&i).copied().unwrap_or(0);
            let Some(first) = bodies.get(&file.segments[index].id) else {
                continue;
            };
            let part = first.data.len() as u64;
            if file.segments.iter().enumerate().any(|(index, segment)| {
                conflicts
                    .misplaced
                    .get(&segment.id)
                    .is_some_and(|offsets| offsets.contains(&(index as u64 * part)))
            }) {
                conflicts.remeasure.insert(i);
            }
        }
        if conflicts.remeasure.len() == before {
            return false;
        }
        conflicts.misplaced.clear();
        conflicts.other_failure = false;
        bodies.clear();
        drop(bodies);
        drop(conflicts);
        self.unavailable_tails().clear();
        true
    }

    /// Traces a request from now until [`Job::done`]. Its slot is taken by the transport
    /// ticket inside the client, not here, so it outlives a cancelled attempt while the
    /// request drains.
    fn slot(progress: &Progress) -> Probe {
        let probe = Probe {
            trace: Some(Arc::new(Trace::new(REQUEST_EVENTS))),
            wait: None,
            watch: None,
            segment: 0,
            hedge: false,
            size: 0,
            held: Some(Arc::clone(&progress.held)),
        };
        probe.step(trace::Step::Queued);
        probe.step(trace::Step::Budgeted);
        probe
    }

    fn done(&self, probe: &Probe) {
        if let Some(trace) = &probe.trace {
            let (records, _) = trace.records();
            self.waits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .add_waits(&records);
        }
    }
}

/// A [`Verifier`]'s requests, within the job's budget and progress, reusing the bodies
/// earlier steps verified.
impl Articles for Job {
    fn stat<'a>(&'a self, id: &'a str) -> ArticleFuture<'a, ()> {
        Box::pin(async move {
            let probe = Self::slot(&self.progress);
            self.progress.request();
            let found = self.client.stat(id, self.workload, Some(&probe)).await;
            self.progress.answer();
            self.done(&probe);
            found
        })
    }

    fn body<'a>(&'a self, id: &'a str, expect: Option<Expect>) -> ArticleFuture<'a, Bytes> {
        Box::pin(async move {
            let cached = self
                .bodies()
                .get(id)
                .filter(|held| expect.is_none_or(|e| e.admits(held.offset, held.data.len() as u64)))
                .map(|held| held.data.clone());
            if let Some(data) = &cached
                && !self
                    .client
                    .may_repair(infinidysk_nntp::RepairKey::Article(id))
            {
                return Ok(data.clone());
            }
            let probe = Self::slot(&self.progress);
            self.progress.request();
            let body = async {
                if let Some(data) = cached {
                    let repair = match self.client.repaired(id, None).await {
                        // The cached copy came from a provider, which the damaged file
                        // cannot overrule.
                        Err(infinidysk_nntp::Error::DamagedRepair(_)) => None,
                        other => other?,
                    };
                    return Ok(repair
                        .filter(|b| expect.is_none_or(|e| e.admits_body(b)))
                        .map_or(data, |b| b.data));
                }
                let body = if self.inspected() {
                    self.client
                        .body_unremembered(id, self.workload, Some(&probe), expect)
                        .await?
                } else {
                    self.client
                        .body_with(id, self.workload, Some(&probe), None, expect)
                        .await?
                };
                self.progress.count_body(body.data.len());
                Ok(body.data)
            }
            .await;
            self.progress.answer();
            self.done(&probe);
            // Archive and readiness reads propagate this error. A verifier's
            // container walk can instead count the read as inconclusive.
            if let (Err(infinidysk_nntp::Error::Placement(p)), Some(expected)) = (&body, expect)
                && p.agree
                && (expected.offset != p.offset
                    || p.decoded.is_some_and(|len| !expected.admits(p.offset, len)))
            {
                self.conflicts()
                    .misplaced
                    .entry(id.to_owned())
                    .or_default()
                    .insert(expected.offset);
            } else if body.is_err() {
                self.conflicts().other_failure = true;
            }
            body
        })
    }

    fn repair_source(&self) -> Option<(BlobId, i64)> {
        self.source
    }

    fn omitted<'a>(&'a self, key: &'a Omitted) -> ArticleFuture<'a, Bytes> {
        Box::pin(async move {
            if self.source != Some((key.nzb, key.generation)) {
                return Err(infinidysk_nntp::Error::NotFound);
            }
            let probe = Self::slot(&self.progress);
            self.progress.request();
            let body = self.client.repaired_omitted(key).await;
            self.progress.answer();
            self.done(&probe);
            body?
                .map(|body| body.data)
                .ok_or(infinidysk_nntp::Error::NotFound)
        })
    }
}

/// One attempt's access to the providers; with `inspection` it is a dry run.
#[allow(clippy::too_many_arguments, reason = "the parts of one `Job`")]
fn job(
    client: &Arc<Client>,
    rules: &Rules,
    password: Option<&str>,
    progress: Arc<Progress>,
    inspection: Option<Arc<inspect::Run>>,
    source: Option<(BlobId, i64)>,
    repair: bool,
    rebuilt: Patched,
) -> Arc<Job> {
    Arc::new(Job {
        rebuilt,
        client: Arc::clone(client),
        source,
        repair,
        verify_article_offsets: rules.verify_article_offsets && inspection.is_none(),
        progress,
        blocklist: rules.blocklist.clone(),
        stream_compressed: rules.stream_compressed,
        workload: rules.workload,
        bodies: Mutex::default(),
        unavailable_tails: Mutex::default(),
        conflicts: Mutex::default(),
        password: password.map(str::to_owned),
        keys: Mutex::default(),
        waits: Mutex::default(),
        inspection,
    })
}

/// What a file is by its name and its first bytes, with the archive format those bytes show.
/// `is_par2`: the bytes prove a PAR2 posting that no PAR2 index protects as a source.
fn classify(kind: Kind, head: &[u8], is_par2: bool) -> (Kind, Option<Format>) {
    let detected = infinidysk_archive::detect(head);
    let signed_archive = matches!(detected, Some(Format::Rar4 | Format::Rar5 | Format::Zip));
    if is_par2
        && !(matches!(kind, Kind::Rar { .. } | Kind::Zip { .. }) && signed_archive)
        && matches!(
            kind,
            Kind::Rar { .. } | Kind::Zip { .. } | Kind::SevenZip { volume: 0, .. } | Kind::Plain
        )
    {
        return (Kind::Par2, None);
    }
    // A volume keeps its kind when its signature confirms it.
    let keeps = matches!(
        (&kind, detected),
        (Kind::Rar { .. }, Some(Format::Rar4 | Format::Rar5))
            | (Kind::Zip { .. }, Some(Format::Zip))
    );
    match (kind, detected) {
        (kind, f) if keeps => (kind, f),
        (Kind::Rar { .. } | Kind::Zip { .. }, _) => (Kind::Plain, None),
        (Kind::Plain, f @ Some(Format::Rar4 | Format::Rar5)) => (
            Kind::Rar {
                set: String::new(),
                volume: u32::MAX,
            },
            f,
        ),
        (Kind::Plain, f @ Some(Format::Zip)) => (Kind::Zip { set: String::new() }, f),
        (kind, _) => (kind, None),
    }
}

/// The files of `nzb` before filtering and naming: first articles, PAR2 names, segment
/// layouts, then archive members, with the missing-data error of any dropped sidecar.
/// `at` gets the time each step ended; `percent` only sizes the progress estimate.
async fn plan(
    job: &Arc<Job>,
    nzb: &Nzb,
    percent: u8,
    started: Instant,
    at: &mut Timings,
    omitted: &[Omitted],
) -> Result<(Vec<Output>, Option<Error>), Error> {
    let mut disputed: Vec<_> = nzb
        .files
        .iter()
        .map(|f| disputed(job, &f.segments))
        .collect();
    let data: Vec<_> = (0..nzb.files.len())
        .filter(|&i| names::classify(nzb.files[i].name()) != Kind::Par2)
        .collect();
    let layout_requests = |i: usize, displaced: bool| {
        let segments = nzb.files[i].segments.len();
        if job.verify_article_offsets || displaced {
            segments.saturating_sub(1)
        } else {
            usize::from(segments > 1) + disputed[i].len()
        }
    };
    let rest = data
        .iter()
        .map(|&i| layout_requests(i, false))
        .sum::<usize>()
        + checks(
            data.iter().map(|&i| nzb.files[i].segments.len()).sum(),
            data.iter()
                .filter(|&&i| media::kind(nzb.files[i].name()).is_some())
                .count()
                .max(1),
            percent,
        );
    job.progress.plan(Step::Headers, nzb.files.len() + rest);
    let headers = join_all(nzb.files.iter().enumerate().map(|(i, f)| {
        let job = Arc::clone(job);
        let index = job.conflicts().displaced.get(&i).copied().unwrap_or(0);
        let id = f.segments[index].id.clone();
        // Recovering a later header can require placing every article of a
        // source file. Inspection stops at the first listed ID.
        let next = f
            .segments
            .get(index + 1)
            .filter(|s| !job.inspected() && s.id != id)
            .map(|s| s.id.clone());
        let verify = job.verify_article_offsets || !disputed[i].is_empty();
        async move { header(&job, id, next, index, verify).await }
    }))
    .await;
    let (firsts, misplaced): (Vec<_>, Vec<_>) = headers.into_iter().collect::<Result<_, _>>()?;
    at.headers = Some(started.elapsed());

    job.progress.plan(Step::Par2, rest);
    let Par2Files {
        files: par2,
        limited: par2_limited,
        parity,
        split_hashes,
        nonuniform,
        complete: par2_complete,
    } = read_par2(job, nzb, &firsts).await?;
    at.par2 = Some(started.elapsed());
    // A short first article cannot identify a protected file on its own.
    // On retry only, allow a unique candidate and check the assembled prefix
    // against its PAR2 hash before exposing the volume.
    let mut retry_lengths = HashMap::new();
    let mut repairs = HashMap::new();
    for key in omitted {
        repairs
            .entry((key.set, key.file, key.file_length))
            .or_insert_with(Vec::new)
            .push(*key);
        retry_lengths.insert(key.file_length, 0usize);
    }
    if !omitted.is_empty() {
        for first in firsts.iter().flatten() {
            if let Some(count) = retry_lengths.get_mut(&first.body.file_size) {
                *count += 1;
            }
        }
    }
    let mut inputs: Vec<Input> = nzb
        .files
        .iter()
        .zip(firsts)
        .enumerate()
        .map(|(i, (file, first))| {
            let hash_16k = first.as_ref().map(|first| &first.body).and_then(|b| {
                let whole_16k = b.data.len() >= HEAD
                    || b.data.len() as u64 == b.file_size
                    // Below 16 KiB the hash covers the whole source, so a match
                    // outweighs a higher posted part count.
                    || (b.file_size == 0 && file.segments.len() == 1);
                if b.offset == 0 && whole_16k {
                    Some(infinidysk_par2::hash_16k(&b.data))
                } else {
                    split_hashes.get(&i).copied()
                }
            });
            let matched = first
                .as_ref()
                .zip(hash_16k)
                .and_then(|(first, hash)| {
                    let b = &first.body;
                    let bytes = file.bytes();
                    let mut matches = par2.iter().filter(|(set, _, f)| {
                        // A short duplicate can leave the listing smaller than the
                        // source. A committed gap and matching headers establish its length.
                        f.hash_16k == hash
                            && ((f.length <= bytes && f.length * 100 >= bytes * 95)
                                || (b.file_size == f.length
                                    && set.is_some_and(|id| {
                                        repairs.contains_key(&(id, f.id, f.length))
                                    })))
                    });
                    let candidate = matches.next()?;
                    let others: Vec<_> = matches.collect();
                    // Disagreeing candidates still name the file. A proof binds only when every
                    // candidate carries the same one, and
                    // prefix matching cannot choose between recovery sets.
                    let agreed = !par2_limited
                        && others
                            .iter()
                            .all(|other| (other.1, &other.2) == (candidate.1, &candidate.2));
                    let set = candidate
                        .0
                        .filter(|_| others.iter().all(|other| *other == candidate));
                    // A budget-limited scan cannot show that no conflicting description was
                    // skipped, so no proof binds. The length still counts as a hint: the posted
                    // segments end exactly there, and a description hidden elsewhere cannot
                    // move bytes that are already in place.
                    let hint = (par2_limited
                        && others.iter().all(|o| o.2.length == candidate.2.length))
                    .then_some(candidate.2.length);
                    Some((set, candidate.1, &candidate.2, agreed, hint))
                })
                .or_else(|| {
                    let b = &first.as_ref()?.body;
                    if omitted.is_empty()
                        || par2_limited
                        || hash_16k.is_some()
                        || b.offset != 0
                        || retry_lengths.get(&b.file_size) != Some(&1)
                    {
                        return None;
                    }
                    let mut candidates = par2.iter().filter(|(_, _, f)| f.length == b.file_size);
                    let (Some((Some(set), size, f)), None) = (candidates.next(), candidates.next())
                    else {
                        return None;
                    };
                    repairs.contains_key(&(*set, f.id, f.length)).then_some((
                        Some(*set),
                        *size,
                        f,
                        true,
                        None,
                    ))
                });
            let name =
                matched.map_or_else(|| file.name().to_owned(), |(_, _, f, _, _)| f.name.clone());
            let (kind, format) = match (
                names::classify(&name),
                first.as_ref().map(|first| &first.body),
            ) {
                (Kind::Par2, _) => (Kind::Par2, None),
                (kind, None) => (kind, None),
                (kind, Some(b)) => {
                    // A misnamed or obfuscated PAR2 posting stays out of the library, unless
                    // a PAR2 index describes this very file (a protected source whose bytes
                    // merely contain PAR2 packets).
                    let protected = matched.is_some()
                        || (parity[i]
                            && hash_16k.is_some_and(|hash| {
                                par2.iter().any(|(_, _, f)| {
                                    f.hash_16k == hash
                                        && names::classify(&f.name) != Kind::Par2
                                        && (f.length == b.file_size
                                            || (file.segments.len() == 1
                                                && f.length == b.data.len() as u64))
                                })
                            }));
                    let is_par2 = parity[i] && !protected;
                    classify(kind, &b.data, is_par2)
                }
            };
            Input {
                name,
                source: if matched.is_some() {
                    NameSource::Par2
                } else {
                    NameSource::Subject
                },
                kind,
                format,
                ids: file.segments.iter().map(|s| s.id.clone()).collect(),
                first,
                hash_16k,
                proof: matched.and_then(|(set_id, slice_size, f, agreed, _)| {
                    agreed.then(|| proof(set_id, slice_size, f)).flatten()
                }),
                length_hint: matched.and_then(|(.., hint)| hint),
            }
        })
        .collect();

    // The first listed ID may be a later part. A repaired header has no
    // message ID, so never cache it under that ID (or a shared empty ID).
    let mut recovered = HashMap::new();
    let mut headers: HashMap<_, _> = omitted
        .iter()
        .filter(|k| k.range.start == 0)
        .map(|k| ((k.set, k.file, k.file_length), k))
        .collect();
    if !headers.is_empty() {
        for (i, input) in inputs.iter_mut().enumerate() {
            // A provider may now have part one. If its prefix claims a
            // repaired source, verify that posting just as strictly.
            let claims_header = input.proof.as_ref().is_some_and(|p| {
                p.set_id
                    .is_some_and(|set| headers.contains_key(&(set, p.file_id, p.file_length)))
            });
            // A displaced header may belong to a repaired posting even when
            // its prefix did not bind a proof. Keep the original recovery path.
            let unbound =
                input.proof.is_none() && input.first.as_ref().is_some_and(|first| first.index != 0);
            if input.kind == Kind::Par2 || (input.first.is_some() && !claims_header && !unbound) {
                continue;
            }
            // A blocked subject may hide wanted media. Preserve transient
            // errors before filtering and leave missing sidecars to layout.
            let result = match recovered_first(job, input, &par2, omitted).await {
                Ok((volume, head)) => {
                    input.name.clone_from(&volume.name);
                    (input.kind, input.format) = match names::classify(&input.name) {
                        // A verified standalone 7z can have two opaque names.
                        Kind::Plain
                            if infinidysk_archive::detect(&head) == Some(Format::SevenZip) =>
                        {
                            let set = input.name.clone();
                            (Kind::SevenZip { set, volume: 0 }, None)
                        }
                        kind => classify(kind, &head, false),
                    };
                    input.source = NameSource::Par2;
                    Ok(volume)
                }
                // The header repair can belong to another file. Still place
                // this listing, and require every committed repair below.
                Err(Error::Missing(_)) if unbound => continue,
                Err(error @ Error::Missing(_)) => Err(error),
                Err(error) => return Err(error),
            };
            recovered.insert(i, result);
        }
    }
    let wanted: Vec<usize> = (0..inputs.len())
        .filter(|&i| {
            let input = &inputs[i];
            match input.kind {
                Kind::Par2 => false,
                Kind::Plain => !job.blocks(&input.name),
                _ => true,
            }
        })
        .collect();
    // A prefix can match more than one posting. Do not assign the same
    // committed omission to whichever file happened to be listed first.
    if !repairs.is_empty() {
        let mut claimed = HashSet::new();
        for &i in &wanted {
            let proof = match recovered.get(&i) {
                Some(Ok(volume)) => &volume.parts[0].proof,
                _ => &inputs[i].proof,
            };
            if let Some(proof) = proof
                && let Some(set) = proof.set_id
            {
                let key = (set, proof.file_id, proof.file_length);
                if repairs.contains_key(&key) && !claimed.insert(key) {
                    return Err(lacks(&inputs[i].name));
                }
                // A prefix match alone cannot account for a missing file.
                if matches!(recovered.get(&i), Some(Ok(_))) {
                    headers.remove(&key);
                }
            }
        }
    }
    let wanted_media = wanted
        .iter()
        .filter(|&&i| media::kind(&inputs[i].name).is_some())
        .count()
        .max(1);
    let wanted_segments: usize = wanted.iter().map(|&i| inputs[i].ids.len()).sum();
    let downstream = checks(wanted_segments, wanted_media, percent);
    let displaced = |i: usize| {
        inputs[i]
            .first
            .as_ref()
            .is_some_and(|first| first.index != 0)
            || job.conflicts().displaced.contains_key(&i)
    };
    job.progress.plan(
        Step::Layouts,
        wanted
            .iter()
            .map(|&i| layout_requests(i, displaced(i)))
            .sum::<usize>()
            + downstream,
    );
    // A later pass must not trust the listed order even if another provider
    // now serves a fitting copy at the first ID.
    let remeasure = {
        let mut conflicts = job.conflicts();
        for &i in &wanted {
            let index = inputs[i].first.as_ref().map_or(0, |first| first.index);
            if index != 0 || conflicts.displaced.contains_key(&i) {
                conflicts.displaced.insert(i, index);
                conflicts.remeasure.insert(i);
            }
        }
        conflicts.remeasure.clone()
    };
    // Files holding a repair that no PAR2 description can prove.
    let mut unproven = HashSet::new();
    let layouts = join_all(wanted.iter().map(|&i| {
        let job = Arc::clone(job);
        let input = &inputs[i];
        let (name, ids, first, proof, hint) = (
            input.name.clone(),
            input.ids.clone(),
            input.first.clone(),
            input.proof.clone(),
            input.length_hint,
        );
        let gap = nzb.files[i].gap;
        let probes = Probes {
            pairs: if job.verify_article_offsets {
                Vec::new()
            } else {
                suspects(&nzb.files[i].segments)
            },
            disputed: std::mem::take(&mut disputed[i]),
        };
        let conflict = nonuniform.contains(&i) || remeasure.contains(&i);
        // RAR headers say how much of each volume the members use, so a volume cut short
        // fails when its sets are read.
        let archive = matches!(input.kind, Kind::Rar { .. });
        let repairs = proof
            .as_ref()
            .and_then(|p| repairs.remove(&(p.set_id?, p.file_id, p.file_length)))
            .unwrap_or_default();
        let recovered = recovered.remove(&i);
        // Only a checked file takes repairs, and a PAR2 description is what checks it. A
        // first article below 16 KiB, or one changed since the repair, binds no proof;
        // the posted size then picks the description.
        // The PAR2 files the stored repairs of these listed articles were computed from.
        let saved: Vec<_> = ids
            .iter()
            .filter_map(|id| job.rebuilt.get(id))
            .flatten()
            .collect();
        let repaired = !repairs.is_empty() || !saved.is_empty();
        let length = first.as_ref().map(|first| first.body.file_size);
        let sized: Vec<_> = par2
            .iter()
            .filter(|(set, _, f)| set.is_some() && Some(f.length) == length)
            .collect();
        // A saved repair names its file; a set ID left unproven does not hide it.
        let kept = par2.iter().find_map(|(set, size, f)| {
            let &&(of, _) = saved
                .iter()
                .find(|&&&(of, id)| id == f.id && set.is_none_or(|set| set == of))?;
            Some((of, *size, f.clone()))
        });
        let found = match &proof {
            Some(p) => par2
                .iter()
                .find(|(set, _, f)| (*set, f.id, f.length) == (p.set_id, p.file_id, p.file_length)),
            None => match sized[..] {
                [only] => Some(only),
                _ => sized.iter().copied().find(|(_, _, f)| f.name == name),
            },
        };
        let described = if saved.is_empty() {
            found
                .filter(|_| repaired)
                .and_then(|(set, size, f)| Some(((*set)?, *size, f.clone())))
        } else {
            kept
        };
        let unchecked = recovered.is_none()
            && repaired
            && described.is_none()
            && (!saved.is_empty() || par2.is_empty() || sized.len() > 1);
        // A repaired video or archive that fails the check is no sidecar to drop.
        let wanted_file = described.as_ref().is_some_and(|(.., f)| {
            media::kind(&f.name).is_some() || names::classify(&f.name) != Kind::Plain
        });
        if unchecked || wanted_file {
            unproven.insert(i);
        }
        let misplaced = misplaced[i];
        async move {
            if let Some(result) = recovered {
                return result;
            }
            if unchecked {
                return Err(lacks(&name));
            }
            let Some(first) = first else {
                return Err(if misplaced {
                    lacks(&name)
                } else {
                    missing(&name)
                });
            };
            if let Some((set, size, file)) = described {
                let header = first.body.data.clone();
                let described = (set, size, &file);
                let (bodies, head) = (Vec::new(), (header, 0));
                let (mut volume, _) = verified(
                    &job,
                    &name,
                    &ids,
                    first.body,
                    first.index,
                    head,
                    bodies,
                    described,
                    &repairs,
                )
                .await?;
                // A proof already gave the input the description's name.
                volume.name = name;
                return Ok(volume);
            }
            layout(
                &job,
                name,
                (ids, &probes),
                first,
                (proof, hint),
                (gap, conflict),
                archive,
            )
            .await
        }
    }))
    .await;
    let layouts_at = started.elapsed();
    let mut volumes: BTreeMap<usize, Volume> = BTreeMap::new();
    let mut lost_files = Vec::new();
    for (&i, layout) in wanted.iter().zip(layouts) {
        let sizeless = inputs[i]
            .first
            .as_ref()
            .is_some_and(|first| first.body.file_size == 0);
        let layout = match layout {
            Ok(volume) if sizeless => check_length(job, &volume, &par2).await.map(|()| volume),
            layout => layout,
        };
        match layout {
            Ok(mut volume) => {
                volume.disputed = nzb.files[i].segments.iter().any(|s| s.disputed);
                volumes.insert(i, volume);
            }
            // Media files and archive volumes fail the release. Others may be spare.
            Err(error @ Error::Missing(_))
                if inputs[i].kind == Kind::Plain
                    && media::kind(&inputs[i].name).is_none()
                    && !unproven.contains(&i) =>
            {
                lost_files.push((i, error));
            }
            Err(error) => return Err(error),
        }
    }
    // An obfuscated subject can look like a disposable sidecar until its
    // header verifies. Never let another output hide lost media or a volume.
    if !headers.is_empty() {
        for (set, _, file) in &par2 {
            let Some(key) = set.and_then(|set| headers.remove(&(set, file.id, file.length))) else {
                continue;
            };
            match names::classify(&file.name) {
                Kind::Par2 => continue,
                // Even the protected name may hide an archive. A vanished
                // patch cannot establish that this was a disposable sidecar.
                Kind::Plain if media::kind(&file.name).is_none() || job.blocks(&file.name) => {
                    let head = patch(job, &file.name, key).await?;
                    // A small patch can end inside the signature.
                    if ![
                        rar::RAR4_SIGNATURE,
                        rar::RAR5_SIGNATURE,
                        sevenzip::SIGNATURE,
                        zip::LOCAL_SIGNATURE_BYTES,
                    ]
                    .iter()
                    .any(|sig| head.starts_with(sig) || sig.starts_with(&head))
                    {
                        continue;
                    }
                }
                _ => {}
            }
            return Err(lacks(&file.name));
        }
        if !headers.is_empty() {
            return Err(Error::Missing(
                "PAR2 cannot identify a repaired first article.".into(),
            ));
        }
    }
    // Without the whole list, nothing shows that a file is spare.
    let needed = !par2_complete
        || !lost_files.is_empty() && {
            let held = |i: &usize| lost_files.iter().all(|(lost, _)| lost != i);
            let held: Vec<&Input> = (0..inputs.len()).filter(held).map(|i| &inputs[i]).collect();
            lacks_described(job, &held, &par2)
        };
    let mut dropped_missing = None;
    for (i, error) in lost_files {
        let name = &inputs[i].name;
        if needed && !names::is_sidecar(name) {
            return Err(error);
        }
        tracing::warn!(file = %name, reason = %error, "dropping file");
        // Keep the cause for repair and for an inner NZB whose
        // earlier read exposed a misplaced article.
        if job.repair || remeasure.contains(&i) {
            dropped_missing.get_or_insert(error);
        }
    }
    // Set only now: a layout that failed above fails this step.
    at.layouts = Some(layouts_at);

    // Archive and split sets, keyed by kind and set name, volumes in name order.
    let mut sets: BTreeMap<(u8, String), Vec<(u32, usize)>> = BTreeMap::new();
    let mut outputs = Vec::new();
    for &i in &wanted {
        match &inputs[i].kind {
            Kind::Rar { set, volume } => {
                sets.entry((0, set.clone())).or_default().push((*volume, i));
            }
            Kind::SevenZip { set, volume } => {
                sets.entry((1, set.clone())).or_default().push((*volume, i));
            }
            Kind::Zip { set } => {
                sets.entry((3, set.clone())).or_default().push((0, i));
            }
            Kind::Split { set, volume } => {
                sets.entry((2, set.clone())).or_default().push((*volume, i));
            }
            Kind::Par2 => {}
            Kind::Plain => {
                let origin = Origin {
                    source: inputs[i].source,
                    set: None,
                };
                outputs.extend(volumes.remove(&i).and_then(|v| plain(v, origin)));
            }
        }
    }
    // Releases first bodies no later step reads (PAR2, skipped files) before the
    // archive reads; wanted files keep theirs in `job.bodies`.
    let sources: Vec<NameSource> = inputs.iter().map(|input| input.source).collect();
    let formats: Vec<Option<Format>> = inputs.iter().map(|input| input.format).collect();
    drop(inputs);
    job.progress.plan(Step::Archives, sets.len() + downstream);
    for ((kind, name), mut members) in sets {
        members.sort_unstable();
        let vols: Vec<Volume> = members
            .iter()
            .filter_map(|(_, i)| volumes.remove(i))
            .collect();
        let numbers: Vec<u32> = members.iter().map(|(n, _)| *n).collect();
        let archive = match kind {
            // The format `detect` found in a volume's first bytes, carried from the
            // classification, so a set that fails before its signature is read still
            // reports Rar4 when the volumes are RAR4.
            0 => match members.iter().find_map(|(_, i)| formats[*i]) {
                Some(Format::Rar4) => ArchiveType::Rar4,
                _ => ArchiveType::Rar5,
            },
            1 => ArchiveType::SevenZip,
            3 => ArchiveType::Zip,
            _ => ArchiveType::Split,
        };
        let chain = nesting::Chain::default()
            .enter(&set_path(kind, &[], &name))
            .map_err(|e| failed(e.to_string()))?;
        let set = job.open_set(archive, 0, &[])?;
        let found = match kind {
            0 => rar_set(job, vols, set, !name.is_empty()).await?,
            1 => sevenzip_set(job, vols, &numbers, set).await?,
            3 => zip_set(job, vols, set).await?,
            _ => {
                // The numbers cannot show that the last part is missing, but PAR2 can name it.
                let first = numbers[0].min(1);
                if !numbers.iter().copied().eq((first..).take(numbers.len()))
                    || par2.iter().any(|(_, _, f)| {
                        matches!(names::classify(&f.name), Kind::Split { set, volume }
                            if set == name && !numbers.contains(&volume))
                    })
                {
                    return Err(Error::Missing(format!(
                        "{name}: split parts are missing or listed twice"
                    )));
                }
                let origin = Origin {
                    source: sources[members[0].1],
                    set,
                };
                split_set(vols, origin)
            }
        };
        outputs.extend(expand(job, found, 1, &chain).await?);
    }
    at.archives = Some(started.elapsed());
    if outputs.is_empty()
        && !job.inspected()
        && let Some(error) = dropped_missing
    {
        return Err(error);
    }
    Ok((outputs, dropped_missing))
}

/// Whether the PAR2 files describe a file that none of the `held` inputs is, and that can be
/// media or an archive volume.
fn lacks_described(
    job: &Job,
    held: &[&Input],
    par2: &[(Option<infinidysk_par2::Id>, u64, infinidysk_par2::File)],
) -> bool {
    // By content first: two sets can give one file two names, or two files one name.
    let is = |input: &Input, f: &infinidysk_par2::File| {
        input.hash_16k.map_or(input.name == f.name, |hash| {
            // A header that states no length cannot rule the file out.
            let length = input.first.as_ref().map_or(0, |first| first.body.file_size);
            hash == f.hash_16k && (length == 0 || length == f.length)
        })
    };
    par2.iter().any(|(_, _, f)| {
        let spare = match names::classify(&f.name) {
            Kind::Par2 => true,
            Kind::Plain => job.blocks(&f.name) || names::is_sidecar(&f.name),
            Kind::Rar { .. } | Kind::SevenZip { .. } | Kind::Zip { .. } | Kind::Split { .. } => {
                false
            }
        };
        // Where different files start alike, nothing here tells which of them is in hand.
        let alike = || {
            par2.iter().any(|(_, _, o)| {
                o.hash_16k == f.hash_16k && (o.hash, o.length) != (f.hash, f.length)
            })
        };
        !spare && (alike() || !held.iter().any(|input| is(input, f)))
    })
}

/// Imports `nzb` into `category`. Spare files with missing articles are left out; a lost
/// file that can be media, missing media data, broken archives and media of the wrong kind
/// fail the import. Obfuscated names are replaced using `release`. Encrypted archives open
/// with `password`. Every provider request is counted in `progress`. At a 100 % sample,
/// `verifier` runs each output's first health check, returned by output index.
/// A job holding only an NZB file returns that file instead, as SABnzbd queues it.
#[allow(
    clippy::too_many_arguments,
    clippy::implicit_hasher,
    reason = "one caller; each is a separate input of the attempt"
)]
pub async fn import(
    client: &Arc<Client>,
    nzb: &Nzb,
    release: &str,
    category: &str,
    rules: &Rules,
    password: Option<&str>,
    progress: Arc<Progress>,
    verifier: Option<&dyn Verifier>,
    source: Option<(BlobId, i64)>,
    repair: bool,
    omitted: &[Omitted],
    rebuilt: Patched,
) -> Result<Imported, Error> {
    let job = &job(
        client, rules, password, progress, None, source, repair, rebuilt,
    );
    // Boxed: the reads it holds would size every import's future.
    if rules.derive_volumes
        && password.is_none()
        && let Some(outputs) = Box::pin(derived(job, nzb, release, category, rules)).await
    {
        return Ok(Imported::Files {
            outputs,
            checks: Vec::new(),
        });
    }
    // A read after layout can disprove the listed order even with unique
    // IDs and consecutive numbers. Rebuild any archive members cut from
    // the old layout. Each NZB file can trigger at most one more pass.
    // ponytail: finding one reordered file per pass can make traffic quadratic (#353).
    // Cache measured layouts across passes if such jobs become common.
    loop {
        let result = attempt(job, nzb, release, category, rules, verifier, omitted).await;
        let (misplaced_read, other_failure) = {
            let conflicts = job.conflicts();
            (!conflicts.misplaced.is_empty(), conflicts.other_failure)
        };
        if !misplaced_read {
            return result;
        }
        if let Err(error) = &result
            && (other_failure || !matches!(error, Error::Missing(_)))
        {
            return result;
        }
        if !job.replan(nzb) {
            return result.and_then(|_| Err(misplaced(release)));
        }
        tracing::debug!(
            reason = "a read disproved the listed article order",
            "measuring the affected files and planning again"
        );
    }
}

/// The outputs of a long stored set read at its first volumes only. `None` when anything
/// about it is wrong, and the whole set is inspected.
async fn derived(
    job: &Arc<Job>,
    nzb: &Nzb,
    release: &str,
    category: &str,
    rules: &Rules,
) -> Option<Vec<Output>> {
    let outputs = Box::pin(derive::outputs(job, nzb)).await?;
    // A disc's playlists point into several files: read the whole set.
    if outputs.iter().any(disc::is_playlist) {
        return None;
    }
    let outputs = name(filter(outputs, job), release, usize::MAX).await;
    let required = rules.owners.get(&category.to_lowercase());
    require(&outputs, required.map_or(&[], Vec::as_slice), None).ok()?;
    ready(job, &outputs).await.ok()?;
    Some(outputs)
}

async fn attempt(
    job: &Arc<Job>,
    nzb: &Nzb,
    release: &str,
    category: &str,
    rules: &Rules,
    verifier: Option<&dyn Verifier>,
    omitted: &[Omitted],
) -> Result<Imported, Error> {
    let started = Instant::now();
    let mut at = Timings::default();
    let (outputs, dropped_missing) =
        plan(job, nzb, rules.check_percent, started, &mut at, omitted).await?;
    let [firsts_at, par2_at, layouts_at, sets_at] =
        [at.headers, at.par2, at.layouts, at.archives].map(Option::unwrap_or_default);

    if let Some(inner) = inner_nzb(job, &outputs).await? {
        return Ok(Imported::Nzb(inner));
    }
    let mut outputs = filter(outputs, job);
    let required = rules.owners.get(&category.to_lowercase());
    // A video Arr keeps the rejection `require` makes, so it is handed on as before.
    if !required.is_some_and(|kinds| kinds.contains(&media::Kind::Video)) {
        outputs = Box::pin(disc::collapse(job, outputs, release)).await?;
    }
    require(
        &outputs,
        required.map_or(&[], Vec::as_slice),
        dropped_missing,
    )?;
    let outputs = name(outputs, release, usize::MAX).await;
    let outputs = check_articles(job, outputs, rules.check_percent).await?;
    let check_at = started.elapsed();
    // Every article answered STAT just now; only the health check's reads remain.
    let verifier = verifier.filter(|_| rules.check_percent >= 100);
    let first_checks = verifier.map_or(0, |_| {
        let checkable = outputs
            .iter()
            .filter(|o| o.path.last().is_some_and(|n| media::is_checkable(n)))
            .count();
        FIRST_CHECK_REQUESTS * checkable
    });
    job.progress
        .plan(Step::Verifying, 2 * media_outputs(&outputs) + first_checks);
    ready(job, &outputs).await?;
    let ready_at = started.elapsed();
    let first_checks = match verifier {
        Some(verifier) => {
            let posted = nzb
                .files
                .iter()
                .filter_map(|f| f.date)
                .min()
                .map(|s| s.saturating_mul(1000));
            verify(job, &outputs, verifier, posted).await?
        }
        None => Vec::new(),
    };
    let ms = |from: Duration, to: Duration| {
        u64::try_from(to.saturating_sub(from).as_millis()).unwrap_or(u64::MAX)
    };
    let waits = *job.waits.lock().unwrap_or_else(PoisonError::into_inner);
    let wait_ms = |ns: u64| ns / 1_000_000;
    tracing::debug!(
        files = nzb.files.len(),
        firsts_ms = ms(Duration::ZERO, firsts_at),
        par2_ms = ms(firsts_at, par2_at),
        layouts_ms = ms(par2_at, layouts_at),
        sets_ms = ms(layouts_at, sets_at),
        check_ms = ms(sets_at, check_at),
        ready_ms = ms(check_at, ready_at),
        verify_ms = ms(ready_at, started.elapsed()),
        requests = job.progress.issued.load(Ordering::Relaxed),
        slot_ms = wait_ms(waits.budget),
        permit_ms = wait_ms(waits.permit),
        connection_ms = wait_ms(waits.connection),
        pipeline_ms = wait_ms(waits.pipeline),
        reply_ms = wait_ms(waits.latency),
        transfer_ms = wait_ms(waits.transfer),
        decode_ms = wait_ms(waits.decode),
        "import steps"
    );
    Ok(Imported::Files {
        outputs,
        checks: first_checks,
    })
}

/// The NZB file a job holds in place of a release: every file that is not blocked is an
/// NZB. `None` when the job holds anything else
/// (`infinidysk-lab:docs/import-policy.md` §5.2.1).
async fn inner_nzb(job: &Job, outputs: &[Output]) -> Result<Option<Vec<u8>>, Error> {
    let is_nzb = |name: &str| {
        name.rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("nzb"))
    };
    let mut nzbs = Vec::new();
    for output in outputs {
        let Some(name) = output.path.last() else {
            continue;
        };
        if job.blocks(name) {
            continue;
        }
        if !is_nzb(name) {
            return Ok(None);
        }
        nzbs.push((name, &output.meta));
    }
    let (name, meta) = match nzbs[..] {
        [] => return Ok(None),
        [one] => one,
        _ => {
            return Err(Error::Unrepairable(
                "The download contains several NZB files; only one is supported.".to_owned(),
            ));
        }
    };
    if meta.size() > nzb::MAX_NZB {
        return Err(Error::Unrepairable(format!(
            "{name}: {}",
            nzb::Error::TooLarge
        )));
    }
    let data = Volume::of(name.clone(), meta)
        .read(job, 0, meta.size())
        .await?;
    Ok(Some(data))
}

/// Runs `futures` concurrently, returning results in input order. Requests are bounded by
/// the job's budget in [`fetch`] and [`stat`], so nested calls do not multiply it.
/// At most [`WINDOW`] of them run at once.
async fn join_all<'a, T, F, I>(futures: I) -> Vec<T>
where
    I: IntoIterator<Item = F>,
    I::IntoIter: Send + 'a,
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    // Erased: a caller's borrowing closure held across `.await` defeats the `Send` proof.
    let mut pending: Box<dyn Iterator<Item = (usize, F)> + Send + 'a> =
        Box::new(futures.into_iter().enumerate());
    let mut set = JoinSet::new();
    let mut out: Vec<Option<T>> = Vec::new();
    loop {
        while set.len() < WINDOW {
            let Some((index, future)) = pending.next() else {
                break;
            };
            out.push(None);
            set.spawn(async move { (index, future.await) });
        }
        let Some(joined) = set.join_next().await else {
            break;
        };
        match joined {
            Ok((index, value)) => out[index] = Some(value),
            Err(error) => {
                if let Ok(panic) = error.try_into_panic() {
                    std::panic::resume_unwind(panic);
                }
            }
        }
    }
    out.into_iter()
        .map(|v| v.expect("tasks are never aborted and panics were re-raised"))
        .collect()
}

/// A body, or `None` when no provider has a usable copy at the requested placement.
async fn fetch(job: &Job, id: &str, expect: Option<Expect>) -> Result<Option<Body>, Error> {
    Ok(match request(job, id, expect, false).await? {
        Reply::Found(body) => Some(body),
        Reply::Missing | Reply::Misplaced => None,
    })
}

enum Reply {
    Found(Body),
    Misplaced,
    Missing,
}

/// A misplaced first entry can be an extra copy ahead of the real header.
/// Only try the next entry after all providers have had a chance to fit the first.
/// The boolean says whether the first entry was misplaced, so a failed search can
/// distinguish a gap in the NZB from an unavailable article without a reread.
async fn header(
    job: &Job,
    id: String,
    next: Option<String>,
    index: usize,
    verify: bool,
) -> Result<(Option<First>, bool), Error> {
    let at_start = Some(Expect::at(0));
    match request(job, &id, at_start, false).await? {
        Reply::Found(body) => Ok((Some(First::keep(job, id, body, index, verify)), false)),
        Reply::Misplaced => {
            let Some(next) = next else {
                return Ok((None, true));
            };
            // No copy supplied byte zero. Providers can disagree about where
            // this entry belongs, and a short tail says nothing about the rest.
            // ponytail: cover one leading repost. Do not scan the file looking
            // for a missing header. Extend only with a bounded search budget. (#108)
            let first = fetch(job, &next, at_start)
                .await?
                .map(|body| First::keep(job, next, body, index + 1, verify));
            Ok((first, true))
        }
        Reply::Missing => Ok((None, false)),
    }
}

/// What placement keeps of a decoded article copy instead of its bytes.
#[derive(Clone, Copy)]
struct Placed {
    offset: u64,
    len: u64,
    /// `None` when the bytes were not hashed, which proves nothing about another copy.
    digest: Option<[u8; 32]>,
    /// `=ybegin size=`, or 0 when absent. It bounds a file whose first part omits it.
    file_size: u64,
    /// `=ybegin total=`.
    total: Option<u32>,
}

/// Copies compare by range and bytes only: two postings of the same bytes may carry
/// different `=ybegin` headers and still agree.
impl PartialEq for Placed {
    fn eq(&self, other: &Self) -> bool {
        (self.offset, self.len, self.digest) == (other.offset, other.len, other.digest)
    }
}

impl Eq for Placed {}

impl std::hash::Hash for Placed {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self.offset, self.len, self.digest).hash(state);
    }
}

impl Placed {
    fn from_body(body: &Body, hash: bool) -> Self {
        Self {
            offset: body.offset,
            len: body.data.len() as u64,
            digest: hash.then(|| digest(&body.data)),
            file_size: body.file_size,
            total: body.total,
        }
    }
}

/// What the placed copies say about a file, to tell whether they are all of it.
#[derive(Clone, Copy)]
struct Coverage {
    end: u64,
    placed: usize,
    all_present: bool,
    unused_empty: bool,
    /// What the copies placed so far, and unused repeats of them, posted about the whole file.
    posted: Posted,
}

/// The `=ybegin size=` and `total=` that placed copies posted. A first part without them
/// says nothing, but a later part that has them still bounds the file.
#[derive(Clone, Copy, Default)]
struct Posted {
    /// Smallest and largest nonzero `size=`.
    size: Option<(u64, u64)>,
    /// Largest nonzero `total=`.
    total: Option<u32>,
}

impl Posted {
    fn add(&mut self, copy: &Placed) {
        if copy.file_size > 0 {
            let (low, high) = self.size.unwrap_or((copy.file_size, copy.file_size));
            self.size = Some((low.min(copy.file_size), high.max(copy.file_size)));
        }
        if let Some(total) = copy.total.filter(|&t| t > 0) {
            self.total = Some(self.total.map_or(total, |t| t.max(total)));
        }
    }
}

/// Tells copies of one decoded range apart. A valid yEnc CRC does not: each posting
/// carries its own.
fn digest(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Where an article decodes to. Full verification and disputed-number checks skip
/// caching these bodies, including alternate copies. Ordinary head, tail and metadata
/// reads still warm the playback cache.
async fn position(
    job: &Job,
    id: &str,
    expect: Option<Expect>,
    scan: bool,
) -> Result<Option<Placed>, Error> {
    Ok(read(job, id, expect, scan || job.verify_article_offsets)
        .await?
        .map(|b| Placed::from_body(&b, true)))
}

/// `scan`: the body is only checked, so it stays out of the playback cache.
async fn read(
    job: &Job,
    id: &str,
    expect: Option<Expect>,
    scan: bool,
) -> Result<Option<Body>, Error> {
    Ok(match request(job, id, expect, scan).await? {
        Reply::Found(body) => Some(body),
        Reply::Missing | Reply::Misplaced => None,
    })
}

async fn request(job: &Job, id: &str, expect: Option<Expect>, scan: bool) -> Result<Reply, Error> {
    use infinidysk_nntp::Error as E;
    let probe = Job::slot(&job.progress);
    // After the slot: only the requests in flight can pass the budget.
    job.charge()?;
    job.charge_declared(id)?;
    job.progress.request();
    let body = if scan {
        job.client.scan_body(id, job.workload, &probe, expect).await
    } else if job.inspected() {
        job.client
            .body_unremembered(id, job.workload, Some(&probe), expect)
            .await
    } else {
        job.client
            .body_with(id, job.workload, Some(&probe), None, expect)
            .await
    };
    job.progress.answer();
    job.done(&probe);
    match body {
        Ok(body) => {
            job.progress.count_body(body.data.len());
            job.received(id, body.data.len())?;
            Ok(Reply::Found(body))
        }
        Err(E::NotFound) => {
            job.missed(id);
            Ok(Reply::Missing)
        }
        Err(E::Placement(_)) => Ok(Reply::Misplaced),
        Err(E::CrcMismatch { .. } | E::Yenc(_) | E::TooLarge | E::InvalidArgument(_)) => {
            Ok(Reply::Missing)
        }
        Err(error) => Err(Error::Retry(error)),
    }
}

/// Whether any provider has the article; inconclusive answers are retried.
async fn stat(job: &Job, checks: &ImportChecks<'_>, id: &str) -> Result<bool, Error> {
    use infinidysk_nntp::Error as E;
    // Queued before the probe, so the wait is not a request nor a hung one.
    let queued = Queued::new(&job.progress.waiting);
    let turn = checks.acquire().await;
    drop(queued);
    let probe = Job::slot(&job.progress);
    let mut attempt = 0;
    let found = loop {
        job.progress.request();
        let found = job.client.stat(id, job.workload, Some(&probe)).await;
        job.progress.answer();
        match found {
            Ok(()) => break Ok(true),
            Err(E::NotFound | E::InvalidArgument(_)) => break Ok(false),
            Err(E::QuotaExhausted) => break Err(Error::Retry(E::QuotaExhausted)),
            Err(error) => {
                attempt += 1;
                if attempt == STAT_ATTEMPTS {
                    break Err(Error::Retry(error));
                }
            }
        }
    };
    job.done(&probe);
    drop(turn);
    found
}

/// A check queued for the window; it leaves the count when it is granted or dropped.
struct Queued<'a>(&'a AtomicUsize);

impl<'a> Queued<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Queued<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What [`read_par2`] found: each described file with its set and slice size, and whether
/// a rescan budget hid packets, in which case a match cannot prove it is the only one.
struct Par2Files {
    files: Vec<(Option<infinidysk_par2::Id>, u64, infinidysk_par2::File)>,
    limited: bool,
    /// Entries whose already-fetched first article proves a PAR2 posting, whatever the name.
    parity: Vec<bool>,
    /// Prefix hashes of entries whose first article is shorter than [`HEAD`]: the index
    /// reader already fetched the contiguous bytes that complete the prefix.
    split_hashes: HashMap<usize, infinidysk_par2::Id>,
    /// Files whose interior bodies already contradict uniform placement.
    nonuniform: HashSet<usize>,
    /// Every set seen was described in full, so `files` lists all the files they protect.
    complete: bool,
}

/// Files described by every PAR2 index file of the release, with their set's slice size;
/// the smallest recovery volume stands in when no index file describes any. A volume is also
/// read while its set is not described in full and the files read so far show a part of it or
/// a file of an unknown kind lost its first article: an index may be lost or cut short.
async fn read_par2(job: &Job, nzb: &Nzb, firsts: &[Option<First>]) -> Result<Par2Files, Error> {
    let mut candidates: Vec<usize> = (0..firsts.len())
        .filter(|&i| {
            firsts[i].as_ref().is_some_and(|first| {
                first.body.offset == 0 && first.body.data.starts_with(PAR2_MAGIC)
            })
        })
        .collect();
    candidates.sort_by_key(|&i| {
        let file = &nzb.files[i];
        (
            file.name().to_ascii_lowercase().contains(".vol"),
            file.segments.len(),
        )
    });
    let mut files: Vec<(Option<infinidysk_par2::Id>, u64, infinidysk_par2::File)> = Vec::new();
    let mut limited = false;
    let mut parity = vec![false; nzb.files.len()];
    let mut split_hashes = HashMap::new();
    let mut nonuniform = HashSet::new();
    let mut seen: HashMap<_, usize> = HashMap::new();
    let (mut articles, mut bytes) = (0, 0);
    let mut skipped = Vec::new();
    // The sets seen, and those of which one PAR2 file described every file.
    let (mut sets, mut full) = (HashSet::new(), HashSet::new());
    // A file left unread whose set cannot be told may protect anything.
    let mut blind = false;
    // A file whose first article is lost and whose name says nothing needs the whole list.
    let unknown_lost = nzb.files.iter().zip(firsts).any(|(file, first)| {
        let name = file.name();
        first.is_none()
            && names::classify(name) == Kind::Plain
            && media::kind(name).is_none()
            && !names::is_sidecar(name)
            && !job.blocks(name)
    });
    for i in candidates {
        let vol = nzb.files[i].name().to_ascii_lowercase().contains(".vol");
        // A saved repair's set whose index is gone: its volumes describe the files too.
        let set = firsts[i]
            .as_ref()
            .and_then(|first| first.body.data.get(32..48));
        let sought: Vec<_> = job
            .rebuilt
            .values()
            .flatten()
            .filter(|&&(of, _)| set == Some(&of[..]) && !files.iter().any(|f| f.0 == Some(of)))
            .map(|&(_, file)| file)
            .collect();
        let partial = set
            .and_then(|set| infinidysk_par2::Id::try_from(set).ok())
            .filter(|set| {
                !full.contains(set)
                    && (unknown_lost || seen.keys().any(|(of, _)| *of == Some(*set)))
            });
        if vol && !files.is_empty() && sought.is_empty() && partial.is_none() {
            skipped.push(i);
            continue;
        }
        // Its descriptions may follow recovery packets, which are not kept.
        let mut reader = if sought.is_empty() && partial.is_none() {
            infinidysk_par2::Reader::default()
        } else {
            infinidysk_par2::Reader::with_recovery_limit(0)
        };
        let limit = PAR2_MAX_BYTES.min(PAR2_TOTAL_BYTES - bytes);
        if let Some(first) = &firsts[i]
            && !reader.push_bounded(&first.body.data, limit)
        {
            let set = par2_prefix_set(
                &first.body.data,
                nzb.files[i].segments.len() > 1,
                first.body.file_size.max(nzb.files[i].bytes()),
            );
            sets.extend(set);
            blind |= set.is_none();
            if names::classify(nzb.files[i].name()) != Kind::Par2 {
                parity[i] = set.is_some();
            }
            continue;
        }
        let Some(first) = firsts[i].as_ref() else {
            continue;
        };
        let start = first.index;
        let data = first.body.data.clone();
        let mut segments_read = 1usize;
        let part = data.len();
        // A source that merely contains PAR2 packets: complete its prefix only from
        // contiguous bytes the index reader already needs.
        let mut prefix = data.to_vec();
        let posting = &nzb.files[i].segments;
        // Header discovery has already tried every entry through `start`.
        let mut remaining = posting[..start]
            .iter()
            .chain(&posting[start + 1..])
            .take(PAR2_MAX_ARTICLES.saturating_sub(start + 1));
        let mut pending: HashMap<u64, Body> = HashMap::new();
        let mut admitted = data.len();
        loop {
            // An index ends where recovery begins; a volume read for a saved repair goes on
            // until it has described that repair's files.
            let done = if sought.is_empty() {
                reader.reached_recovery()
            } else {
                let described = reader.index().files;
                sought.iter().all(|id| {
                    described
                        .iter()
                        .any(|f| f.id == *id && !f.slices.is_empty())
                })
            };
            let done = done && partial.is_none_or(|set| reader.verification_set(set).is_ok());
            if done || reader.buffered() >= limit {
                break;
            }
            // The entry before a displaced header can be the next part,
            // a later part or a repost. Feed only contiguous bytes to the
            // packet reader. Waiting articles share its byte limit.
            let at = reader.buffered() as u64;
            let body = if let Some(body) = pending.remove(&at) {
                body
            } else {
                if articles >= PAR2_TOTAL_ARTICLES || admitted >= limit {
                    break;
                }
                let Some(segment) = remaining.next() else {
                    break;
                };
                articles += 1;
                let Some(body) = fetch(job, &segment.id, None).await? else {
                    if start != 0 {
                        continue;
                    }
                    break;
                };
                if body.data.len() > limit - admitted {
                    break;
                }
                admitted += body.data.len();
                if start != 0 && body.offset != at {
                    // Prefer the posting's width when two copies are
                    // waiting at the same offset. Keep the first on ties.
                    if body.offset > at
                        && pending.get(&body.offset).is_none_or(|saved| {
                            saved.data.len() != data.len() && body.data.len() == data.len()
                        })
                    {
                        pending.insert(body.offset, body);
                    }
                    continue;
                }
                body
            };
            if segments_read + 1 < posting.len()
                && (body.offset != (segments_read * part) as u64 || body.data.len() != part)
            {
                nonuniform.insert(i);
            }
            if !reader.push_bounded(&body.data, limit) {
                break;
            }
            if prefix.len() < HEAD && body.offset == prefix.len() as u64 {
                let take = body.data.len().min(HEAD - prefix.len());
                prefix.extend_from_slice(&body.data[..take]);
            }
            segments_read += 1;
        }
        if let Some(first) = &firsts[i] {
            if segments_read > 1
                && (prefix.len() == HEAD || prefix.len() as u64 == first.body.file_size)
            {
                split_hashes.insert(i, infinidysk_par2::hash_16k(&prefix));
            }
            let max_size = first.body.file_size.max(nzb.files[i].bytes());
            let set = reader.volume_set(0).or_else(|| {
                truncated_header_set(
                    &first.body.data,
                    reader.buffered(),
                    segments_read < nzb.files[i].segments.len(),
                    max_size,
                )
            });
            parity[i] = set.is_some();
            sets.extend(set);
        }
        bytes += admitted;
        let index = reader.index();
        // A skipped packet may have described a conflicting file, so what is left over
        // cannot bind a proof.
        limited |= index.rescan_limited;
        full.extend(
            index
                .set_id
                .filter(|&set| reader.verification_set(set).is_ok()),
        );
        for f in index.files {
            let key = (index.set_id, f.id);
            if let Some(&at) = seen.get(&key) {
                let previous = &mut files[at];
                // A copy without the IFSC or Main packet lacks slices or their size;
                // it does not disagree. The file ID binds the FileDesc name, so names
                // differ only by an optional UniFileN packet.
                let p = &previous.2;
                let compatible =
                    (previous.1 == index.slice_size || previous.1 == 0 || index.slice_size == 0)
                        && (p.hash, p.hash_16k, p.length) == (f.hash, f.hash_16k, f.length)
                        && (f.slices.is_empty() || p.slices.is_empty() || f.slices == p.slices);
                if compatible {
                    previous.1 = previous.1.max(index.slice_size);
                    if previous.2.slices.is_empty() {
                        previous.2.slices = f.slices;
                    }
                } else {
                    previous.0 = None;
                }
            } else {
                seen.insert(key, files.len());
                files.push((index.set_id, index.slice_size, f));
            }
        }
    }
    // A skipped recovery volume of a set no index described may describe a matching
    // file too; its already buffered header shows the set without a download.
    let known: Vec<_> = files.iter().filter_map(|f| f.0).collect();
    let mut unread = false;
    for i in skipped {
        let Some(first) = firsts[i].as_ref() else {
            continue;
        };
        let set = if names::classify(nzb.files[i].name()) == Kind::Par2 {
            first
                .body
                .data
                .get(32..48)
                .and_then(|set| infinidysk_par2::Id::try_from(set).ok())
        } else {
            let set = par2_prefix_set(
                &first.body.data,
                nzb.files[i].segments.len() > 1,
                first.body.file_size.max(nzb.files[i].bytes()),
            );
            parity[i] = set.is_some();
            set
        };
        if set.is_some_and(|set| !known.contains(&set)) {
            unread = true;
        }
    }
    if unread {
        for file in &mut files {
            file.0 = None;
        }
    }
    // A set ID cleared above marks a description that was contradicted or left unread.
    let complete =
        !blind && !files.is_empty() && files.iter().all(|f| f.0.is_some()) && sets.is_subset(&full);
    Ok(Par2Files {
        files,
        limited,
        parity,
        split_hashes,
        nonuniform,
        complete,
    })
}

/// Recovery set ID proven from an already-fetched PAR2 prefix: a checksum-validated packet
/// when one fits, or a strict 64-byte PAR2 packet header when unread segments remain.
fn par2_prefix_set(data: &[u8], has_unread: bool, max_size: u64) -> Option<infinidysk_par2::Id> {
    let mut probe = infinidysk_par2::Reader::with_recovery_limit(0);
    probe.push(data);
    probe
        .volume_set(0)
        .or_else(|| truncated_header_set(data, data.len(), has_unread, max_size))
}

/// Recovery set ID from a PAR2 2.0 packet header at byte 0 whose packet extends past the
/// `buffered` bytes read so far, fits within `max_size`, and still has unread segments.
fn truncated_header_set(
    head: &[u8],
    buffered: usize,
    has_unread: bool,
    max_size: u64,
) -> Option<infinidysk_par2::Id> {
    const HEADER: usize = 64;
    const MAX_PACKET: u64 = 16 << 20;
    const MAIN: &[u8; 16] = b"PAR 2.0\0Main\0\0\0\0";
    const FILE_DESC: &[u8; 16] = b"PAR 2.0\0FileDesc";
    const IFSC: &[u8; 16] = b"PAR 2.0\0IFSC\0\0\0\0";
    const RECOVERY: &[u8; 16] = b"PAR 2.0\0RecvSlic";
    const UNICODE_NAME: &[u8; 16] = b"PAR 2.0\0UniFileN";
    const CREATOR: &[u8; 16] = b"PAR 2.0\0Creator\0";

    if !has_unread || head.len() < HEADER || !head.starts_with(PAR2_MAGIC) {
        return None;
    }
    let len = u64::from_le_bytes(head[8..16].try_into().ok()?);
    let buffered = u64::try_from(buffered).ok()?;
    if len < HEADER as u64 || !len.is_multiple_of(4) || len <= buffered || len > max_size {
        return None;
    }
    let kind: &[u8; 16] = head[48..64].try_into().ok()?;
    let valid_len = match kind {
        RECOVERY => len >= 72,
        MAIN => len >= 76 && (len - 76).is_multiple_of(16) && len <= MAX_PACKET,
        FILE_DESC => (120..=MAX_PACKET).contains(&len),
        IFSC => len >= 80 && (len - 80).is_multiple_of(20) && len <= MAX_PACKET,
        UNICODE_NAME => (80..=MAX_PACKET).contains(&len),
        CREATOR => len <= MAX_PACKET,
        _ => false,
    };
    valid_len.then(|| head[32..48].try_into().ok()).flatten()
}

fn proof(
    set_id: Option<infinidysk_par2::Id>,
    slice_size: u64,
    f: &infinidysk_par2::File,
) -> Option<Par2Proof> {
    Some(Par2Proof {
        set_id,
        file_length: f.length,
        slice_size: u32::try_from(slice_size).ok()?,
        slice_md5: f.slices.iter().map(|s| s.md5).collect(),
        slice_crc32: f.slices.iter().map(|s| s.crc32).collect(),
        file_id: f.id,
        file_md5: f.hash,
        md5_16k: f.hash_16k,
    })
}

/// Only the retained ID can supply a part. Repeated XML entries are a reason
/// to check its placement, never evidence that the file is missing bytes.
fn disputed(job: &Job, listing: &[crate::nzb::Segment]) -> Vec<usize> {
    let [_, middle @ .., _] = listing else {
        return Vec::new();
    };
    if job.inspected() || job.verify_article_offsets {
        return Vec::new();
    }
    // ponytail: bound harmless double posts to four extra reads per file.
    // Enable offset verification to check every position. (#108)
    middle
        .iter()
        .zip(1..)
        .filter_map(|(s, i)| s.disputed.then_some(i))
        .take(4)
        .collect()
}

/// NZB sizes include yEnc escapes. Their variation on random data grows with
/// the square root of the size. Allow for the spread across large postings
/// and changes in header digits. Only decoded bodies can disprove a layout.
// ponytail: cap speculative reads at four pairs per file (#353). Smaller shifts or
// inaccurate counts can hide another split until an import read reaches it.
// Probe all yEnc ranges if they become available without full BODY transfers.
fn suspects(listing: &[crate::nzb::Segment]) -> Vec<[usize; 2]> {
    let mut pairs: Vec<[usize; 2]> = Vec::new();
    let [_, middle @ .., _] = listing else {
        return pairs;
    };
    for _ in 0..4 {
        let rest = middle
            .iter()
            .zip(1..)
            .filter(|(_, i)| !pairs.iter().any(|pair| pair.contains(i)));
        let (Some((low, i)), Some((high, j))) = (
            rest.clone().min_by_key(|(s, _)| s.bytes),
            rest.max_by_key(|(s, _)| s.bytes),
        ) else {
            break;
        };
        if high.bytes - low.bytes <= (2 * high.bytes.isqrt()).max(16) {
            break;
        }
        pairs.push([i.min(j), i.max(j)]);
    }
    pairs
}

/// Only adjacent articles can trade bytes. If distant probes disagree,
/// measure the intervening offsets even if uniform backups exist.
async fn check_pair(
    job: &Job,
    name: &str,
    ids: &[String],
    part: u64,
    [i, j]: [usize; 2],
    known: &[(usize, Option<Placed>)],
) -> Result<Option<[u64; 2]>, Error> {
    let probe = async |index: usize| {
        if let Some((_, copy)) = known.iter().find(|(at, _)| *at == index) {
            return Ok::<_, Error>(*copy);
        }
        Ok(fetch(job, &ids[index], None)
            .await?
            .map(|body| Placed::from_body(&body, false)))
    };
    let (left, right) = tokio::try_join!(probe(i), probe(j))?;
    let (left, right) = match (left, right) {
        (Some(left), Some(right)) => (left, right),
        probes => {
            // A probe is speculative: the article may serve only blocked members.
            // Keep the uniform lengths and let check_articles fail the outputs that
            // use it. A probe that was read must still fit them, from another
            // provider if its first copy does not.
            let len = u32::try_from(part).expect("MAX_DECODED_LEN fits in u32");
            for (index, body) in [(i, probes.0), (j, probes.1)] {
                let expected = Expect::exact(index as u64 * part, len);
                match body {
                    Some(copy) if !expected.admits(copy.offset, copy.len) => {
                        if fetch(job, &ids[index], Some(expected)).await?.is_none() {
                            return Err(missing(name));
                        }
                    }
                    Some(_) => {}
                    None if ids[index].is_empty() => return Err(missing(name)),
                    // An inspection reports the miss itself, like an unavailable tail.
                    None if job.inspected() => {}
                    None => {
                        job.unavailable_tails().insert(ids[index].clone());
                    }
                }
            }
            return Ok(Some([part, part]));
        }
    };
    let start = i as u64 * part;
    let end = (j as u64 + 1) * part;
    // A shift through either outer edge also moves a neighboring article.
    // Fitting backups for this pair alone cannot place that neighbor.
    let (a, b) = (left.len, right.len);
    if left.offset != start || right.offset.checked_add(b) != Some(end) {
        return Ok(None);
    }
    if j != i + 1 {
        return Ok((a == part && b == part).then_some([a, b]));
    }
    // Either neighbor can identify the exact span to ask another provider for.
    let lengths = [right.offset.saturating_sub(start), a, part];
    'boundary: for (k, &a) in lengths.iter().enumerate() {
        if !(1..2 * part).contains(&a) || lengths[..k].contains(&a) {
            continue;
        }
        let b = 2 * part - a;
        for (index, body, offset, len) in [(i, left, start, a), (j, right, end - b, b)] {
            let len = u32::try_from(len).expect("twice MAX_DECODED_LEN fits in u32");
            let expected = Expect::exact(offset, len);
            if !expected.admits(body.offset, body.len)
                && fetch(job, &ids[index], Some(expected)).await?.is_none()
            {
                continue 'boundary;
            }
        }
        return Ok(Some([a, b]));
    }
    Ok(None)
}

struct Probes {
    pairs: Vec<[usize; 2]>,
    disputed: Vec<usize>,
}

/// Decoded segment sizes. Posters split files into equal parts, so the first part's size
/// and the file size give every offset; the last segment's yEnc header confirms it. Some
/// posters write a wrong `=ybegin size=` but right offsets: a last segment ending past it
/// counts when the file is a RAR volume or matches its PAR2 length. Skipped numbers (`gap`),
/// repeated IDs or a conflicting read (`conflict`) can expose a repost even when both ends
/// fit, so such a file is measured. With offset verification enabled, the interior is checked
/// even without those signals.
#[allow(
    clippy::too_many_arguments,
    reason = "file evidence and the committed repairs for that file"
)]
async fn layout(
    job: &Arc<Job>,
    name: String,
    (ids, probes): (Vec<String>, &Probes),
    first: First,
    (proof, hint): (Option<Par2Proof>, Option<u64>),
    (gap, conflict): (bool, bool),
    archive: bool,
) -> Result<Volume, Error> {
    let n = ids.len() as u64;
    let part = first.body.data.len() as u64;
    let total = first.body.file_size;
    let last = total
        .checked_sub(part * (n - 1))
        .filter(|&last| first.body.offset == 0 && last > 0 && last <= part);
    let proven = proof.as_ref().map(|p| p.file_length).or(hint);
    let head_id = ids[first.index].clone();
    let tail = usize::try_from(n - 1).expect("segment count came from a Vec");
    // The listing is then not the posted order, and only decoded offsets can place it.
    // For a RAR volume or a file PAR2 sizes, the last article is still read first: it can
    // show the posted size and part count wrong.
    let repeated = {
        let mut seen = HashSet::with_capacity(ids.len());
        !ids.iter().all(|id| seen.insert(id.as_str()))
    };
    if repeated {
        tracing::debug!(
            file = name,
            segments = n,
            reason = "the NZB lists the same article more than once",
            "not trusting the listed order"
        );
    }
    // Keep the early exit when both the numbering and size show a short
    // listing. If the count fits, let the decoded offsets decide. Without a posted
    // size, a PAR2 proof binds only when the listed bytes cover its length, so measure:
    // `complete` then requires that exact length. The first article's width says nothing
    // about the others.
    let gap = gap && !repeated;
    let unordered = repeated || gap || conflict;
    let count_short = first.body.total.is_some_and(|t| u64::from(t) > n);
    let proof_decides = total == 0 && proven.is_some();
    let mut short =
        (gap || count_short) && !(last.is_some() && (gap || conflict)) && !proof_decides;
    let can_complete_without_size = !gap && !count_short;
    let first_total = first.body.total;
    let complete = |c: Coverage| {
        if total > 0 {
            c.end == total || proven == Some(c.end) || (archive && c.end > total)
        } else if proven == Some(c.end) {
            true
        } else if proven.is_none() && c.all_present && can_complete_without_size {
            // Sizes that disagree leave no end to stop at, unless a RAR volume runs past them.
            let sized = c.posted.size.is_none_or(|(low, high)| {
                (low == high && c.end == high) || (archive && c.end > high)
            });
            sized
                // The largest count posted: a later part can show the first one's too low.
                && match first_total.filter(|&t| t > 0).max(c.posted.total) {
                    Some(t) => c.placed >= t as usize,
                    None => c.unused_empty,
                }
        } else {
            false
        }
    };
    let head = first.placed();
    let file_size = proven.unwrap_or(total);
    // The head came from inside the listing. Even a fitting count and
    // tail could hide a hole. Place the very copy used to identify the
    // file and check every other entry, including the displaced one.
    if first.index != 0 {
        let known = [(first.index, Some(head))];
        let sizes = fit_positions(job, &name, &ids, &first, &known, file_size, complete).await?;
        return Ok(posted_volume(name, sizes, true, proof));
    }
    let verify = job.verify_article_offsets && n > 2;
    // Keep both end digests in case a disputed number forces verification.
    let placed = |body: &Body| Placed::from_body(body, verify || !probes.disputed.is_empty());
    // A fitting tail proves the combined length of the preceding articles, but two
    // interior lengths can change by opposite amounts. `last_copy` is the decoded tail,
    // or `None` when it is unavailable.
    let mut prefix_verified = false;
    let mut fit = async |ids: Vec<String>, last: u64, last_copy: Option<Placed>| {
        // Observe the first decoded copy without an expectation. A backup
        // that fits the listing could hide a swap on the first provider.
        let mut known = Vec::new();
        let mut verify = verify;
        if !unordered {
            for &i in &probes.disputed {
                let copy = position(job, &ids[i], None, true).await?;
                known.push((i, copy));
                if copy.is_some_and(|copy| (copy.offset, copy.len) != (part * i as u64, part)) {
                    verify = true;
                    job.progress.expect_more(tail - 1 - probes.disputed.len());
                    break;
                }
            }
            if verify || !known.is_empty() {
                known.push((0, Some(head)));
                if last_copy.is_some() {
                    known.push((tail, last_copy));
                }
            }
        }
        let fallback = async || {
            let why = Measured::Geometry;
            if last_copy.is_some() {
                return measure(job, &name, &ids, complete, false, why, &known).await;
            }
            // Infer only the unavailable tail. Prove every preceding byte.
            let prefix = |c: Coverage| c.end == total - last;
            let mut sizes = measure(job, &name, &ids[..tail], prefix, false, why, &known).await?;
            sizes.push((ids[tail].clone(), last));
            Ok(sizes)
        };
        if unordered || (verify && last_copy.is_none()) {
            let sizes = fallback().await?;
            prefix_verified = verify;
            return Ok(sizes);
        }
        if verify {
            return fit_positions(job, &name, &ids, &first, &known, file_size, complete).await;
        }
        for &(i, copy) in &known {
            if copy.is_none() {
                job.unavailable_tails().insert(ids[i].clone());
            }
        }
        let mut lengths = vec![part; ids.len()];
        lengths[tail] = last;
        for &pair @ [i, j] in &probes.pairs {
            let Some([a, b]) = check_pair(job, &name, &ids, part, pair, &known).await? else {
                return fallback().await;
            };
            lengths[i] = a;
            lengths[j] = b;
        }
        Ok(ids.into_iter().zip(lengths).collect())
    };
    let mut cached = Vec::new();
    let mut trusted = false;
    let sizes: Vec<(String, u64)> = match last {
        Some(last) if n == 1 => {
            trusted = true;
            ids.clone().into_iter().map(|id| (id, last)).collect()
        }
        // Single-article file without `=ybegin size=`: accept `first` directly when PAR2
        // gives its exact length or, without PAR2, when nothing says more parts are missing.
        _ if n == 1
            && total == 0
            && first.body.offset == 0
            && proven.map_or(!short, |p| p == part) =>
        {
            trusted = true;
            ids.clone().into_iter().map(|id| (id, part)).collect()
        }
        // No expected offset: a wrong part must reach `measure`, not look missing.
        _ if n > 1
            && first.body.offset == 0
            && (archive || proven.is_some() || (last.is_some() && !unordered)) =>
        {
            match (last, fetch(job, &ids[tail], None).await?) {
                (Some(last), Some(b))
                    if !unordered && b.offset == part * (n - 1) && b.data.len() as u64 == last =>
                {
                    let copy = placed(&b);
                    cached.push((ids[tail].clone(), b.offset, b.data));
                    trusted = true;
                    fit(ids, last, Some(copy)).await?
                }
                // A truncated copy can have a valid CRC and the right offset.
                // Keep it for placement, but never cache it as the volume end.
                (Some(last), Some(b))
                    if !job.inspected()
                        && !unordered
                        && b.offset == part * (n - 1)
                        && (b.data.len() as u64) < last =>
                {
                    let known = [(0, Some(head)), (tail, Some(Placed::from_body(&b, true)))];
                    trusted = true;
                    fit_positions(job, &name, &ids, &first, &known, file_size, complete).await?
                }
                // A tail can hold only closing headers. Keep the failed BODY probe
                // until check_articles knows which segments the outputs use.
                (Some(last), None) if !repeated => {
                    if !job.inspected() && !ids[tail].is_empty() {
                        job.unavailable_tails().insert(ids[tail].clone());
                    }
                    fit(ids, last, None).await?
                }
                (_, Some(b))
                    if !unordered
                        && b.offset == part * (n - 1)
                        && (1..=part).contains(&(b.data.len() as u64))
                        && b.offset + b.data.len() as u64 > total
                        && complete(Coverage {
                            end: b.offset + b.data.len() as u64,
                            placed: 0,
                            all_present: false,
                            unused_empty: false,
                            posted: Posted::default(),
                        }) =>
                {
                    if total > 0 {
                        tracing::debug!(file = name, claimed = total, "posted size disproved");
                    }
                    let copy = placed(&b);
                    cached.push((ids[tail].clone(), b.offset, b.data));
                    trusted = true;
                    fit(ids, copy.len, Some(copy)).await?
                }
                (_, b) => {
                    if (archive || proven.is_some())
                        && total > 0
                        && let Some(b) = b
                        && b.offset + b.data.len() as u64 > total
                    {
                        short = gap && b.offset > part * (n - 1);
                    }
                    let why = if repeated {
                        Measured::Repeated
                    } else if unordered {
                        Measured::Geometry
                    } else {
                        Measured::Tail
                    };
                    measure(job, &name, &ids, complete, short, why, &[]).await?
                }
            }
        }
        _ => {
            let why = if repeated {
                Measured::Repeated
            } else {
                Measured::Geometry
            };
            measure(job, &name, &ids, complete, short, why, &[]).await?
        }
    };
    if trusted {
        job.progress.quick.fetch_add(1, Ordering::Relaxed);
    }
    cached.push((head_id, first.body.offset, first.body.data));
    job.bodies().extend(
        cached
            .into_iter()
            .map(|(id, offset, data)| (id, Held { offset, data })),
    );
    // A listing in doubt is always measured: each place is a decoded offset. Untrusted, a
    // read would play a copy posted elsewhere, and an id listed twice has one there.
    let trusted = trusted || unordered || job.verify_article_offsets || prefix_verified;
    Ok(posted_volume(name, sizes, trusted, proof))
}

/// Without a posted size a listing that lost its tail looks whole. If PAR2 describes sources
/// with this opening, the articles must add up to the length of one of them.
async fn check_length(
    job: &Job,
    volume: &Volume,
    par2: &[(Option<infinidysk_par2::Id>, u64, infinidysk_par2::File)],
) -> Result<(), Error> {
    if par2.is_empty() {
        return Ok(());
    }
    let hash = infinidysk_par2::hash_16k(&volume.read(job, 0, HEAD as u64).await?);
    let mut lengths = par2
        .iter()
        .filter(|(_, _, f)| f.hash_16k == hash)
        .map(|(_, _, f)| f.length)
        .peekable();
    if lengths.peek().is_some() && !lengths.any(|length| length == volume.size()) {
        return Err(lacks(&volume.name));
    }
    Ok(())
}

/// One posted file as a volume of segments with these IDs and sizes.
fn posted_volume(
    name: String,
    sizes: Vec<(String, u64)>,
    trusted: bool,
    proof: Option<Par2Proof>,
) -> Volume {
    let end = sizes.iter().map(|&(_, size)| size).sum();
    let segments: Vec<Segment> = sizes
        .into_iter()
        .map(|(id, size)| Segment {
            id,
            size: u32::try_from(size).unwrap_or(u32::MAX),
            fallbacks: Vec::new(),
        })
        .collect();
    Volume::new(
        name,
        vec![FilePart {
            segments: Segments {
                items: segments,
                sizes_trusted: trusted,
                missing: Vec::new(),
                corrupt: Vec::new(),
            },
            offset: 0,
            data: ByteRange { start: 0, end },
            split_after: false,
            proof,
        }],
    )
}

/// With no first article the patch alone cannot identify this posting. Use
/// the posted length to narrow the search, then verify the complete source,
/// including the surviving articles, before using its name or header.
///
/// The whole source is verified here, so a rescan budget that hid PAR2 packets cannot make
/// this match wrong, unlike a prefix match.
async fn recovered_first(
    job: &Job,
    input: &Input,
    par2: &[(Option<infinidysk_par2::Id>, u64, infinidysk_par2::File)],
    omitted: &[Omitted],
) -> Result<(Volume, Vec<u8>), Error> {
    let name = &input.name;
    let ids = &input.ids;
    // A leading spare may have expired since repair. Probe one more ID
    // for the posted size without scanning an unrelated expired listing.
    let mut bodies = Vec::with_capacity(ids.len());
    // Retry from the original listing: a repaired byte-zero article can be
    // listed before the copy that supplied the initial displaced header.
    let mut probes = ids.iter().take(2);
    let first = loop {
        let id = probes.next().ok_or_else(|| missing(name))?;
        let expect = (bodies.is_empty()
            && input
                .first
                .as_ref()
                .is_some_and(|first| first.index == bodies.len()))
        .then_some(Expect::at(0));
        if let Some(body) = fetch(job, id, expect).await? {
            break body;
        }
        bodies.push(None);
    };
    let first_index = bodies.len();
    let length = first.file_size;
    // ponytail: without an existing proof, reject multiple first patches of
    // this length (#353). Distinguishing them needs repair's surviving-slice checks.
    let mut starts = omitted.iter().filter(|k| {
        k.range.start == 0
            && k.file_length == length
            && input
                .proof
                .as_ref()
                .is_none_or(|p| (p.set_id, p.file_id) == (Some(k.set), k.file))
    });
    let repair = match (starts.next(), starts.next()) {
        (Some(start), None) => start,
        (None, _) if !bodies.is_empty() => return Err(missing(name)),
        _ => return Err(lacks(name)),
    };
    let (header, begin) = if first.offset == 0 {
        (first.data.clone(), 0)
    } else {
        (patch(job, name, repair).await?, repair.range.end)
    };
    // Equal-sized volumes can have distinct prefixes. A short patch still
    // needs a unique length until the posted bytes complete the prefix.
    let hash = (header.len() >= HEAD).then(|| infinidysk_par2::hash_16k(&header));
    let mut candidates = par2
        .iter()
        .filter(|(_, _, f)| f.length == length && hash.is_none_or(|h| h == f.hash_16k));
    let (Some((Some(set), size, file)), None) = (candidates.next(), candidates.next()) else {
        return Err(lacks(name));
    };
    if (*set, file.id) != (repair.set, repair.file) {
        return Err(lacks(name));
    }
    let repairs: Vec<_> = omitted
        .iter()
        .copied()
        .filter(|k| k.set == *set && k.file == file.id && k.file_length == length)
        .collect();
    let described = (*set, *size, file);
    verified(
        job,
        name,
        ids,
        first,
        first_index,
        (header, begin),
        bodies,
        described,
        &repairs,
    )
    .await
}

/// The posting of a repaired source, proven byte for byte: every surviving article and
/// rebuilt range is hashed against the PAR2 checksums of the whole file, so nothing that
/// changed since the repair is published. A post in order is read once.
///
/// `header` holds the file's start, `begin` how much of it only the repair supplied, and
/// `bodies` the leading entries no provider has.
#[allow(
    clippy::too_many_arguments,
    reason = "two callers; each is a separate fact about the source"
)]
async fn verified(
    job: &Job,
    name: &str,
    ids: &[String],
    first: Body,
    first_index: usize,
    (header, begin): (Bytes, u64),
    bodies: Vec<Option<Placed>>,
    (set, size, file): (infinidysk_par2::Id, u64, &infinidysk_par2::File),
    repairs: &[Omitted],
) -> Result<(Volume, Vec<u8>), Error> {
    let length = file.length;
    let proof = proof(Some(set), size, file).ok_or_else(|| lacks(name))?;
    // A header from the repair alone must still match the file's opening.
    let hash = (header.len() >= HEAD).then(|| infinidysk_par2::hash_16k(&header));
    let mut verifier = infinidysk_par2::Verifier::new(length, file.hash, size, &file.slices)
        .map_err(|_| lacks(name))?;
    let mut head = Vec::with_capacity(HEAD);
    let mut verify = |data: &[u8]| {
        head.extend_from_slice(&data[..data.len().min(HEAD - head.len())]);
        verifier.push(data, || false).map_err(|_| lacks(name))
    };
    let mut checked = Vec::new();
    if begin != 0 {
        verify(&header)?;
        checked.push((String::new(), begin));
    }

    // Hash in posted order as we measure. A surplus entry ahead of its
    // offset can wait for its other copy. Keep only the placement of each
    // body, even for a listing that is entirely out of order.
    let mut end = begin;
    // `bodies` contains entries before the successful byte-zero probe. Put
    // those placeholders back at their original positions, and do not read
    // the entries between there and the recovered header a second time.
    let start = first_index - bodies.len();
    let mut placed = vec![None; ids.len()];
    for (offset, body) in bodies.into_iter().enumerate() {
        placed[start + offset] = body;
    }
    let indices = (0..ids.len()).filter(|&i| i == first_index || i < start || i > first_index);
    let mut reads = stream::iter(indices)
        .map(|i| {
            let first = first.clone();
            async move {
                let result = if i == first_index {
                    Ok(Some(first))
                } else {
                    fetch(job, &ids[i], None).await
                };
                (i, result)
            }
        })
        .buffered(CONCURRENCY);
    while let Some((index, result)) = reads.next().await {
        let id = &ids[index];
        let Some(body) = result? else {
            continue;
        };
        let len = body.data.len() as u64;
        if (body.file_size != 0 && body.file_size != length)
            || (body.offset < begin && (body.offset != 0 || body.data != header))
            || body.offset.checked_add(len).is_none_or(|n| n > length)
            || len == 0
        {
            return Err(lacks(name));
        }
        // A later ID may now supply the exact header we already verified.
        if body.offset < begin && checked[0].0.is_empty() {
            checked[0].0.clone_from(id);
        } else if body.offset == end {
            verify(&body.data)?;
            checked.push((id.clone(), len));
            end += len;
        }
        // The whole-source hash below decides, not a comparison of copies.
        placed[index] = Some(Placed::from_body(&body, false));
    }
    let (mut sizes, _) = arrange(
        job,
        name,
        ids,
        &placed,
        |c| c.end == length,
        repairs,
        Copies::Probe,
    )
    .await?;
    if sizes.len() < checked.len() || sizes.iter().zip(&checked).any(|(s, c)| s.1 != c.1) {
        return Err(lacks(name));
    }
    // Another ID can claim the same place as a verified one. Keep the ID
    // whose bytes were hashed: the other was never read at that place.
    for ((id, _), (verified, _)) in sizes.iter_mut().zip(&checked) {
        id.clone_from(verified);
    }
    // Only a displaced suffix or another omission needs a second read.
    for (id, len) in &sizes[checked.len()..] {
        let data = if id.is_empty() {
            let key = repairs
                .iter()
                .find(|k| k.range.start == end)
                .ok_or_else(|| lacks(name))?;
            patch(job, name, key).await?
        } else {
            let body = fetch(job, id, Some(Expect::at(end)))
                .await?
                .ok_or_else(|| missing(name))?;
            if (body.file_size != 0 && body.file_size != length) || body.data.len() as u64 != *len {
                return Err(lacks(name));
            }
            body.data
        };
        verify(&data)?;
        end += len;
    }
    verifier.finish(|| false).map_err(|_| lacks(name))?;
    if hash.is_none() && infinidysk_par2::hash_16k(&head) != file.hash_16k {
        return Err(lacks(name));
    }
    Ok((
        posted_volume(file.name.clone(), sizes, true, Some(proof)),
        head,
    ))
}

/// The committed PAR2 repair of an article the NZB omits.
async fn patch(job: &Job, name: &str, key: &Omitted) -> Result<Bytes, Error> {
    job.omitted(key).await.map_err(|error| match error {
        // A lost or corrupt repair file never comes back, and no provider has the range.
        infinidysk_nntp::Error::NotFound | infinidysk_nntp::Error::DamagedRepair(_) => lacks(name),
        error => Error::Retry(error),
    })
}

/// Sizes of unevenly split files, read from every segment's yEnc header and ordered by the
/// decoded offsets, not by the listing. Entries whose bytes others already hold (reposts,
/// extra entries), found or missing, are dropped: SABnzbd writes articles by offset and
/// ignores them too.
///
/// Every body is downloaded once here: NNTP's BODY returns the whole article and the yEnc
/// offset lives in its body, so there is no header-only read to save. Accepted ceiling, for
/// a suspect listing once per pass; if such posts turn out to be common, probe lazily while
/// streaming instead.
async fn measure(
    job: &Arc<Job>,
    name: &str,
    ids: &[String],
    complete: impl Fn(Coverage) -> bool,
    short: bool,
    why: Measured,
    known: &[(usize, Option<Placed>)],
) -> Result<Vec<(String, u64)>, Error> {
    if short {
        return Err(lacks(name));
    }
    job.progress.measured[why as usize].fetch_add(1, Ordering::Relaxed);
    let bodies = positions(job, ids, known).await?;
    let copies = if known.is_empty() {
        Copies::Probe
    } else {
        Copies::Scan
    };
    place(job, name, ids, &bodies, complete, copies).await
}

/// Place the decoded copies first. A complete permutation needs no other reads.
/// If it fails, try exact ranges before looking for copies at individual gaps.
// ponytail: each retry reads the file again. Persist verified ranges per NZB
// generation if retries prove too costly. (#108)
async fn fit_positions(
    job: &Arc<Job>,
    name: &str,
    ids: &[String],
    first: &First,
    known: &[(usize, Option<Placed>)],
    file_size: u64,
    complete: impl Fn(Coverage) -> bool,
) -> Result<Vec<(String, u64)>, Error> {
    let bodies = positions(job, ids, known).await?;
    match place(job, name, ids, &bodies, &complete, Copies::Skip).await {
        Err(Error::Missing(_)) => {}
        result => return result,
    }

    // A gap or overlap can follow any entry, including one before the
    // header. Ask for a copy that reaches the next decoded start or the
    // known file end before a gap scan consumes that ID.
    let boundaries: BTreeSet<_> = bodies
        .iter()
        .flatten()
        .map(|body| body.offset)
        .chain([file_size])
        .collect();
    let span = |offset: u64| {
        let end = *boundaries.range(offset.checked_add(1)?..).next()?;
        let len = end - offset;
        (len <= infinidysk_nntp::MAX_DECODED_LEN as u64).then_some(len)
    };
    let probe = |i: usize, offset, len| {
        let len = u32::try_from(len).expect("MAX_DECODED_LEN fits in u32");
        let expected = Expect::exact(offset, len);
        // A later attempt can need the original copy again.
        let original = bodies[i].filter(|body| expected.admits(body.offset, body.len));
        let (job, id) = (Arc::clone(job), ids[i].clone());
        async move {
            let copy = match original {
                Some(body) => Ok(Some(body)),
                None => position(&job, &id, Some(expected), true).await,
            };
            (i, copy)
        }
    };
    // A misplaced interior entry can suggest a boundary inside the
    // last part. Also try the known end for every copy of that range,
    // including a copy listed before the header.
    let mut fitted = bodies.clone();
    for to_end in [false, true] {
        let ranges = fitted.iter().enumerate().filter_map(|(i, body)| {
            let body = body.as_ref()?;
            let len = if to_end {
                let rest = file_size.checked_sub(body.offset)?;
                if rest > first.body.data.len() as u64 || rest <= span(body.offset)? {
                    return None;
                }
                rest
            } else {
                span(body.offset)?
            };
            (i != first.index && body.len != len).then(|| probe(i, body.offset, len))
        });
        let mut replaced = false;
        for (i, copy) in join_all(ranges).await {
            if let Some(copy) = copy? {
                fitted[i] = Some(copy);
                replaced = true;
            }
        }
        if replaced {
            // Keep the complete ranges while looking for other missing parts.
            match place(job, name, ids, &fitted, &complete, Copies::Scan).await {
                Err(Error::Missing(_)) => {}
                result => return result,
            }
        }
    }

    // The leading entry can be surplus or a part the file needs. Use the
    // decoded tail only to suggest alternate positions for misplaced IDs.
    let tail = ids.len() - 1;
    let part = first.body.data.len() as u64;
    let Some(base) = [first.index, 0].into_iter().find(|&base| {
        bodies[tail].is_some_and(|body| {
            body.offset == (tail - base) as u64 * part && (1..=part).contains(&body.len)
        })
    }) else {
        return place(job, name, ids, &bodies, complete, Copies::Scan).await;
    };
    let disputed = (first.index + 1..tail).filter_map(|i| {
        let offset = (i - base) as u64 * part;
        // Skip an exact fit and any same-range probe already attempted above.
        if fitted[i].is_some_and(|body| {
            body.offset == offset && (body.len == part || span(offset) == Some(part))
        }) {
            return None;
        }
        Some(probe(i, offset, part))
    });
    let mut copies = HashMap::new();
    // When the count leaves no spare, the entry before the header already
    // occupies its decoded range. A backup must not displace it.
    let mut fixed: Vec<_> = (base..first.index).collect();
    for (i, copy) in join_all(disputed).await {
        if let Some(copy) = copy? {
            copies.insert(copy.offset, (i, copy));
        } else {
            fixed.push(i);
        }
    }
    // An ID with no listed copy must keep its decoded position. That
    // can force another ID to keep its position too, as in a swap.
    while let Some(i) = fixed.pop() {
        if let Some(body) = bodies[i]
            && let Some((j, _)) = copies.remove(&body.offset)
        {
            fixed.push(j);
        }
    }
    if !copies.is_empty() {
        for (i, copy) in copies.into_values() {
            fitted[i] = Some(copy);
        }
        match place(job, name, ids, &fitted, &complete, Copies::Skip).await {
            Err(Error::Missing(_)) => {}
            result => return result,
        }
    }
    place(job, name, ids, &bodies, complete, Copies::Scan).await
}

/// The decoded copy per entry, or `None` when no provider has a usable one.
async fn positions(
    job: &Arc<Job>,
    ids: &[String],
    known: &[(usize, Option<Placed>)],
) -> Result<Vec<Option<Placed>>, Error> {
    let scan = !known.is_empty();
    let known = known.to_vec();
    join_all(ids.iter().enumerate().map(|(i, id)| {
        let (job, id) = (Arc::clone(job), id.clone());
        let known = known.clone();
        async move {
            let observed = known.iter().find(|(index, _)| *index == i).copied();
            let expected = match observed {
                // An unexpected short tail can force placement after we
                // kept the header without hashing it. A repeat must still
                // match its bytes. An archive may keep only a prefix.
                Some((_, Some(mut copy))) if copy.digest.is_none() => {
                    let data = job
                        .bodies()
                        .get(&id)
                        .filter(|held| held.offset == copy.offset)
                        .map_or_default(|held| held.data.clone());
                    if data.len() as u64 == copy.len {
                        copy.digest = Some(digest(&data));
                        return Ok(Some(copy));
                    }
                    let len = u32::try_from(copy.len).expect("MAX_DECODED_LEN fits in u32");
                    Some(Expect::exact(copy.offset, len))
                }
                Some((_, copy)) => return Ok(copy),
                None => None,
            };
            position(&job, &id, expected, scan).await
        }
    }))
    .await
    .into_iter()
    .collect()
}

/// Whether placement can try other providers and warm the playback cache.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Copies {
    Skip,
    Probe,
    Scan,
}

/// [`arrange`], refusing a file whose surplus copies differ from the ones it uses:
/// the listing order does not say which posting is right.
async fn place(
    job: &Job,
    name: &str,
    ids: &[String],
    bodies: &[Option<Placed>],
    complete: impl Fn(Coverage) -> bool,
    probe_copies: Copies,
) -> Result<Vec<(String, u64)>, Error> {
    let (sizes, agreed) = arrange(job, name, ids, bodies, complete, &[], probe_copies).await?;
    if !agreed {
        return Err(Error::Missing(format!(
            "{name}: the NZB lists copies of a segment that disagree"
        )));
    }
    Ok(sizes)
}

/// Orders the measured `bodies` (offset and length of each ID) by decoded offset; a gap is
/// filled from a committed repair or, with `probe_copies`, from another provider's copy.
/// Also tells whether every surplus decoded copy repeats the exact range and bytes of
/// one of the used entries.
async fn arrange(
    job: &Job,
    name: &str,
    ids: &[String],
    bodies: &[Option<Placed>],
    complete: impl Fn(Coverage) -> bool,
    repairs: &[Omitted],
    probe_copies: Copies,
) -> Result<(Vec<(String, u64)>, bool), Error> {
    // Only use neighboring offsets to resolve gaps or overlaps in a post whose decoded
    // order matches the listing and has no omitted repairs.
    let ordered = probe_copies != Copies::Skip
        && repairs.is_empty()
        && bodies
            .windows(2)
            .all(|w| matches!(w, [Some(a), Some(b)] if a.offset < b.offset));
    // The unused entries by decoded offset.
    let mut unused: HashMap<u64, BTreeSet<usize>> = HashMap::new();
    for (i, body) in bodies.iter().enumerate() {
        if let Some(body) = body {
            unused.entry(body.offset).or_default().insert(i);
        }
    }
    // Whether an unused entry reaches past `end`: bytes before it are lacking.
    let beyond = |unused: &HashMap<u64, BTreeSet<usize>>, end: u64| {
        unused.iter().any(|(&offset, at)| {
            at.iter()
                .any(|&i| bodies[i].is_some_and(|body| offset + body.len > end))
        })
    };
    let lost = bodies.iter().any(Option::is_none);
    let mut posted = Posted::default();
    let mut sizes = Vec::with_capacity(ids.len());
    // The copies used at an offset that other entries still claimed.
    let mut contested: HashSet<Placed> = HashSet::new();
    // What the used copies posted, plus the unused ones that repeat their bytes: a repeat
    // can show a higher part count. Counted when asked, as a probe can still replace a repeat.
    let claims = |mut posted: Posted,
                  unused: &HashMap<u64, BTreeSet<usize>>,
                  contested: &HashSet<Placed>| {
        for copy in unused.values().flatten().filter_map(|&i| bodies[i]) {
            if contested.contains(&copy) {
                posted.add(&copy);
            }
        }
        posted
    };
    let (mut end, mut next) = (0, 0);
    loop {
        // Unused entries from the one listed after the last used, wrapping around.
        let listed = || {
            (next..ids.len()).chain(0..next).filter_map(|i| {
                let offset = bodies[i]?.offset;
                unused[&offset].contains(&i).then_some((i, offset))
            })
        };
        // The only entry claiming a later place: most likely right where it is.
        let alone = |offset: u64| offset >= end && unused[&offset].len() == 1;
        // An entry that holds these bytes, preferring the one listed next.
        let mut found = unused
            .get(&end)
            .and_then(|at| at.range(next..).next().or_else(|| at.first()))
            .and_then(|&i| bodies[i].map(|body| (i, body)));
        // Else a provider served another part under some id; the others may hold the
        // right one. Asked in listed order: every entry whose place is in doubt, and of
        // those claiming a later place alone, only the first. A miss rules an entry out
        // at this place only; it may still hold the bytes of a later one. At the file's
        // end nothing is asked unless an unused entry reaches past it.
        if probe_copies != Copies::Skip
            && found.is_none()
            && (!complete(Coverage {
                end,
                placed: sizes.len(),
                all_present: !lost,
                unused_empty: unused.values().all(BTreeSet::is_empty),
                posted: claims(posted, &unused, &contested),
            }) || beyond(&unused, end))
            && !(end == 0 && repairs.iter().any(|k| k.range.start == 0))
        {
            let mut spare = true;
            // An id listed twice names one article: asked once here.
            let mut asked = HashSet::new();
            for (i, offset) in listed() {
                if alone(offset) && !std::mem::take(&mut spare) {
                    continue;
                }
                if !asked.insert(ids[i].as_str()) {
                    continue;
                }
                let copy = position(
                    job,
                    &ids[i],
                    Some(Expect::at(end)),
                    probe_copies == Copies::Scan,
                )
                .await?;
                if let Some(copy) = copy.filter(|copy| copy.offset == end) {
                    found = Some((i, copy));
                    break;
                }
            }
        }
        let Some((i, mut copy)) = found else {
            // A committed omission has no provider ID. Accept it only between
            // the same decoded boundaries the repair verified for this source.
            let Some(key) = repairs.iter().find(|key| key.range.start == end) else {
                break;
            };
            let boundary = unused
                .iter()
                .filter(|(at, entries)| **at > end && !entries.is_empty())
                .map(|(&at, _)| at)
                .min()
                .unwrap_or(key.file_length);
            if key.range.end != boundary {
                return Err(lacks(name));
            }
            patch(job, name, key).await?;
            sizes.push((String::new(), key.range.len()));
            end = boundary;
            continue;
        };
        if ordered
            && !complete(Coverage {
                end: end + copy.len,
                placed: sizes.len() + 1,
                all_present: false,
                unused_empty: false,
                posted,
            })
            && !unused.contains_key(&(end + copy.len))
            && let Some(Some(after)) = bodies.get(i + 1)
            && let Some(span) = after.offset.checked_sub(end)
            && (1..=infinidysk_nntp::MAX_DECODED_LEN as u64).contains(&span)
            && let Ok(size) = u32::try_from(span)
            && let Some(fitting) = position(
                job,
                &ids[i],
                Some(Expect::exact(end, size)),
                probe_copies == Copies::Scan,
            )
            .await?
        {
            copy = fitting;
        }
        if let Some(at) = bodies[i].and_then(|body| unused.get_mut(&body.offset)) {
            at.remove(&i);
        }
        if unused.get(&end).is_some_and(|at| !at.is_empty()) {
            contested.insert(copy);
        }
        end += copy.len;
        next = i + 1;
        posted.add(&copy);
        sizes.push((ids[i].clone(), copy.len));
    }
    if beyond(&unused, end)
        || !complete(Coverage {
            end,
            placed: sizes.len(),
            all_present: !lost,
            unused_empty: unused.values().all(BTreeSet::is_empty),
            posted: claims(posted, &unused, &contested),
        })
    {
        return Err(if lost { missing(name) } else { lacks(name) });
    }
    let surplus: usize = unused.values().map(BTreeSet::len).sum();
    if surplus > 0 {
        tracing::debug!(
            file = name,
            segments = surplus,
            "the listing has more segments than the file needs"
        );
    }
    let agreed = unused
        .values()
        .flatten()
        .all(|&i| bodies[i].is_some_and(|copy| copy.digest.is_some() && contested.contains(&copy)));
    Ok((sizes, agreed))
}

impl Volume {
    fn new(name: String, parts: Vec<FilePart>) -> Self {
        let starts = parts
            .iter()
            .scan(0, |start, p| {
                let at = *start;
                *start += p.data.end - p.data.start;
                Some(at)
            })
            .collect();
        Self {
            name,
            parts,
            starts,
            crypt: None,
            slices: Vec::new(),
            disputed: false,
        }
    }

    /// The file `meta` describes, read as `name`.
    fn of(name: String, meta: &FileMeta) -> Self {
        let (parts, crypt) = match meta {
            FileMeta::Nzb(f) => (
                vec![FilePart {
                    segments: f.segments.clone(),
                    offset: 0,
                    data: ByteRange {
                        start: 0,
                        end: f.segments.size(),
                    },
                    split_after: false,
                    proof: f.proof.clone(),
                }],
                None,
            ),
            FileMeta::Multipart(m) => (m.parts.clone(), m.crypt.clone()),
            FileMeta::Archive(m) => (m.parts.clone(), None),
            FileMeta::Sliced(f) => return Self::sliced(name, f),
        };
        Self {
            crypt,
            ..Self::new(name, parts)
        }
    }

    /// The sliced file `f`, read as `name`.
    fn sliced(name: String, f: &SlicedFile) -> Self {
        let (mut slices, mut start, mut at) = (Vec::new(), 0, 0);
        for s in &f.slices {
            slices.push(Chain {
                start,
                at,
                crypt: s.crypt.clone(),
                skip: u64::from(s.skip),
            });
            start += s.size();
            at += s.posted();
        }
        let parts = f.slices.iter().flat_map(|s| s.parts.clone()).collect();
        Self {
            slices,
            ..Self::new(name, parts)
        }
    }

    /// Posted bytes, ciphertext when encrypted.
    fn size(&self) -> u64 {
        self.parts.iter().map(|p| p.data.end - p.data.start).sum()
    }

    /// Bytes [`Self::read`] returns.
    fn plain_size(&self) -> u64 {
        if let Some(last) = self.slices.last() {
            return last.start + last.crypt.size - last.skip;
        }
        self.crypt.as_ref().map_or_else(|| self.size(), |c| c.size)
    }

    /// For each part overlapping volume bytes `range`: the part and the overlap in the
    /// coordinates of its segments.
    fn overlaps(&self, range: Range<u64>) -> impl Iterator<Item = (&FilePart, Range<u64>)> {
        self.parts
            .iter()
            .zip(&self.starts)
            .filter_map(move |(p, &start)| {
                let end = start + (p.data.end - p.data.start);
                let (lo, hi) = (range.start.max(start), range.end.min(end));
                (lo < hi).then(|| (p, p.data.start + lo - start..p.data.start + hi - start))
            })
    }

    /// The IV that decrypts the ciphertext block at volume offset `at`: the volume's own at
    /// the start of its chain, else the ciphertext block right before it.
    async fn chain_iv(&self, job: &Job, at: u64) -> Result<[u8; BLOCK], Error> {
        let Some(crypt) = &self.crypt else {
            return Err(failed(format!("{}: not an encrypted volume", self.name)));
        };
        let block = u64::try_from(BLOCK).unwrap_or(u64::MAX);
        let at = at - at % block;
        if at == 0 {
            return Ok(crypt.iv);
        }
        let iv = self.read_raw(job, at - block, block).await?;
        iv.as_slice().try_into().map_err(|_| {
            failed(format!(
                "{}: ciphertext ends before the IV block of offset {at}",
                self.name
            ))
        })
    }

    /// Bytes `offset..offset + len`, cut at the end of the file; decrypted when encrypted.
    async fn read(&self, job: &Job, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        if !self.slices.is_empty() {
            let end = offset.saturating_add(len).min(self.plain_size());
            let mut out = Vec::new();
            for (i, s) in self.slices.iter().enumerate() {
                let next = self
                    .slices
                    .get(i + 1)
                    .map_or_else(|| self.plain_size(), |n| n.start);
                let (lo, hi) = (offset.max(s.start), end.min(next));
                if lo < hi {
                    let from = lo - s.start + s.skip;
                    out.extend(self.read_chain(job, s.at, &s.crypt, from, hi - lo).await?);
                }
            }
            return Ok(out);
        }
        let Some(crypt) = &self.crypt else {
            return self.read_raw(job, offset, len).await;
        };
        self.read_chain(job, 0, crypt, offset, len).await
    }

    /// Plaintext `offset..offset + len` of the CBC chain whose ciphertext starts at
    /// posted offset `at`, cut at the chain's end.
    async fn read_chain(
        &self,
        job: &Job,
        at: u64,
        crypt: &Crypt,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, Error> {
        let end = offset.saturating_add(len).min(crypt.size);
        if offset >= end {
            return Ok(Vec::new());
        }
        // CBC: the block before the first one wanted is its IV.
        let block = offset - offset % BLOCK as u64;
        let from = block.saturating_sub(BLOCK as u64);
        let to = end.next_multiple_of(BLOCK as u64);
        let mut data = self.read_raw(job, at + from, to - from).await?;
        if (data.len() as u64) < to - from {
            return Err(Error::Missing(format!(
                "{}: archive volumes end before the encrypted file",
                self.name
            )));
        }
        let mut iv = crypt.iv;
        if block > 0 {
            iv.copy_from_slice(&data[..BLOCK]);
            data.drain(..BLOCK);
        }
        Cipher::new(&crypt.key).decrypt(&mut iv, &mut data);
        let within = usize::try_from(offset - block).expect("less than a block");
        let n = usize::try_from(end - offset).expect("read into memory");
        data.truncate(within + n);
        data.drain(..within);
        Ok(data)
    }

    /// Posted bytes `offset..offset + len`, cut at the end of the volume.
    async fn read_raw(&self, job: &Job, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        let end = offset.saturating_add(len).min(self.size());
        let mut out = Vec::new();
        for (part, range) in self.overlaps(offset..end) {
            let mut at = part.offset;
            for segment in &part.segments.items {
                let next = at
                    .checked_add(u64::from(segment.size))
                    .ok_or_else(|| failed("segment range overflow"))?;
                if next > range.start && at < range.end {
                    let from = range.start.max(at) - at;
                    let to = range.end.min(next) - at;
                    let trusted = part.segments.sizes_trusted;
                    out.extend(
                        self.segment(job, segment, at, trusted, part.proof.as_ref(), from..to)
                            .await?,
                    );
                }
                if next >= range.end {
                    break;
                }
                at = next;
            }
        }
        Ok(out)
    }

    /// Bytes `range` of one segment's body posted at `at`, fetched once per job.
    async fn segment(
        &self,
        job: &Job,
        segment: &Segment,
        at: u64,
        trusted: bool,
        proof: Option<&Par2Proof>,
        range: Range<u64>,
    ) -> Result<Vec<u8>, Error> {
        let slice = |data: &[u8]| {
            let r = usize::try_from(range.start).expect("within a segment in memory")
                ..usize::try_from(range.end).expect("within a segment in memory");
            data[r].to_vec()
        };
        // A body posted elsewhere is never the bytes this place needs, trusted sizes or
        // not: an id listed twice can name another part on another provider in each place.
        let expect = (trusted || !segment.id.is_empty()).then_some(Expect::exact(at, segment.size));
        let cached = !segment.id.is_empty()
            && job.bodies().get(&segment.id).is_some_and(|held| {
                held.offset == at && held.data.len() as u64 == u64::from(segment.size)
            });
        let data = if job.inspected() && !cached && !segment.id.is_empty() {
            fetch(job, &segment.id, expect)
                .await?
                .ok_or_else(|| missing(&self.name))?
                .data
        } else {
            job.read(segment, expect, proof)
                .await
                .map_err(|error| match error {
                    infinidysk_nntp::Error::NotFound => {
                        job.missed(&segment.id);
                        missing(&self.name)
                    }
                    infinidysk_nntp::Error::CrcMismatch { .. }
                    | infinidysk_nntp::Error::Yenc(_)
                    | infinidysk_nntp::Error::TooLarge
                    | infinidysk_nntp::Error::InvalidArgument(_) => missing(&self.name),
                    // Every copy is posted at another place: the layout or the NZB is
                    // wrong, not the providers.
                    infinidysk_nntp::Error::Placement(placement) => {
                        tracing::debug!(
                            file = self.name,
                            expected_offset = at,
                            offset = placement.offset,
                            len = placement.len,
                            "no copy of a segment is posted where the layout puts it"
                        );
                        misplaced(&self.name)
                    }
                    error => Error::Retry(error),
                })?
        };
        if data.len() as u64 != u64::from(segment.size) {
            return Err(failed(format!(
                "{}: segment sizes disagree with the yEnc headers",
                self.name
            )));
        }
        let out = slice(&data);
        if !segment.id.is_empty() {
            job.bodies()
                .insert(segment.id.clone(), Held { offset: at, data });
        }
        Ok(out)
    }

    /// The parts covering volume bytes `range`, each cut to the segments it needs. For an
    /// encrypted volume, `range` is a plaintext range; the parts cover the ciphertext
    /// blocks holding it, so a reader can decrypt from a block boundary.
    fn part(&self, range: Range<u64>, split_after: bool) -> Result<Vec<FilePart>, Error> {
        let range = match &self.crypt {
            Some(_) => {
                let block = u64::try_from(BLOCK).unwrap_or(u64::MAX);
                let start = range.start - range.start % block;
                let end = range.end.next_multiple_of(block).min(self.size());
                start..end
            }
            None => range,
        };
        if range.end > self.size() {
            return Err(Error::Missing(format!(
                "{}: archive headers point past the end of the volume",
                self.name
            )));
        }
        let pieces: Vec<_> = self.overlaps(range).collect();
        let count = pieces.len();
        Ok(pieces
            .into_iter()
            .enumerate()
            .map(|(i, (part, range))| {
                let mut at = part.offset;
                let (mut first, mut offset, mut last) = (None, 0, 0);
                for (s, segment) in part.segments.items.iter().enumerate() {
                    let next = at + u64::from(segment.size);
                    if first.is_none() && next > range.start {
                        (first, offset) = (Some(s), at);
                    }
                    last = s;
                    if next >= range.end {
                        break;
                    }
                    at = next;
                }
                FilePart {
                    segments: Segments {
                        items: part.segments.items[first.unwrap_or(last)..=last].to_vec(),
                        sizes_trusted: part.segments.sizes_trusted,
                        missing: Vec::new(),
                        corrupt: Vec::new(),
                    },
                    offset,
                    data: ByteRange {
                        start: range.start,
                        end: range.end,
                    },
                    split_after: split_after || i + 1 < count,
                    proof: part.proof.clone(),
                }
            })
            .collect())
    }
}

fn path_of(name: &str) -> Vec<String> {
    name.split(['/', '\\'])
        .filter_map(names::sanitize)
        .collect()
}

/// A posted file whole; its volume has a single part.
fn plain(v: Volume, origin: Origin) -> Option<Output> {
    let path = path_of(&v.name);
    let part = v.parts.into_iter().next()?;
    (!path.is_empty()).then_some(Output {
        path,
        meta: FileMeta::Nzb(NzbFile {
            segments: part.segments,
            proof: part.proof,
        }),
        origin,
    })
}

/// Checks a member's flags before it is imported. `encrypted` means with a scheme we
/// cannot decrypt.
fn streamable(name: &str, kind: &str, stored: bool, encrypted: bool) -> Result<(), Error> {
    if !stored {
        return Err(Error::Unsupported(format!(
            "{name}: compressed {kind} archives cannot be streamed; \
             only stored (uncompressed) archive contents are supported."
        )));
    }
    if encrypted {
        return Err(Error::Unsupported(format!(
            "{name}: {kind} encryption older than AES is not supported."
        )));
    }
    Ok(())
}

/// The key for `kdf` from the job's password, derived once per job off the runtime.
async fn key(job: &Job, name: &str, kdf: &Kdf) -> Result<Derived, Error> {
    let Some(password) = &job.password else {
        return Err(Error::Password(format!(
            "{name}: the archive is encrypted and no password could be resolved. \
             Add it to the NZB name as {{{{password}}}} or to the NZB's password metadata."
        )));
    };
    let cell = Arc::clone(
        job.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(kdf.clone())
            .or_default(),
    );
    let derived = cell
        .get_or_try_init(|| {
            let (kdf, password) = (kdf.clone(), password.clone());
            async move {
                let permit = DERIVATIONS
                    .acquire()
                    .await
                    .expect("DERIVATIONS is a static semaphore that is never closed");
                // A blocking task outlives a dropped caller (an inspection deadline, a
                // client that went away); this stops its rounds so it frees the slot.
                let stop = StopOnDrop::default();
                let flag = Arc::clone(&stop.0);
                match tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    kdf.derive_until(&password, &flag)
                })
                .await
                {
                    Ok(derived) => derived.map_err(|e| archive_error(job, name, &e)),
                    Err(e) => Err(failed(format!("{name}: key derivation failed: {e}"))),
                }
            }
        })
        .await?;
    Ok(derived.clone())
}

/// Sets its flag when dropped, which tells a key derivation to stop.
#[derive(Default)]
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// How to decrypt a member of plaintext `size` encrypted with `enc`.
async fn member_crypt(job: &Job, name: &str, enc: &Encryption, size: u64) -> Result<Crypt, Error> {
    let derived = key(job, name, &enc.kdf).await?;
    Ok(Crypt {
        key: derived.key.clone(),
        iv: enc.iv(&derived),
        size,
    })
}

struct Member {
    name: String,
    size: Option<u64>,
    stored: bool,
    encrypted: bool,
    /// From the first volume: the whole member is one CBC chain.
    crypt: Option<Encryption>,
    parts: Vec<FilePart>,
    /// The volume plaintext ranges the set lays this member out in, in volume order.
    pieces: Vec<Piece>,
}

/// One volume's plaintext bytes of a member, as the set lays them out.
struct Piece {
    /// Index into the set's volumes.
    vol: usize,
    /// The member's plaintext range in that volume.
    plain: Range<u64>,
    /// The member continues in a later volume.
    split: bool,
}

/// The meta of a member the set lays out as `pieces` of `vols`. Plaintext parts when every
/// volume is plaintext, or one CBC chain per encrypted volume it lies in. `own` is the
/// member's own encryption, when its headers carry one.
async fn member_meta(
    job: &Job,
    name: &str,
    own: Option<Crypt>,
    pieces: &[Piece],
    vols: &[&Volume],
) -> Result<FileMeta, Error> {
    let mut plain = Vec::with_capacity(pieces.len());
    let mut chains = Vec::new();
    for (i, piece) in pieces.iter().enumerate() {
        let Some(vol) = vols.get(piece.vol).copied() else {
            return Err(failed(format!("{name}: the set lost a volume")));
        };
        let split = piece.split || i + 1 < pieces.len();
        plain.extend(vol.part(piece.plain.clone(), split)?);
        if vol.crypt.is_some() {
            chains.push(encrypted_piece(job, name, vol, piece, split).await?);
        }
    }
    match (own, chains.is_empty()) {
        (Some(_), false) => Err(Error::Unsupported(format!(
            "{name}: encrypted inside an encrypted archive member"
        ))),
        (Some(crypt), true) => Ok(FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: plain,
            crypt: Some(crypt),
        })),
        (None, true) => Ok(FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: plain,
            crypt: None,
        })),
        (None, false) if chains.len() == pieces.len() => {
            Ok(FileMeta::Sliced(SlicedFile { slices: chains }))
        }
        (None, false) => Err(Error::Unsupported(format!(
            "{name}: a set that mixes encrypted and plain volumes cannot be streamed"
        ))),
    }
}

/// The chain `piece` holds in its encrypted volume: its parts cover the ciphertext blocks
/// that hold the member's plaintext, `skip` the bytes before them in the first block.
async fn encrypted_piece(
    job: &Job,
    name: &str,
    vol: &Volume,
    piece: &Piece,
    split: bool,
) -> Result<Slice, Error> {
    if !vol.slices.is_empty() {
        return Err(Error::Unsupported(format!(
            "{name}: a member of a file joined from several encrypted pieces cannot be streamed"
        )));
    }
    let Some(crypt) = &vol.crypt else {
        return Err(failed(format!(
            "{name}: no chain to read the volume through"
        )));
    };
    let block = u64::try_from(BLOCK).unwrap_or(u64::MAX);
    let (start, end) = (piece.plain.start, piece.plain.end);
    if end > crypt.size {
        return Err(Error::Missing(format!(
            "{name}: archive headers point past the end of the volume"
        )));
    }
    let at = start - start % block;
    if end.next_multiple_of(block) > vol.size() {
        return Err(Error::Missing(format!(
            "{name}: archive volumes end before the encrypted file"
        )));
    }
    Ok(Slice {
        parts: vol.part(at..end, split)?,
        crypt: Crypt {
            key: crypt.key.clone(),
            iv: vol.chain_iv(job, start).await?,
            size: end - at,
        },
        skip: u8::try_from(start - at).expect("less than a block"),
    })
}

/// Reads `vols` as one group of RAR volumes. `named` says their file names put them in
/// one set; without it the group is every volume known only by its signature, which
/// may hold unrelated archives.
async fn rar_set(
    job: &Arc<Job>,
    vols: Vec<Volume>,
    set: Option<usize>,
    named: bool,
) -> Result<Vec<Output>, Error> {
    let scans = join_all(vols.into_iter().map(|vol| {
        let job = Arc::clone(job);
        // A wrong password fails the key (RAR5) or the header decode (RAR4).
        async move {
            scan_rar(&job, vol, set)
                .await
                .inspect_err(|error| job.lock(set, error))
        }
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    job.note_set(set, ArchiveSet::scanned);
    let mut scans = scans;
    // Repeated numbers are interleaved sets; member names keep them apart.
    if scans.iter().all(|(_, v, ..)| v.number.is_some()) {
        scans.sort_by_key(|(_, v, ..)| v.number);
    } else if named {
        // The set lists `.part00` and `.part01` as one volume, in either order.
        scans.sort_by_cached_key(|(vol, ..)| part_place(&vol.name));
    }

    let chains = match rar_members(job, &scans, named) {
        // A volume that the NZB lists twice makes its members ambiguous. Keep that error if
        // the join still fails: a repair cannot tell the volumes apart.
        Err(error @ Error::Unrepairable(_)) if drop_copies(job, &mut scans) => {
            rar_members(job, &scans, named).or(Err(error))?
        }
        chains => chains?,
    };
    let volumes: Vec<&Volume> = scans.iter().map(|(vol, ..)| vol).collect();
    let mut members = Vec::new();
    for chain in chains {
        let mut member: Option<Member> = None;
        for (vol_at, entry) in chain {
            let (vol, _, entries, _) = &scans[vol_at];
            let e = &entries[entry];
            let part = vol.part(e.data.clone(), e.split_after)?;
            let member = member.get_or_insert_with(|| Member {
                name: e.name.clone(),
                size: e.size,
                stored: true,
                encrypted: false,
                crypt: e.crypt.clone(),
                parts: Vec::new(),
                pieces: Vec::new(),
            });
            member.parts.extend(part);
            member.pieces.push(Piece {
                vol: vol_at,
                plain: e.data.clone(),
                split: e.split_after,
            });
            member.stored &= e.stored;
            member.encrypted |= e.encrypted;
            member.size = e.size.or(member.size);
        }
        members.extend(member);
    }

    let mut out = Vec::new();
    for m in members {
        if m.encrypted {
            job.note_set(set, |s| s.seen(Encrypted::Data));
        }
        // An unencrypted packed member streams through unrar-rs over the whole set.
        let rar_packed = !m.stored && !m.encrypted && job.stream_compressed && m.size.is_some();
        if let Err(error) = streamable(
            &m.name,
            "RAR",
            m.stored || rar_packed,
            m.encrypted && m.crypt.is_none(),
        ) {
            job.unreadable(set, error, &m.name, m.size)?;
            continue;
        }
        let encrypted = m
            .pieces
            .iter()
            .any(|p| volumes.get(p.vol).is_some_and(|v| v.crypt.is_some()));
        if rar_packed && encrypted {
            job.unreadable(
                set,
                Error::Unsupported(format!(
                    "{}: a compressed member inside an encrypted member cannot be streamed",
                    m.name
                )),
                &m.name,
                m.size,
            )?;
            continue;
        }
        let crypt = match (&m.crypt, m.size) {
            (Some(enc), Some(size)) if m.encrypted => {
                match member_crypt(job, &m.name, enc, size).await {
                    Ok(crypt) => {
                        job.unlocked(set, &enc.kdf);
                        Some(crypt)
                    }
                    Err(error) => {
                        job.unreadable(set, error, &m.name, m.size)?;
                        continue;
                    }
                }
            }
            _ => None,
        };
        let len: u64 = m.pieces.iter().map(|p| p.plain.end - p.plain.start).sum();
        // A member's own encryption pads its data to whole blocks; bytes held in an
        // encrypted volume are cut to the member's plaintext.
        let expected = |size: u64| match &crypt {
            // A size too large to pad matches no posted length.
            Some(_) => size
                .checked_next_multiple_of(BLOCK as u64)
                .unwrap_or(u64::MAX),
            None => size,
        };
        if !rar_packed
            && ((m.encrypted && crypt.is_none())
                || m.size.is_some_and(|size| expected(size) != len))
        {
            return Err(Error::Missing(format!(
                "{}: RAR volumes are missing or inconsistent",
                m.name
            )));
        }
        let path = path_of(&m.name);
        if !path.is_empty() {
            if rar_packed {
                // The member decodes from the whole set, so its parts cover every
                // volume in set order, not just the member's packed ranges.
                let mut parts = Vec::new();
                for (vol, ..) in &scans {
                    parts.extend(vol.part(0..vol.size(), false)?);
                }
                out.push(Output {
                    path,
                    meta: FileMeta::Archive(ArchiveFile {
                        parts,
                        codec: Codec::Rar {
                            name: m.name.clone(),
                            password: job.password.clone(),
                        },
                        plain: m.size.unwrap_or(0),
                    }),
                    origin: Origin {
                        source: NameSource::ArchiveHeader,
                        set,
                    },
                });
                continue;
            }
            let meta = match member_meta(job, &m.name, crypt, &m.pieces, &volumes).await {
                Ok(meta) => meta,
                Err(error @ (Error::Unsupported(_) | Error::Password(_))) => {
                    job.unreadable(set, error, &m.name, m.size)?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            out.push(Output {
                path,
                meta,
                origin: Origin {
                    source: NameSource::ArchiveHeader,
                    set,
                },
            });
        }
    }
    job.note_set(set, ArchiveSet::checked);
    Ok(out)
}

/// Keeps one of the volumes with the same file name, size, headers and first 16 KB,
/// and returns whether any went. Some indexers list each file several times, also as
/// separate uploads.
fn drop_copies(
    job: &Job,
    scans: &mut Vec<(Volume, rar::Volume, Vec<rar::Entry>, Option<Format>)>,
) -> bool {
    let (mut kept, mut copies) = (HashMap::new(), HashSet::new());
    for (i, (vol, header, entries, _)) in scans.iter().enumerate() {
        // Compare only volumes that start with their first article, by what the job holds.
        let [part] = &vol.parts[..] else { continue };
        let (0, Some(first)) = (part.data.start, part.segments.items.first()) else {
            continue;
        };
        let want = usize::try_from(vol.size().min(HEAD as u64)).unwrap_or(HEAD);
        let Some(head) = job
            .bodies()
            .get(&first.id)
            .filter(|held| held.offset == 0 && held.data.len() as u64 == u64::from(first.size))
            .and_then(|held| held.data.get(..want).map(<[u8]>::to_vec))
        else {
            continue;
        };
        let volume = (&vol.name, vol.size(), header.number, head);
        let alike: &mut Vec<usize> = kept.entry(volume).or_default();
        match alike.iter_mut().find(|other| scans[**other].2 == *entries) {
            // The kept entry can mix the articles of two uploads.
            Some(other) if scans[*other].0.disputed => {
                copies.insert(std::mem::replace(other, i));
            }
            Some(_) => {
                copies.insert(i);
            }
            None => alike.push(i),
        }
    }
    let mut at = 0..scans.len();
    scans.retain(|_| at.next().is_some_and(|i| !copies.contains(&i)));
    !copies.is_empty()
}

/// The entries of each member to import as `(scan, entry)` pairs, in the order the
/// members start. Blocked members are left out.
fn rar_members(
    job: &Job,
    scans: &[(Volume, rar::Volume, Vec<rar::Entry>, Option<Format>)],
    named: bool,
) -> Result<Vec<Vec<(usize, usize)>>, Error> {
    let (mut parts, mut members) = (Vec::new(), Vec::new());
    for (vol, (volume, header, entries, format)) in scans.iter().enumerate() {
        let place = match names::classify(&volume.name) {
            Kind::Rar { volume: v, .. } if named => {
                Some(part_place(&volume.name).unwrap_or_else(|| v.into()))
            }
            _ => None,
        };
        for (entry, e) in entries.iter().enumerate() {
            let blocked = blocked(job, &e.name);
            if e.split_before || e.split_after {
                let num = header.number.map(u64::from);
                parts.push(Part {
                    vol,
                    entry,
                    e,
                    num,
                    place,
                    format: *format,
                    blocked,
                });
            } else if !blocked {
                members.push(vec![(vol, entry)]);
            }
        }
    }
    let split = if in_order(&parts) {
        joined(&parts)?
    } else {
        by_name(&parts, named)?
    };
    let at = |i: usize| (parts[i].vol, parts[i].entry);
    members.extend(split.into_iter().map(|c| c.into_iter().map(at).collect()));
    members.sort_unstable_by_key(|m| m[0]);
    Ok(members)
}

/// Whether the blocklist drops the member `name`. Patterns match the file name, not its
/// folder.
fn blocked(job: &Job, name: &str) -> bool {
    let leaf = name.rsplit(['/', '\\']).find_map(names::sanitize);
    leaf.is_some_and(|leaf| job.blocks(&leaf))
}

/// Whether an incomplete member is left out like a missing sidecar: plain, not media.
fn optional(name: &str) -> bool {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name);
    names::classify(leaf) == Kind::Plain && media::kind(leaf).is_none()
}

fn warn_incomplete(name: &str) {
    tracing::warn!(target: "infinidysk_queue::import", member = %name, reason = "RAR volumes are missing", "leaving out incomplete archive member");
}

fn rar_missing(name: &str, inconsistent: bool) -> Error {
    let or = if inconsistent { " or inconsistent" } else { "" };
    Error::Missing(format!("{name}: RAR volumes are missing{or}"))
}

/// Interleaved sets that a guess could mix: a repair cannot tell them apart either.
fn ambiguous(name: &str) -> Error {
    Error::Unrepairable(format!(
        "{name}: RAR continuation is ambiguous across volumes"
    ))
}

/// An entry that continues from an earlier volume or into a later one.
#[derive(Clone, Copy)]
struct Part<'a> {
    vol: usize,
    entry: usize,
    e: &'a rar::Entry,
    /// The volume number in the RAR headers.
    num: Option<u64>,
    /// The volume number in the file name, in a named set; see [`part_place`].
    place: Option<u64>,
    format: Option<Format>,
    blocked: bool,
}

impl<'a> Part<'a> {
    fn name(&self) -> &'a str {
        &self.e.name
    }

    fn head(&self) -> bool {
        !self.e.split_before
    }

    fn len(&self) -> u64 {
        self.e.data.end - self.e.data.start
    }
}

/// What the parts of a member so far say about the next one.
#[derive(Clone, Copy)]
struct RarChain {
    /// The header number of the first part.
    base: Option<u64>,
    size: Option<u64>,
    len: u64,
    /// The highest file number of all parts, and of those without a header number.
    place: Option<u64>,
    loose: Option<u64>,
    format: Option<Format>,
    stored: bool,
    encrypted: bool,
}

impl RarChain {
    fn new(head: &Part<'_>) -> Self {
        Self {
            base: head.num,
            size: head.e.size,
            len: head.len(),
            place: head.place,
            loose: head.place.filter(|_| head.num.is_none()),
            format: head.format,
            stored: head.e.stored,
            encrypted: head.e.encrypted,
        }
    }

    /// The chain with `p` as its part `pos`, if the headers allow it: header numbers count
    /// up from the first part, a part never comes from an earlier file than one whose
    /// place only the file names tell, and RAR4 and RAR5 or encrypted and plain parts never
    /// mix. `sized` also asks the sizes to agree, a
    /// middle part to leave bytes for the last one and the last one to fill the size.
    fn step(self, pos: u64, p: &Part<'_>, sized: bool) -> Option<Self> {
        let base = match (self.base, p.num) {
            (Some(b), Some(n)) if b.checked_add(pos) != Some(n) => return None,
            (None, Some(n)) => Some(n.checked_sub(pos)?),
            (b, _) => b,
        };
        let after = if p.num.is_some() {
            self.loose
        } else {
            self.place
        };
        let back = after.zip(p.place).is_some_and(|(a, b)| a > b);
        let mixed = p.format != self.format || p.e.encrypted != self.encrypted;
        if back || mixed || sized && !sizes_agree(self.size, p.e.size) {
            return None;
        }
        let next = Self {
            base,
            size: self.size.or(p.e.size),
            len: self.len.saturating_add(p.len()),
            place: self.place.max(p.place),
            loose: self.loose.max(p.place.filter(|_| p.num.is_none())),
            stored: self.stored && p.e.stored,
            ..self
        };
        let fits = |full| {
            if p.e.split_after {
                next.len < full
            } else {
                next.len == full
            }
        };
        (!sized || next.full().is_none_or(fits)).then_some(next)
    }

    /// The posted length of the whole member, if the headers tell it. Encrypted data is
    /// padded to whole blocks; a size too large to pad matches no length.
    fn full(&self) -> Option<u64> {
        let size = self.size.filter(|_| self.stored)?;
        let padded = size.checked_next_multiple_of(BLOCK as u64);
        Some(if self.encrypted {
            padded.unwrap_or(u64::MAX)
        } else {
            size
        })
    }
}

/// Whether file names order the volumes with split parts, so they can be joined the way
/// an unpacker does: the numbers in their names rise from volume to volume, header
/// numbers too where present, and no name starts or ends two members or goes on before
/// it starts.
fn in_order(parts: &[Part<'_>]) -> bool {
    let starts: HashSet<&str> = parts.iter().filter(|p| p.head()).map(Part::name).collect();
    let (mut started, mut ended) = (HashSet::new(), HashSet::new());
    let mut last: Option<(usize, Option<u64>, Option<u64>)> = None;
    parts.iter().all(|p| {
        let num = last.and_then(|(.., num)| num);
        let rises = match last {
            Some((vol, ..)) if vol == p.vol => true,
            Some((_, place, _)) => place < p.place && (p.num.is_none() || num < p.num),
            None => p.place.is_some(),
        };
        last = Some((p.vol, p.place, p.num.or(num)));
        let name = p.name();
        rises
            && if p.head() {
                started.insert(name)
            } else {
                // A member's parts come after its first and before its last part.
                !starts.contains(name)
                    || started.contains(name)
                        && !ended.contains(name)
                        && (p.e.split_after || ended.insert(name))
            }
    })
}

/// Joins the parts of a set that [`in_order`] accepts the way an unpacker does: a
/// continuation joins the open member with its name. Some posts rename the member after
/// the first volume, which unpackers ignore, so a continuation with a name no member
/// starts with joins the only open member, if it fits that member's size.
fn joined(parts: &[Part<'_>]) -> Result<Vec<Vec<usize>>, Error> {
    struct Started<'a> {
        head: Part<'a>,
        chain: Vec<usize>,
        state: RarChain,
        open: bool,
        /// No two of its headers gave different sizes.
        sized: bool,
    }
    let starts: HashSet<&str> = parts.iter().filter(|p| p.head()).map(Part::name).collect();
    let (mut members, mut headless) = (Vec::<Started<'_>>::new(), Vec::new());
    for (i, p) in parts.iter().enumerate() {
        if p.head() {
            let (head, chain, state) = (*p, vec![i], RarChain::new(p));
            let (open, sized) = (true, true);
            members.push(Started {
                head,
                chain,
                state,
                open,
                sized,
            });
            continue;
        }
        // A part of the same name joins whatever sizes the headers give; the member
        // fails once whole if any two disagree.
        let step = |m: &Started<'_>, p: &Part<'_>, sized| {
            let last = &parts[*m.chain.last()?];
            let pos = m.chain.len() as u64;
            (m.open && last.vol != p.vol && !skips(last, p))
                .then(|| m.state.step(pos, p, sized))
                .flatten()
        };
        let own = members
            .iter()
            .rposition(|m| m.open && m.head.name() == p.name());
        let join = if let Some(j) = own {
            step(&members[j], p, false).map(|state| (j, state))
        } else if starts.contains(p.name()) {
            None
        } else {
            // When the volume after an open member continues nothing, the file names are
            // wrong and do not keep the part from that member. Blocked members that
            // compete only for blocked or sidecar parts concern no output.
            let free = Part { place: None, ..*p };
            let sized = || members.iter().enumerate().filter(|(_, m)| m.sized);
            let astray = |m: &Started<'_>| {
                let next = m.state.place.and_then(|n| n.checked_add(1));
                uncut(parts, next, |e| e.split_before) && step(m, &free, true).is_some()
            };
            let rivals = sized().filter(|(_, m)| astray(m) || step(m, p, true).is_some());
            let rivals: Vec<_> = rivals.map(|(_, m)| &m.head).collect();
            let lost = |q: &Part<'_>| (q.blocked, optional(q.name()));
            if rivals.len() > 1 && (rivals.iter().any(|h| !h.blocked) || lost(p) == (false, false))
            {
                let first = rivals.into_iter().chain([p]).min_by_key(|q| lost(q));
                return Err(ambiguous(first.unwrap_or(p).name()));
            }
            let fit = sized().find_map(|(j, m)| Some((j, step(m, p, true)?)));
            // Blocked members and sidecars whose headers disagree are left out anyway.
            let open = members
                .iter()
                .filter(|m| m.open && !m.head.blocked && (m.sized || !optional(m.head.name())));
            fit.filter(|_| open.count() <= 1)
        };
        let Some((j, state)) = join else {
            headless.push(i);
            continue;
        };
        let m = &mut members[j];
        m.sized &= sizes_agree(m.state.size, p.e.size);
        (m.state, m.open) = (state, p.e.split_after);
        m.chain.push(i);
    }
    let (mut chains, mut error) = (Vec::new(), None);
    let mut dropped = Vec::new();
    for m in members {
        let whole = !m.open && m.state.full().is_none_or(|full| full == m.state.len);
        if whole && m.sized {
            chains.push(m.chain);
            continue;
        }
        dropped.extend(&m.chain[1..]);
        let name = m.head.name();
        // An incomplete blocked member must not hide a renamed part of a required one.
        let lost = m.chain[1..].iter().map(|&i| &parts[i]);
        let mut lost = lost.filter(|p| m.head.blocked && !p.blocked && !optional(p.name()));
        if let Some(p) = lost.next() {
            error.get_or_insert_with(|| rar_missing(p.name(), false));
        } else if !m.head.blocked && !optional(name) {
            error.get_or_insert_with(|| rar_missing(name, !m.open));
        } else if !m.head.blocked {
            warn_incomplete(name);
        }
    }
    for &i in &headless {
        let name = parts[i].name();
        if !parts[i].blocked && !optional(name) {
            error.get_or_insert_with(|| rar_missing(name, false));
        } else if !parts[i].blocked {
            warn_incomplete(name);
        }
    }
    dropped.extend(headless);
    unrivalled(parts, chains, &dropped, true, error)
}

/// The place of a `.partNN.rar` file. [`names::classify`] counts `.part00` and `.part01`
/// as one place, which would hide a missing `.part01`. Bit 32 keeps these places apart
/// from those of `.rar` and `.rNN` names, so the two schemes never look adjacent.
fn part_place(name: &str) -> Option<u64> {
    let lower = name.to_ascii_lowercase();
    let (_, n) = lower.strip_suffix(".rar")?.rsplit_once(".part")?;
    let n: u32 = n
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| n.parse().ok())??;
    Some(u64::from(n) | 1 << 32)
}

/// Whether the volume with this file number has split parts but none that is `cut`, for
/// parts in file order.
fn uncut(parts: &[Part<'_>], place: Option<u64>, cut: fn(&rar::Entry) -> bool) -> bool {
    let from = parts.partition_point(|p| p.place < place);
    let there = || parts[from..].iter().take_while(|p| p.place == place);
    place.is_some() && there().next().is_some() && !there().any(|p| cut(p.e))
}

/// Whether the file names are wrong about a middle part: they put it in the first volume,
/// or next to a volume that has split parts but none to join it with.
fn misnamed(parts: &[Part<'_>], p: &Part<'_>) -> bool {
    let Some(place) = p.place else { return false };
    let before = place.checked_sub(1);
    // `.part00` or, if there is none, `.part01`; `.rar` in the other scheme.
    let first = place & u64::from(u32::MAX) <= place >> 32;
    first && !parts.iter().any(|q| q.place == before)
        || uncut(parts, before, |e| e.split_after)
        || uncut(parts, place.checked_add(1), |e| e.split_before)
}

/// Whether the file names do not show that `p` is in the file after `q`, and a header
/// number that [`RarChain::step`] would check is missing. A known size does not settle it:
/// another member may end with as many bytes.
fn skips(q: &Part<'_>, p: &Part<'_>) -> bool {
    let next = q
        .place
        .zip(p.place)
        .is_none_or(|(a, b)| a.checked_add(1) == Some(b));
    !next && (q.num.is_none() || p.num.is_none())
}

/// Joins parts by member name, for volumes their file names do not order. Each start needs
/// exactly one complete chain of parts with its name or, in a named set, one that the
/// headers prove with renamed parts; see [`proven`]. A part that could belong elsewhere
/// fails the set rather than risk a member made of two files' bytes.
fn by_name(parts: &[Part<'_>], named: bool) -> Result<Vec<Vec<usize>>, Error> {
    let mut names: BTreeMap<&str, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for (i, p) in parts.iter().enumerate() {
        let (heads, rest) = names.entry(p.name()).or_default();
        if p.head() { heads } else { rest }.push(i);
    }
    // In a named set a spare last part may be the renamed last part of the one incomplete
    // blocked member it completes.
    let absorbed = |i: usize| {
        let p = &parts[i];
        if !named || p.e.split_after {
            return false;
        }
        let closes = |&(h, b): &(usize, &Part<'_>)| {
            b.blocked
                && b.head()
                && b.vol != p.vol
                && b.name() != p.name()
                && !skips(b, p)
                && RarChain::new(b).step(1, p, true).is_some()
                && matches!(complete(parts, h, &names[b.name()].1), Found::None)
        };
        let mut heads = parts.iter().enumerate().filter(closes);
        heads.next().is_some() && heads.next().is_none()
    };
    let unplaced: Vec<Part<'_>> = parts.iter().map(|p| Part { place: None, ..*p }).collect();
    let mut owners = vec![0_usize; parts.len()];
    let (mut chains, mut incomplete) = (Vec::new(), Vec::new());
    let mut open_heads = Vec::new();
    for (&name, (heads, rest)) in &names {
        let blocked = heads.iter().chain(rest).any(|&i| parts[i].blocked);
        let loose = heads.iter().chain(rest).any(|&i| parts[i].num.is_none());
        let (mut open, first) = (Vec::new(), chains.len());
        for &h in heads {
            let gap = |c: &[usize]| c.windows(2).any(|w| skips(&parts[w[0]], &parts[w[1]]));
            match complete(parts, h, rest) {
                Found::One(chain) if gap(&chain) => open.push(h),
                Found::One(chain) => {
                    for &i in &chain[1..] {
                        owners[i] += 1;
                    }
                    chains.push(chain);
                }
                Found::None => open.push(h),
                Found::Many if blocked => open.push(h),
                Found::Many => return Err(ambiguous(name)),
            }
        }
        if blocked {
            // A blocked start that shares a part, or that only file names keep from
            // another part, stays open to compete.
            let doubt = |c: &&Vec<usize>| {
                c[1..].iter().any(|&i| owners[i] > 1)
                    || loose && matches!(complete(&unplaced, c[0], rest), Found::Many)
            };
            open.extend(chains[first..].iter().filter(doubt).map(|c| c[0]));
        }
        open_heads.extend(&open);
        if blocked {
            continue;
        }
        let used = |i: &usize| owners[*i] > 0;
        let spare: Vec<usize> = rest.iter().copied().filter(|i| !used(i)).collect();
        // A part two chains use, or a start without a chain or a spare middle part that
        // could lead into a used part, leaves doubt about which member a part is in.
        let middles = spare
            .iter()
            .filter(|&&i| parts[i].e.split_after && parts[i].num != Some(0));
        let starts: Vec<usize> = open.iter().chain(middles).copied().collect();
        let leads_in =
            |ps: &[Part<'_>], a: &usize| rest.iter().any(|b| used(b) && leads(&ps[*a], &ps[*b]));
        if rest.iter().any(|&i| owners[i] > 1) || starts.iter().any(|a| leads_in(parts, a)) {
            return Err(ambiguous(name));
        }
        // File names can be listed in any order, so where header numbers are missing, the
        // order of the files alone must not keep a start or a part from a used chain.
        if loose && (heads.len() > 1 || !(open.is_empty() && spare.is_empty())) {
            let doubt = |h: &usize| match complete(&unplaced, *h, rest) {
                Found::Many => true,
                Found::One(chain) => open.contains(h) && chain[1..].iter().any(used),
                Found::None => false,
            };
            if heads.iter().any(doubt) || starts.iter().any(|a| leads_in(&unplaced, a)) {
                return Err(ambiguous(name));
            }
        }
        let left = spare.iter().copied().filter(|&i| !absorbed(i));
        let left: Vec<usize> = open.iter().copied().chain(left).collect();
        if left.is_empty() {
            continue;
        }
        incomplete.push((name, left));
        if optional(name) {
            continue;
        }
        // A middle part that could follow either of two open starts, or one of two that
        // could follow one start, when a last part could end the member.
        let mut taken = HashSet::new();
        let ends = rest.iter().any(|&i| !parts[i].e.split_after);
        for &h in open.iter().filter(|_| ends) {
            let mut fits = spare.iter().filter(|&&c| {
                let (head, c) = (&parts[h], &parts[c]);
                c.e.split_after
                    && c.vol != head.vol
                    && RarChain::new(head).step(1, c, true).is_some()
            });
            let first = fits.next();
            if fits.next().is_some() || first.is_some_and(|c| !taken.insert(*c)) {
                return Err(ambiguous(name));
            }
        }
    }
    let spare: Vec<usize> = (0..parts.len())
        .filter(|&i| !parts[i].head() && owners[i] == 0)
        .collect();
    // Only a named set renames parts.
    let renamed = if named { &spare[..] } else { &[] };
    // A start that spare parts could finish in two ways, or with a part another open start
    // could use, is in doubt; the listing order settles neither. A blocked start only
    // competes, and a doubt names a required member first.
    let mut taken: HashMap<usize, usize> = HashMap::new();
    let mut kept = HashSet::new();
    open_heads.sort_by_cached_key(|&h: &usize| (parts[h].blocked, optional(parts[h].name())));
    for &h in &open_heads {
        let blocked = parts[h].blocked;
        let chain = match complete(&unplaced, h, renamed) {
            Found::One(chain) => chain,
            Found::Many if !blocked => return Err(ambiguous(parts[h].name())),
            // A blocked start that could go on in several ways competes for every part it
            // could lead into that another start uses or that a required member may need.
            Found::Many => {
                let lost = |&i: &usize| {
                    let owner = taken.get(&i).map(|&o| &parts[o]);
                    let p = owner.unwrap_or(&parts[i]);
                    let needed = owner.is_some() || !p.blocked && !optional(p.name());
                    (needed && leads(&unplaced[h], &unplaced[i])).then(|| p.name())
                };
                if let Some(name) = renamed.iter().filter_map(lost).min() {
                    return Err(ambiguous(name));
                }
                continue;
            }
            Found::None => continue,
        };
        for &i in &chain[1..] {
            if let Some(&owner) = taken.get(&i) {
                return Err(ambiguous(parts[owner].name()));
            }
            // A blocked start claims only a part that a required member may need.
            if !blocked {
                taken.insert(i, h);
            } else if !parts[i].blocked && !optional(parts[i].name()) {
                taken.insert(i, i);
            }
        }
        // As in [`joined`], a part with the name of another start is not a renamed one.
        let own = |&i: &usize| {
            let name = parts[i].name();
            name == parts[h].name() || names[name].0.is_empty()
        };
        if !blocked && chain[1..].iter().all(own) && proven(&unplaced, &chain, &open_heads, &spare)
        {
            kept.extend(chain.iter().copied());
            chains.push(chain);
        }
    }
    let mut error = None;
    for (name, left) in incomplete {
        if left.iter().all(|i| kept.contains(i)) {
            continue;
        }
        if optional(name) {
            warn_incomplete(name);
        } else {
            error.get_or_insert_with(|| rar_missing(name, false));
        }
    }
    unrivalled(&unplaced, chains, &spare, named, error)
}

/// Whether the headers alone prove a complete `chain` with renamed parts: each part has a
/// volume number and the member's size, and no other open start or spare middle part could
/// lead into one of them.
fn proven(parts: &[Part<'_>], chain: &[usize], open_heads: &[usize], spare: &[usize]) -> bool {
    let middles = spare.iter().filter(|&&i| parts[i].e.split_after);
    let members: HashSet<usize> = chain.iter().copied().collect();
    let mut others = open_heads
        .iter()
        .chain(middles)
        .filter(|i| !members.contains(i));
    chain
        .iter()
        .all(|&i| parts[i].num.is_some() && parts[i].e.size.is_some())
        && !others.any(|&o| chain[1..].iter().any(|&i| leads(&parts[o], &parts[i])))
}

/// The complete `chains`, then `error`. A `spare` part that no complete chain uses and
/// that could take the place of a part of a complete member leaves doubt about which bytes
/// are the member's; only in a `named` set may it carry another member's name. A blocked
/// member that such a part could continue settles none of its parts that have no header
/// number or another name, and fails a required member it took a part of.
fn unrivalled(
    parts: &[Part<'_>],
    mut chains: Vec<Vec<usize>>,
    spare: &[usize],
    named: bool,
    error: Option<Error>,
) -> Result<Vec<Vec<usize>>, Error> {
    // Whether one of `rivals` could be part `pos` of `chain` for some `pos`.
    let contested = |chain: &[usize], rivals: &[usize]| {
        let mut state = RarChain::new(&parts[chain[0]]);
        let whole = (1..).zip(&chain[1..]).fold(state, |state, (pos, &i)| {
            state.step(pos, &parts[i], false).unwrap_or(state)
        });
        (1..chain.len()).any(|pos| {
            // A rival middle must follow the previous part as surely as a join. The file
            // names do not place a rival last part, nor a middle that they misplace and
            // that could replace the one in the chain.
            let held = &parts[chain[pos]];
            let fits = |&r: &usize| {
                let (q, prev) = (&parts[r], &parts[chain[pos - 1]]);
                let step = |q| state.step(pos as u64, q, true);
                let swaps = |next: RarChain| {
                    held.e.split_after
                        && held.len() == q.len()
                        && next.base.zip(whole.base).is_none_or(|(a, b)| a == b)
                        && next.full().is_none_or(|full| full == whole.len)
                        && misnamed(parts, q)
                };
                (named || q.name() == parts[chain[0]].name())
                    && step(&Part { place: None, ..*q }).is_some_and(|next| {
                        !q.e.split_after || step(q).is_some() && !skips(prev, q) || swaps(next)
                    })
                    && !chain.contains(&r)
                    && chain[..pos].iter().all(|&j| parts[j].vol != q.vol)
            };
            let found = rivals.iter().any(fits);
            state = state.step(pos as u64, held, false).unwrap_or(state);
            found
        })
    };
    let mut rivals = spare.to_vec();
    for chain in chains
        .iter()
        .filter(|c| parts[c[0]].blocked && contested(c, spare))
    {
        let name = parts[chain[0]].name();
        let required = |&&i: &&usize| !parts[i].blocked && !optional(parts[i].name());
        if let Some(&i) = chain[1..].iter().find(required) {
            return Err(ambiguous(parts[i].name()));
        }
        let loose = |&&i: &&usize| parts[i].num.is_none() || parts[i].name() != name;
        rivals.extend(chain[1..].iter().filter(loose));
    }
    if let Some(chain) = chains
        .iter()
        .find(|c| !parts[c[0]].blocked && contested(c, &rivals))
    {
        return Err(ambiguous(parts[chain[0]].name()));
    }
    chains.retain(|c| !parts[c[0]].blocked);
    error.map_or(Ok(chains), Err)
}

/// Whether `b` could come after `a` in one member, with or without parts between them.
fn leads(a: &Part<'_>, b: &Part<'_>) -> bool {
    let nums = a.num.zip(b.num);
    let unnumbered = a.num.is_none() && b.num.is_none();
    let back = unnumbered && a.place.zip(b.place).is_some_and(|(x, y)| x > y);
    if a.vol == b.vol
        || a.format != b.format
        || a.e.encrypted != b.e.encrypted
        || !sizes_agree(a.e.size, b.e.size)
        || nums.is_some_and(|(x, y)| y <= x)
        || back
    {
        return false;
    }
    let next = nums.is_some_and(|(x, y)| x.checked_add(1) == Some(y));
    let len = a.len().saturating_add(b.len());
    let both = RarChain {
        size: a.e.size.or(b.e.size),
        stored: a.e.stored && b.e.stored,
        ..RarChain::new(a)
    };
    // A middle part `a` leaves room for its head. Without both numbers, a last part may
    // follow the head `a` at once or after a gap.
    both.full()
        .is_none_or(|full| match (a.head(), next, b.e.split_after) {
            (true, true, false) => len == full,
            (true, true, true) => len <= full,
            (true, false, false) if nums.is_none() => len <= full,
            _ => len < full,
        })
}

enum Found {
    None,
    One(Vec<usize>),
    Many,
}

/// The complete chains from the start `head` through the continuations in `pool`, up to
/// two. A search that runs too long counts as two. It keeps its own stack, so thousands
/// of volumes cannot overflow the thread's.
fn complete(parts: &[Part<'_>], head: usize, pool: &[usize]) -> Found {
    let first = &parts[head];
    let fits = |p: &Part<'_>| {
        p.vol != first.vol
            && p.format == first.format
            && p.e.encrypted == first.e.encrypted
            && sizes_agree(first.e.size, p.e.size)
    };
    let pool: Vec<usize> = pool.iter().copied().filter(|&i| fits(&parts[i])).collect();
    let (ends, middles): (Vec<&Part<'_>>, Vec<_>) = pool
        .iter()
        .map(|&i| &parts[i])
        .partition(|p| !p.e.split_after);
    // Without a last part, or with too few bytes for the whole size, no chain completes.
    let most = |full: u64| {
        let longest = ends.iter().map(|p| p.len()).max().unwrap_or(0);
        let all = middles
            .iter()
            .fold(first.len(), |n, p| n.saturating_add(p.len()));
        pool.iter().all(|&i| parts[i].e.stored) && all.saturating_add(longest) < full
    };
    if ends.is_empty() || RarChain::new(first).full().is_some_and(most) {
        return Found::None;
    }
    let pool = &pool[..];
    let vols = parts.iter().map(|p| p.vol + 1).max().unwrap_or(0);
    let mut by_num: HashMap<Option<u64>, Vec<usize>> = HashMap::new();
    for &i in pool {
        by_num.entry(parts[i].num).or_default().push(i);
    }
    let get = |num| by_num.get(&num).map_or(&[][..], Vec::as_slice);
    // The continuations that may be part `pos` of a chain whose first part is `base`.
    let candidates = |base: Option<u64>, pos: u64| match base {
        Some(b) => [
            b.checked_add(pos).map_or(&[][..], |n| get(Some(n))),
            get(None),
        ],
        None => [pool, &[]],
    };
    // The bytes in parts with each number or a higher one, and in those without a number.
    // A chain that the parts after it cannot fill is given up at once; otherwise a single
    // unnumbered volume in a long set would use up the budget.
    let sum = |ps: &[usize]| {
        ps.iter()
            .map(|&i| parts[i].len())
            .fold(0, u64::saturating_add)
    };
    let mut from: BTreeMap<u64, u64> = BTreeMap::new();
    for (num, ps) in &by_num {
        from.extend(num.map(|n| (n, sum(ps))));
    }
    let mut numbered = 0_u64;
    for bytes in from.values_mut().rev() {
        numbered = numbered.saturating_add(*bytes);
        *bytes = numbered;
    }
    let loose = sum(get(None));
    let fills = |next: &RarChain, pos: u64, used: u64| {
        let after = next.base.map_or(numbered, |base| {
            let later = from
                .range(base.saturating_add(pos).saturating_add(1)..)
                .next();
            later.map_or(0, |(_, &bytes)| bytes)
        });
        let left = after.saturating_add(loose.saturating_sub(used));
        next.full()
            .is_none_or(|full| next.len.saturating_add(left) >= full)
    };
    let mut in_chain = vec![false; vols];
    in_chain[parts[head].vol] = true;
    let mut chain = vec![head];
    // One frame per part of `chain`: the chain up to that part, the bytes of its
    // continuations without a number, and candidates tried.
    let mut stack = vec![(RarChain::new(&parts[head]), 0_u64, 0_usize)];
    let (mut found, mut budget) = (None, (parts.len() * 8).max(4_096));
    while let Some((state, used, tried)) = stack.last_mut() {
        let (state, used, pos) = (*state, *used, chain.len() as u64);
        let [numbered, unnumbered] = candidates(state.base, pos);
        let next = numbered.get(*tried);
        let next = next.or_else(|| unnumbered.get(*tried - numbered.len()));
        *tried += 1;
        let Some(&i) = next else {
            stack.pop();
            if let Some(j) = chain.pop() {
                in_chain[parts[j].vol] = false;
            }
            continue;
        };
        let p = &parts[i];
        let Some(next) = (!in_chain[p.vol])
            .then(|| state.step(pos, p, true))
            .flatten()
        else {
            continue;
        };
        let used = used.saturating_add(p.num.map_or(p.len(), |_| 0));
        if p.e.split_after && !fills(&next, pos, used) {
            continue;
        }
        if budget == 0 || !p.e.split_after && found.is_some() {
            return Found::Many;
        }
        budget -= 1;
        if p.e.split_after {
            in_chain[p.vol] = true;
            chain.push(i);
            stack.push((next, used, 0));
        } else {
            found = Some([&chain[..], &[i]].concat());
        }
    }
    found.map_or(Found::None, Found::One)
}

/// Whether two headers can describe one member: a size a header leaves out fits any.
fn sizes_agree(a: Option<u64>, b: Option<u64>) -> bool {
    a.zip(b).is_none_or(|(a, b)| a == b)
}

async fn scan_rar(
    job: &Job,
    vol: Volume,
    set: Option<usize>,
) -> Result<(Volume, rar::Volume, Vec<rar::Entry>, Option<Format>), Error> {
    let mut scanner = rar::Scanner::new();
    let mut entries = Vec::new();
    let (mut at, mut buf) = (0, Vec::new());
    loop {
        match scanner
            .next(at, &buf)
            .map_err(|e| archive_error(job, &vol.name, &e))?
        {
            rar::Step::Need { offset, len } => {
                // Volumes may end without an end-of-archive header. Headers sit in the
                // volume's plaintext, which is shorter than its ciphertext.
                let plain = vol.plain_size();
                if offset >= plain {
                    break;
                }
                let have = buf.len() as u64;
                if offset == at && (have >= len || at + have >= plain) {
                    return Err(Error::Missing(format!(
                        "{}: RAR headers run past the end of the volume",
                        vol.name
                    )));
                }
                buf = vol.read(job, offset, len).await?;
                at = offset;
            }
            rar::Step::Entry(entry) => {
                // In RAR5, `volume.number` comes from the main header and no file header
                // can follow a `split_after` entry in the same volume.
                let stop = scanner.format() == Some(Format::Rar5) && entry.split_after;
                entries.push(entry);
                if stop {
                    break;
                }
            }
            rar::Step::Key(kdf) => {
                job.note_set(set, |s| {
                    s.rar(scanner.format());
                    s.seen(Encrypted::Headers);
                });
                let derived = key(job, &vol.name, &kdf).await?;
                scanner.add_key(kdf, derived);
            }
            rar::Step::End { .. } => break,
        }
    }
    job.note_set(set, |s| s.rar(scanner.format()));
    let header = scanner.volume().clone();
    Ok((vol, header, entries, scanner.format()))
}

fn archive_error(job: &Job, name: &str, error: &infinidysk_archive::Error) -> Error {
    match error {
        infinidysk_archive::Error::WrongPassword => {
            Error::Password(format!("{name}: wrong archive password."))
        }
        // Only PAR2 can tell a damaged header from a wrong password, so let a repair check
        // the posted bytes when one may follow. An inner NZB has no queued source of its own:
        // its repair would replace the wrapper, and an ambiguous failure cannot justify that.
        infinidysk_archive::Error::EncryptedHeader => {
            let reason =
                format!("{name}: wrong archive password, or the encrypted header is damaged.");
            if job.repair && job.source.is_some() {
                failed(reason)
            } else {
                Error::Password(reason)
            }
        }
        other => failed(format!("{name}: {other}")),
    }
}

async fn sevenzip_set(
    job: &Job,
    vols: Vec<Volume>,
    numbers: &[u32],
    set: Option<usize>,
) -> Result<Vec<Output>, Error> {
    let name = vols.first().map_or_default(|v| v.name.clone());
    if numbers.iter().enumerate().any(|(i, n)| *n as usize != i) {
        return Err(Error::Missing(format!("{name}: 7z volumes are missing")));
    }
    // 7z offsets index the archive's plaintext, which is shorter than an encrypted
    // volume's ciphertext once it is padded to whole blocks.
    let starts: Vec<u64> = vols
        .iter()
        .scan(0, |start, v| {
            let s = *start;
            *start += v.plain_size();
            Some(s)
        })
        .collect();
    let total = starts
        .last()
        .zip(vols.last())
        .map_or(0, |(s, v)| s + v.plain_size());

    let mut reader = sevenzip::Reader::new();
    let (mut at, mut buf) = (0, Vec::new());
    let entries = loop {
        // A wrong password fails the header decode; 7z keys take any password.
        match reader
            .next(at, &buf)
            .map_err(|e| archive_error(job, &name, &e))
            .inspect_err(|error| job.lock(set, error))?
        {
            sevenzip::Step::Need { offset, len } => {
                if offset.saturating_add(len) > total || (offset == at && buf.len() as u64 >= len) {
                    return Err(Error::Missing(format!(
                        "{name}: 7z headers point past the end of the archive"
                    )));
                }
                buf.clear();
                for (v, &start) in vols.iter().zip(&starts) {
                    let end = start + v.plain_size();
                    if end <= offset || start >= offset + len {
                        continue;
                    }
                    let from = offset.max(start) - start;
                    let to = (offset + len).min(end) - start;
                    buf.extend(v.read(job, from, to - from).await?);
                }
                at = offset;
            }
            sevenzip::Step::Key(kdf) => {
                job.note_set(set, |s| s.seen(Encrypted::Headers));
                let derived = key(job, &name, &kdf)
                    .await
                    .inspect_err(|error| job.lock(set, error))?;
                reader.add_key(kdf, derived);
            }
            sevenzip::Step::Done(entries) => break entries,
        }
    };
    job.note_set(set, ArchiveSet::scanned);

    let mut out = Vec::new();
    for e in entries {
        // Mapping an entry rescans every volume's segments and may not await, so a large
        // archive would otherwise run past the inspection deadline without a cancel point.
        tokio::task::consume_budget().await;
        if job.blocks(&e.name) {
            continue;
        }
        if e.encrypted {
            job.note_set(set, |s| s.seen(Encrypted::Data));
        }
        // A compressed member's packed range maps onto the volumes like a stored one.
        let codec = match &e.packed {
            Some(packed) if !e.encrypted => match &packed.method {
                sevenzip::Method::Lzma(props) if job.stream_compressed => {
                    Some(Codec::Lzma(props.clone()))
                }
                sevenzip::Method::Lzma2(dict) if job.stream_compressed => {
                    Some(Codec::Lzma2Dict(*dict))
                }
                _ => None,
            },
            _ => None,
        };
        let packed_range = e
            .packed
            .as_ref()
            .filter(|_| codec.is_some())
            .map(|p| p.range.clone());
        let range = e.data.clone().or(packed_range);
        let pieces = match &range {
            Some(range) => {
                let mut pieces = Vec::new();
                for (vol, &start) in (0..).zip(&starts) {
                    let end = start + vols[vol].plain_size();
                    if end <= range.start || start >= range.end {
                        continue;
                    }
                    pieces.push(Piece {
                        vol,
                        plain: range.start.max(start) - start..range.end.min(end) - start,
                        split: range.end > end,
                    });
                }
                pieces
            }
            None if e.size == 0 => Vec::new(),
            None => {
                if let Err(error) = streamable(&e.name, "7z", false, e.encrypted) {
                    job.unreadable(set, error, &e.name, Some(e.size))?;
                }
                continue;
            }
        };
        let encrypted = pieces
            .iter()
            .any(|p| vols.get(p.vol).is_some_and(|v| v.crypt.is_some()));
        // A compressed member is decoded from its packed bytes, which the decoders read
        // without a chain, so one inside an encrypted volume cannot be streamed.
        if codec.is_some() && encrypted {
            job.unreadable(
                set,
                Error::Unsupported(format!(
                    "{}: a compressed member inside an encrypted member cannot be streamed",
                    e.name
                )),
                &e.name,
                Some(e.size),
            )?;
            continue;
        }
        let own = match &e.crypt {
            Some(enc) => match member_crypt(job, &e.name, enc, e.size).await {
                Ok(crypt) => Some(crypt),
                Err(error) => {
                    job.unreadable(set, error, &e.name, Some(e.size))?;
                    continue;
                }
            },
            None => None,
        };
        let path = path_of(&e.name);
        if !path.is_empty() {
            let views: Vec<&Volume> = vols.iter().collect();
            let meta = match codec {
                // Compressed members decode from their packed ranges, which lie in plain
                // volumes: a compressed member in an encrypted one was refused above.
                Some(codec) => {
                    let mut parts = Vec::new();
                    for piece in &pieces {
                        parts.extend(vols[piece.vol].part(piece.plain.clone(), piece.split)?);
                    }
                    FileMeta::Archive(ArchiveFile {
                        parts,
                        codec,
                        plain: e.size,
                    })
                }
                None => match member_meta(job, &e.name, own, &pieces, &views).await {
                    Ok(meta) => meta,
                    Err(error @ (Error::Unsupported(_) | Error::Password(_))) => {
                        job.unreadable(set, error, &e.name, Some(e.size))?;
                        continue;
                    }
                    Err(error) => return Err(error),
                },
            };
            out.push(Output {
                path,
                meta,
                origin: Origin {
                    source: NameSource::ArchiveHeader,
                    set,
                },
            });
        }
    }
    job.note_set(set, ArchiveSet::checked);
    Ok(out)
}

/// Imports a single-file ZIP: reads the central directory from the archive's tail and
/// maps every member onto the volume's segments. Stored members import like RAR's; deflate
/// members import as [`FileMeta::Archive`] when `archives.stream_compressed` allows it.
/// Encrypted members and unsupported methods keep the clear not-streamable reason.
async fn zip_set(
    job: &Job,
    mut vols: Vec<Volume>,
    set: Option<usize>,
) -> Result<Vec<Output>, Error> {
    let name = vols.first().map_or_default(|v| v.name.clone());
    if vols.len() != 1 {
        return Err(Error::Unsupported(format!(
            "{name}: split ZIP archives (.zip.001, …) cannot be streamed yet"
        )));
    }
    let vol = vols.pop().expect("one volume above");
    let size = vol.plain_size();
    // The end-of-central-directory record and the directory sit at the archive's end;
    // 2 MiB covers the directory of any realistic release within the inspect budget.
    let tail_len = size.min(2 * 1024 * 1024);
    let tail = vol.read(job, size - tail_len, tail_len).await?;
    let entries = zip::central_directory(&tail, size).map_err(|e| archive_error(job, &name, &e))?;
    job.note_set(set, ArchiveSet::scanned);
    let mut out = Vec::new();
    for e in &entries {
        if job.blocks(&e.name) {
            continue;
        }
        let path = path_of(&e.name);
        if path.is_empty() {
            continue;
        }
        if e.encrypted {
            job.unreadable(
                set,
                Error::Unsupported(format!("{}: ZIP encryption cannot be streamed.", e.name)),
                &e.name,
                Some(e.size),
            )?;
            continue;
        }
        let local = vol.read(job, e.local_offset, zip::LOCAL_LEN as u64).await?;
        let data_start = e
            .data_offset(&local)
            .map_err(|e| archive_error(job, &name, &e))?;
        let data_end = data_start.saturating_add(e.compressed_size);
        let piece = Piece {
            vol: 0,
            plain: data_start..data_end,
            split: false,
        };
        let meta = match e.method {
            zip::Method::Stored => {
                match member_meta(job, &e.name, None, std::slice::from_ref(&piece), &[&vol]).await {
                    Ok(meta) => meta,
                    Err(error @ (Error::Unsupported(_) | Error::Password(_))) => {
                        job.unreadable(set, error, &e.name, Some(e.size))?;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            zip::Method::Deflate if job.stream_compressed && vol.crypt.is_none() => {
                FileMeta::Archive(ArchiveFile {
                    parts: vol.part(data_start..data_end, false)?,
                    codec: Codec::Deflate,
                    plain: e.size,
                })
            }
            zip::Method::Deflate if job.stream_compressed => {
                job.unreadable(
                    set,
                    Error::Unsupported(format!(
                        "{}: a compressed member inside an encrypted member cannot be streamed",
                        e.name
                    )),
                    &e.name,
                    Some(e.size),
                )?;
                continue;
            }
            zip::Method::Deflate => {
                job.unreadable(
                    set,
                    Error::Unsupported(format!(
                        "{}: compressed ZIP archives cannot be streamed; \
                         only stored (uncompressed) archive contents are supported \
                         (archives.stream_compressed is off).",
                        e.name
                    )),
                    &e.name,
                    Some(e.size),
                )?;
                continue;
            }
            zip::Method::Other(method) => {
                job.unreadable(
                    set,
                    Error::Unsupported(format!(
                        "{}: ZIP compression method {method} cannot be streamed.",
                        e.name
                    )),
                    &e.name,
                    Some(e.size),
                )?;
                continue;
            }
        };
        out.push(Output {
            path,
            meta,
            origin: Origin {
                source: NameSource::ArchiveHeader,
                set,
            },
        });
    }
    job.note_set(set, ArchiveSet::checked);
    Ok(out)
}

fn split_set(vols: Vec<Volume>, origin: Origin) -> Vec<Output> {
    let Some(first) = vols.first() else {
        return Vec::new();
    };
    let name = first.name.clone();
    let Some((stem, _)) = name.rsplit_once('.') else {
        return Vec::new();
    };
    let path = path_of(stem);
    if path.is_empty() {
        return Vec::new();
    }
    // Volumes of one split file inside an encrypted member can share one CBC chain, which
    // then merges into the split file; separate chains cannot, so they stay files.
    let crypts: Vec<Option<Crypt>> = vols.iter().map(|v| v.crypt.clone()).collect();
    if crypts.iter().any(Option::is_some) && !crypts.iter().all(|c| *c == crypts[0]) {
        return vols
            .into_iter()
            .map(|v| {
                let crypt = v.crypt.clone();
                Output {
                    path: path_of(&v.name),
                    meta: FileMeta::Multipart(MultipartFile {
                        unverified: None,
                        parts: v.part(0..v.size(), false).unwrap_or_default(),
                        crypt,
                    }),
                    origin,
                }
            })
            .collect();
    }
    let count = vols.len();
    let mut parts = Vec::with_capacity(count);
    for (i, v) in vols.iter().enumerate() {
        // Whole volumes always lie inside their own segments.
        parts.extend(v.part(0..v.size(), i + 1 < count).unwrap_or_default());
    }
    let crypt = crypts[0].clone().map(|c| Crypt {
        size: vols.iter().map(Volume::plain_size).sum(),
        ..c
    });
    vec![Output {
        path,
        meta: FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts,
            crypt,
        }),
        origin,
    }]
}

type Outputs<'a> = Pin<Box<dyn Future<Output = Result<Vec<Output>, Error>> + Send + 'a>>;

/// Archive sets keyed by kind, directory and set name, with numbered volumes and the
/// format `detect` found in each RAR volume's first bytes.
type Sets = BTreeMap<(u8, Vec<String>, String), Vec<(u32, Volume, Option<Format>)>>;

/// The chain entry of the archive set `name` in `dir`, of kind `kind`.
fn set_path(kind: u8, dir: &[String], name: &str) -> String {
    format!("{kind}:{}/{name}", dir.join("/"))
}

/// Replaces stored RAR and 7z archives among `outputs`, found at nesting `level` below
/// the sets in `chain`, with their members, down to [`nesting::MAX_DEPTH`]. A set whose
/// path is open in `chain` already is a cycle and fails the import.
fn expand<'a>(
    job: &'a Arc<Job>,
    outputs: Vec<Output>,
    level: usize,
    chain: &'a nesting::Chain,
) -> Outputs<'a> {
    Box::pin(async move {
        if chain.depth() >= nesting::MAX_DEPTH {
            job.opaque(&outputs);
            return Ok(outputs);
        }
        let mut sets = Sets::new();
        let mut out = Vec::new();
        for o in outputs {
            let Some((leaf, dir)) = o.path.split_last() else {
                continue;
            };
            // A file joined from several separately encrypted pieces has no single chain
            // to read an archive's headers through, so one stays a file.
            if matches!(&o.meta, FileMeta::Sliced(_)) {
                job.opaque(std::slice::from_ref(&o));
                out.push(o);
                continue;
            }
            let key = match names::classify(leaf) {
                Kind::Rar { set, volume } => Some((0, set, volume)),
                Kind::SevenZip { set, volume } => Some((1, set, volume)),
                _ => None,
            };
            let volume = Volume::of(o.path.join("/"), &o.meta);
            // A RAR volume must carry the signature; 7z continuation volumes have none.
            // The format `detect` finds here is carried with the set, so one that fails
            // before its signature is read still reports Rar4 when the volumes are RAR4.
            let (key, format) = match key {
                Some((0, set, n)) => {
                    let head = volume.read(job, 0, 8).await?;
                    let format = infinidysk_archive::detect(&head);
                    (
                        matches!(format, Some(Format::Rar4 | Format::Rar5)).then_some((0, set, n)),
                        format,
                    )
                }
                key => (key, None),
            };
            match key {
                Some((kind, set, n)) => sets
                    .entry((kind, dir.to_vec(), set))
                    .or_default()
                    .push((n, volume, format)),
                None => out.push(o),
            }
        }
        for ((kind, dir, name), mut members) in sets {
            members.sort_unstable_by_key(|(n, _, _)| *n);
            let numbers: Vec<u32> = members.iter().map(|(n, _, _)| *n).collect();
            let format = members.iter().find_map(|(_, _, f)| *f);
            let vols = members.into_iter().map(|(_, v, _)| v).collect();
            let archive = match (kind, format) {
                (0, Some(Format::Rar4)) => ArchiveType::Rar4,
                (0, _) => ArchiveType::Rar5,
                _ => ArchiveType::SevenZip,
            };
            let inner = chain
                .enter(&set_path(kind, &dir, &name))
                .map_err(|e| failed(e.to_string()))?;
            let set = job.open_set(archive, level, &dir)?;
            let mut found = match kind {
                0 => rar_set(job, vols, set, !name.is_empty()).await?,
                _ => sevenzip_set(job, vols, &numbers, set).await?,
            };
            for o in &mut found {
                o.path.splice(0..0, dir.iter().cloned());
            }
            out.extend(expand(job, found, level + 1, &inner).await?);
        }
        Ok(out)
    })
}

/// Checks the outputs against failed layout reads and a STAT sample. A media miss
/// fails the import immediately. A sidecar miss drops the file and triggers follow-up
/// probes of the remaining outputs within the shared `import_sample_cap` below 100 %.
async fn check_articles(
    job: &Arc<Job>,
    outputs: Vec<Output>,
    percent: u8,
) -> Result<Vec<Output>, Error> {
    // Each distinct segment once; archive members can share a volume's segments.
    let keys = outputs
        .iter()
        .map(|o| segment_keys(&o.meta, job.source))
        .collect::<Result<Vec<_>, _>>()?;
    // No capacity reservation: outputs can share a volume's segments, so the sum of
    // lengths overcounts the distinct keys the containers actually hold.
    let mut ids = Vec::new();
    let mut index = HashMap::new();
    let uses: Vec<Vec<usize>> = keys
        .into_iter()
        .map(|keys| {
            let mut used: Vec<usize> = keys
                .into_iter()
                .map(|id| {
                    *index.entry(id.clone()).or_insert_with(|| {
                        ids.push(id);
                        ids.len() - 1
                    })
                })
                .collect();
            used.dedup();
            used
        })
        .collect();
    // A volume tail can fall outside the sample, and STAT can find a corrupt
    // article. Count failed layout reads only where an output uses the article.
    let mut missed: HashSet<usize> = job
        .unavailable_tails()
        .iter()
        .filter_map(|id| index.get(&Checked::Named(id.as_str())).copied())
        .collect();
    drop(index);
    // Indexed by key: a set of every media segment cost more than the STATs.
    let mut fatal = vec![false; ids.len()];
    for (output, used) in outputs.iter().zip(&uses).filter(|(o, _)| is_media(o)) {
        if !missed.is_empty() && used.iter().any(|k| missed.contains(k)) {
            job.progress.plan(Step::Checking, 0);
            return Err(missing(&output.path.join("/")));
        }
        for &k in used {
            fatal[k] = true;
        }
    }
    // Below 100 %, both passes share one cap (`import_sample_cap`); when non-media
    // outputs exist, reserve a quarter of that cap so a sidecar miss still has room for
    // follow-up probes across the remaining outputs.
    let cap = media::import_sample_cap(percent);
    let has_sidecar = fatal.iter().any(|&f| !f);
    let mut first = if percent >= 100 {
        media::import_sample(ids.len(), percent)
    } else if has_sidecar {
        let first_cap = cap - cap / 4;
        let want = media::import_sample_len(ids.len(), percent).min(first_cap);
        media::spread(ids.len(), 3, 2, want)
    } else {
        media::import_sample(ids.len(), percent)
    };
    if !missed.is_empty() {
        first.retain(|k| !missed.contains(k));
    }
    let first_sampled = first.len();
    first.extend(ids.iter().enumerate().filter_map(|(i, key)| {
        (match key {
            Checked::Omitted(_) => true,
            Checked::Named(id) => id.is_empty(),
        })
        .then_some(i)
    }));
    first.sort_unstable();
    first.dedup();
    job.progress
        .plan(Step::Checking, first.len() + 2 * media_outputs(&outputs));
    missed.extend(stat_all(job, &ids, &first, &fatal).await?);
    if !missed.is_empty() && !missed.iter().any(|&k| fatal[k]) {
        let probed: HashSet<usize> = first.into_iter().collect();
        let budget = if percent >= 100 {
            usize::MAX
        } else {
            cap.saturating_sub(first_sampled)
        };
        let more = followup_probes(&outputs, &uses, &missed, &probed, budget);
        if !more.is_empty() {
            missed.extend(stat_all(job, &ids, &more, &fatal).await?);
        }
    }
    let mut kept = Vec::with_capacity(outputs.len());
    let mut dropped = None;
    for (output, used) in outputs.into_iter().zip(&uses) {
        if !used.iter().any(|k| missed.contains(k)) {
            kept.push(output);
            continue;
        }
        let name = output.path.join("/");
        if output.path.last().and_then(|n| media::kind(n)).is_some() {
            return Err(missing(&name));
        }
        tracing::warn!(file = %name, reason = "articles missing on every provider", "dropping file");
        dropped.get_or_insert_with(|| missing(&name));
    }
    match dropped {
        Some(error) if kept.is_empty() => Err(error),
        _ => Ok(kept),
    }
}

/// Picks up to `budget` unprobed segment indices across outputs that have not yet missed,
/// prioritizing media outputs and interleaving round-robin so every output's edges are
/// checked before any single output exhausts the budget.
fn followup_probes(
    outputs: &[Output],
    uses: &[Vec<usize>],
    missed: &HashSet<usize>,
    probed: &HashSet<usize>,
    budget: usize,
) -> Vec<usize> {
    if budget == 0 {
        return Vec::new();
    }
    let mut lists: Vec<(bool, Vec<usize>)> = outputs
        .iter()
        .zip(uses)
        .filter(|(_, u)| !u.iter().any(|k| missed.contains(k)))
        .map(|(o, u)| {
            let n = u.len();
            // Allow +2 for head/tail that pass 1 may already have probed; the outer loop
            // still caps total probes across all outputs at `budget`.
            let count = (2 + n / 100).min(budget.saturating_add(2));
            // Put both edge indices first before filtering already-probed segments, so an
            // unchecked tail edge stays ahead of interior segments even when the head was
            // already probed in pass 1.
            let mut spread = media::spread(n, 1, 1, count);
            if spread.len() > 2 {
                let last = spread.pop().expect("spread has at least 3 elements");
                spread.insert(1, last);
            }
            let picks: Vec<usize> = spread
                .into_iter()
                .map(|s| u[s])
                .filter(|k| !probed.contains(k))
                .collect();
            (is_media(o), picks)
        })
        .filter(|(_, picks)| !picks.is_empty())
        .collect();
    lists.sort_by_key(|(media, _)| !*media);
    let mut seen = HashSet::new();
    let mut more = Vec::new();
    let max_len = lists.iter().map(|(_, p)| p.len()).max().unwrap_or(0);
    'outer: for step in 0..max_len {
        for (_, picks) in &lists {
            if let Some(&k) = picks.get(step)
                && seen.insert(k)
            {
                more.push(k);
                if more.len() == budget {
                    break 'outer;
                }
            }
        }
    }
    more.sort_unstable();
    more
}

/// A segment as the check names it, borrowed from the outputs: a release can list tens of
/// thousands of segments, and owning each id cost more than the few STATs it samples.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Checked<'a> {
    Named(&'a str),
    /// Boxed: omitted articles are rare, and a small key keeps the index small.
    Omitted(Box<Omitted>),
}

fn segment_keys(meta: &FileMeta, source: Option<(BlobId, i64)>) -> Result<Vec<Checked<'_>>, Error> {
    let spans: Vec<_> = meta
        .runs()
        .into_iter()
        .map(|r| (r.segments, r.offset, r.proof))
        .collect();
    let mut keys = Vec::with_capacity(spans.iter().map(|(s, _, _)| s.items.len()).sum());
    for (segments, mut at, proof) in spans {
        for segment in &segments.items {
            let key =
                Omitted::for_segment(source, segment, segments.sizes_trusted.then_some(at), proof)
                    .map_err(|_| {
                        Error::Retry(infinidysk_nntp::Error::Repair(
                            "invalid omitted article layout",
                        ))
                    })?;
            keys.push(key.map_or_else(
                || Checked::Named(&segment.id),
                |key| Checked::Omitted(Box::new(key)),
            ));
            at = at
                .checked_add(u64::from(segment.size))
                .ok_or_else(|| failed("segment range overflow"))?;
        }
    }
    Ok(keys)
}

/// Which of `probes`, indices into `ids`, are missing on every provider. Returns at the
/// first miss in `fatal`, which fails the import whatever the other probes find.
async fn stat_all(
    job: &Arc<Job>,
    ids: &[Checked<'_>],
    probes: &[usize],
    fatal: &[bool],
) -> Result<HashSet<usize>, Error> {
    // The window, not this import, bounds the `STAT`s; the bodies an omitted key reads
    // keep the job limit.
    let checks = job.client.begin_import_checks();
    let reads = tokio::sync::Semaphore::new(CONCURRENCY);
    let (checks, reads) = (&checks, &reads);
    // Owned indices: a closure over `&usize` makes the spawned import future fail `Send`.
    let mut pending = stream::iter(probes.iter().copied().enumerate().map(
        |(position, index)| async move {
            let found = match &ids[index] {
                Checked::Named(id) => stat(job, checks, id).await,
                Checked::Omitted(key) => {
                    let _read = reads.acquire().await;
                    match job.omitted(key).await {
                        Ok(_) => Ok(true),
                        Err(infinidysk_nntp::Error::NotFound) => Ok(false),
                        Err(error) => Err(Error::Retry(error)),
                    }
                }
            };
            (position, index, found)
        },
    ))
    .buffer_unordered(ImportChecks::MAX);
    let mut missed = HashSet::new();
    let mut inconclusive: Option<(usize, Error)> = None;
    while let Some((position, index, found)) = pending.next().await {
        match found {
            Ok(true) => {}
            Ok(false) => {
                missed.insert(index);
                if fatal[index] {
                    return Ok(missed);
                }
            }
            Err(error) => {
                if inconclusive
                    .as_ref()
                    .is_none_or(|(first, _)| position < *first)
                {
                    inconclusive = Some((position, error));
                }
            }
        }
    }
    if let Some((_, error)) = inconclusive {
        return Err(error);
    }
    Ok(missed)
}

fn media_outputs(outputs: &[Output]) -> usize {
    outputs.iter().filter(|o| is_media(o)).count()
}

fn is_media(output: &Output) -> bool {
    output.path.last().and_then(|n| media::kind(n)).is_some()
}

/// Each output's first health check, by output index. Damage fails the import only for
/// media; another damaged file just gets no check.
async fn verify(
    job: &Job,
    outputs: &[Output],
    verifier: &dyn Verifier,
    posted: Option<i64>,
) -> Result<Vec<Option<FirstCheck>>, Error> {
    futures_util::future::try_join_all(outputs.iter().map(|output| async move {
        match verifier.verify(job, output, posted).await {
            Err(Error::Missing(_) | Error::Failed(_)) if !is_media(output) => Ok(None),
            result => result,
        }
    }))
    .await
}

/// Checks each media file's last segment and the container signature at its start.
async fn ready(job: &Arc<Job>, outputs: &[Output]) -> Result<(), Error> {
    let checks = join_all(
        outputs
            .iter()
            .filter(|o| o.path.last().and_then(|n| media::kind(n)).is_some())
            .map(|o| {
                let job = Arc::clone(job);
                let file = Volume::of(o.path.join("/"), &o.meta);
                let meta = o.meta.clone();
                async move { check_ready(&job, &file, &meta).await }
            }),
    )
    .await;
    checks.into_iter().collect()
}

/// Runs `compressed` through an LZMA decoder into `out` until `out` is full, the stream ends
/// or the decoder can do no more (a truncated tail, or an error: the head is only a
/// signature check, so what was decoded is all that counts). Returns the bytes decoded.
fn lzma_head(
    compressed: &[u8],
    out: &mut [u8],
    mut process: impl FnMut(
        &[u8],
        &mut [u8],
        lzma_rust2::Action,
    ) -> lzma_rust2::Result<lzma_rust2::StreamResult>,
) -> usize {
    let (mut read, mut written) = (0, 0);
    while written < out.len() {
        let Ok(step) = process(
            &compressed[read..],
            &mut out[written..],
            lzma_rust2::Action::Run,
        ) else {
            break;
        };
        read += step.bytes_consumed;
        written += step.bytes_produced;
        if (step.bytes_consumed == 0 && step.bytes_produced == 0)
            || step.status == lzma_rust2::Status::StreamEnd
        {
            break;
        }
    }
    written
}

/// The first `need` plaintext bytes of a compressed member, for the signature check.
fn decode_head(codec: &Codec, compressed: &[u8], need: usize) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; need];
    match codec {
        Codec::Deflate => {
            let mut decomp = flate2::Decompress::new(false);
            decomp
                .decompress(compressed, &mut out, flate2::FlushDecompress::None)
                .map_err(|e| e.to_string())?;
        }
        Codec::Lzma2 | Codec::Lzma2Dict(_) => {
            // A window of the head's own size is enough: nothing in the first `need` bytes
            // reaches back further. A truncated tail just ends the head early.
            let dictionary = match codec {
                Codec::Lzma2Dict(prop) => infinidysk_core::lzma2_dictionary(*prop),
                _ => u64::MAX,
            };
            let window = u32::try_from(dictionary.min(need as u64)).unwrap_or(u32::MAX);
            let mut stream = lzma_rust2::Lzma2Stream::new(window);
            lzma_head(compressed, &mut out, |input, buf, action| {
                stream.process(input, buf, action)
            });
        }
        Codec::Lzma(props) => {
            let Some((&lclppb, rest)) = props.split_first() else {
                return Err("LZMA properties are not 5 bytes".to_owned());
            };
            let dict = <[u8; 4]>::try_from(rest)
                .map(u32::from_le_bytes)
                .map_err(|_| "LZMA properties are not 5 bytes".to_owned())?;
            let window = u32::try_from(u64::from(dict).min(need as u64)).unwrap_or(u32::MAX);
            let mut stream = lzma_rust2::LzmaStream::new_with_props(
                u64::try_from(need).unwrap_or(u64::MAX),
                lclppb,
                window,
                None,
            )
            .map_err(|e| e.to_string())?;
            lzma_head(compressed, &mut out, |input, buf, action| {
                stream.process(input, buf, action)
            });
        }
        // RAR members are checked through the volume reader in `check_ready`.
        Codec::Rar { .. } => return Err("RAR members decode over the whole volume set".to_owned()),
    }
    Ok(out)
}

async fn check_ready(job: &Job, file: &Volume, meta: &FileMeta) -> Result<(), Error> {
    let name = &file.name;
    if let Some((need, valid)) = signature(name) {
        // A compressed member's signature sits in its decoded plaintext, not in the
        // compressed bytes the volume holds.
        let head = match meta {
            FileMeta::Archive(a) => {
                if matches!(a.codec, Codec::Rar { .. }) {
                    // A RAR member decodes from the whole volume set; read its head
                    // through the same reader the player uses.
                    let mut reader = infinidysk_vfs::open_with_client(meta, &job.client)
                        .map_err(|e| failed(format!("{name}: RAR member does not open: {e}")))?;
                    let mut head = vec![0u8; usize::try_from(need).unwrap_or(usize::MAX)];
                    reader
                        .read_exact(&mut head)
                        .await
                        .map_err(|e| failed(format!("{name}: RAR member does not decode: {e}")))?;
                    head
                } else {
                    let compressed = file
                        .read(
                            job,
                            0,
                            a.parts
                                .iter()
                                .map(|p| p.data.len())
                                .sum::<u64>()
                                .min(1 << 20),
                        )
                        .await?;
                    decode_head(
                        &a.codec,
                        &compressed,
                        usize::try_from(need).unwrap_or(usize::MAX),
                    )
                    .map_err(|e| failed(format!("{name}: member does not decompress: {e}")))?
                }
            }
            _ => file.read(job, 0, need).await?,
        };
        if !valid(&head) {
            let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
            if file.crypt.is_some() {
                return Err(failed(format!(
                    "Not a valid {ext} file after decryption; the archive password is likely \
                     wrong: {name}"
                )));
            }
            return Err(failed(format!("Not a valid {ext} file: {name}")));
        }
    }
    let size = file.plain_size();
    if size > 0 {
        file.read(job, size - 1, 1).await?;
    }
    Ok(())
}

/// How many leading bytes show a container's signature, and the check on them.
fn signature(name: &str) -> Option<(u64, Signature)> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mkv" | "mk3d" | "mka" | "webm" => (4, |b| b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])),
        "mp4" | "m4v" | "mov" | "m4a" | "m4b" => (8, |b| {
            b.len() == 8 && {
                let size = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                (size >= 8 || size <= 1) && b[4..].iter().all(|c| (0x20..=0x7E).contains(c))
            }
        }),
        "ts" => (189, |b| b.len() == 189 && b[0] == 0x47 && b[188] == 0x47),
        "m2ts" | "mts" => (197, |b| b.len() == 197 && b[4] == 0x47 && b[196] == 0x47),
        _ => return None,
    })
}

type Signature = fn(&[u8]) -> bool;

/// Drops blocked files and video samples.
fn filter(outputs: Vec<Output>, job: &Job) -> Vec<Output> {
    let video_size = |o: &Output| {
        o.path
            .last()
            .filter(|n| names::is_video(n))
            .map(|_| o.meta.size())
    };
    let largest = outputs.iter().filter_map(video_size).max().unwrap_or(0);
    outputs
        .into_iter()
        .filter(|output| {
            let (file, dirs) = output.path.split_last().expect("paths are never empty");
            if job.blocks(file) {
                return false;
            }
            let Some(size) = video_size(output) else {
                return true;
            };
            let in_sample_dir = dirs
                .iter()
                .any(|d| d.eq_ignore_ascii_case("sample") || d.eq_ignore_ascii_case("samples"));
            let stem = file.rsplit_once('.').map_or(file.as_str(), |(s, _)| s);
            let small = size.saturating_mul(SAMPLE_FRACTION) < largest;
            !(in_sample_dir || (names::is_sample(stem) && small))
        })
        .collect()
}

/// Fails unless some file is of a kind the category's Arr imports; no kinds means any.
/// Video Arrs cannot import full Blu-ray or DVD discs: they pick a stream, often an extra.
/// Otherwise a `dropped` missing file stands in for the failure: it may have been the
/// wanted media under an obfuscated name.
fn require(outputs: &[Output], kinds: &[media::Kind], dropped: Option<Error>) -> Result<(), Error> {
    let disc = |o: &Output| {
        o.path.split_last().is_some_and(|(_, dirs)| {
            dirs.iter()
                .any(|d| d.eq_ignore_ascii_case("BDMV") || d.eq_ignore_ascii_case("VIDEO_TS"))
        })
    };
    if kinds.contains(&media::Kind::Video) && outputs.iter().any(disc) {
        return Err(Error::Unsupported(
            "Full disc releases are not supported.".to_owned(),
        ));
    }
    if outputs.is_empty() {
        return Err(
            dropped.unwrap_or_else(|| Error::Unsupported("No importable files found.".to_owned()))
        );
    }
    if kinds.is_empty()
        || outputs
            .iter()
            .filter_map(|o| o.path.last())
            .any(|n| kinds.iter().any(|&k| media::fits(n, k)))
    {
        return Ok(());
    }
    if let Some(error) = dropped {
        return Err(error);
    }
    let wanted: Vec<&str> = [
        (media::Kind::Video, "video"),
        (media::Kind::Audio, "audio"),
        (media::Kind::Book, "book"),
    ]
    .into_iter()
    .filter(|(k, _)| kinds.contains(k))
    .map(|(_, word)| word)
    .collect();
    let message = format!("No {} files found.", wanted.join(" or "));
    // A name PAR2 could not resolve may hide the wanted media; damage that kept PAR2 from
    // naming it stays eligible for repair.
    let unresolved = outputs
        .iter()
        .filter_map(|o| o.path.last())
        .any(|n| names::is_obfuscated(n.rsplit_once('.').map_or(n.as_str(), |(stem, _)| stem)));
    Err(if unresolved {
        Error::Failed(message)
    } else {
        Error::Unrepairable(message)
    })
}

/// Renames obfuscated videos and gives duplicate paths a ` (n)` suffix. Deobfuscates the
/// whole list before limiting the output, yielding so inspections can time out.
async fn name(outputs: Vec<Output>, release: &str, limit: usize) -> Vec<Output> {
    let mut kept = outputs;
    deobfuscate(&mut kept, release).await;
    let mut taken = HashSet::new();
    let mut out = Vec::new();
    for mut output in kept.into_iter().take(limit) {
        tokio::task::consume_budget().await;
        let base = output.path.last().cloned().unwrap_or_default();
        let mut n = 1;
        // Case-insensitive, as Windows clients see the tree.
        while !taken.insert(fold(&output.path.join("/"))) {
            tokio::task::consume_budget().await;
            n += 1;
            let renamed = match base.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
                _ => format!("{base} ({n})"),
            };
            if let Some(file) = output.path.last_mut() {
                *file = renamed;
            }
        }
        out.push(output);
    }
    out
}

/// Names obfuscated videos, and files sharing their stem such as subtitles, after the
/// nearest folder with a readable name, or the release.
async fn deobfuscate(outputs: &mut [Output], release: &str) {
    // A pack's episode tags are all that tells its videos apart, so a folder that holds
    // more than one episode keeps them, however short the names are.
    let mut first_tags: HashMap<&[String], EpisodeTag> = HashMap::new();
    let mut packs: HashSet<&[String]> = HashSet::new();
    for output in outputs.iter() {
        tokio::task::consume_budget().await;
        let (file, dirs) = output.path.split_last().expect("paths are never empty");
        if names::is_video(file)
            && let Some(tag) = file
                .rsplit_once('.')
                .and_then(|(stem, _)| names::pack_episode(stem))
            && *first_tags.entry(dirs).or_insert(tag) != tag
        {
            packs.insert(dirs);
        }
    }
    let mut renames: Vec<(Vec<String>, String, String)> = Vec::new();
    for output in outputs.iter() {
        tokio::task::consume_budget().await;
        let (file, dirs) = output.path.split_last().expect("paths are never empty");
        let Some((stem, _)) = file.rsplit_once('.') else {
            continue;
        };
        if names::is_video(file)
            && names::is_obfuscated(stem)
            && !(packs.contains(dirs) && names::pack_episode(stem).is_some())
        {
            let name = dirs
                .iter()
                .rev()
                .find(|d| !names::is_obfuscated(d))
                .map_or(release, String::as_str);
            renames.push((dirs.to_vec(), format!("{stem}."), name.to_owned()));
        }
    }
    for output in outputs {
        tokio::task::consume_budget().await;
        let (file, dirs) = output.path.split_last_mut().expect("paths are never empty");
        for (dir, prefix, name) in &renames {
            tokio::task::consume_budget().await;
            if dir == dirs && file.starts_with(prefix.as_str()) {
                *file = format!("{name}.{}", &file[prefix.len()..]);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POSTED: Origin = Origin {
        source: NameSource::Subject,
        set: None,
    };

    fn output(name: &str) -> Output {
        Output {
            path: vec![name.to_owned()],
            meta: FileMeta::Nzb(NzbFile {
                segments: Segments::default(),
                proof: None,
            }),
            origin: POSTED,
        }
    }

    #[tokio::test]
    async fn keeps_the_names_that_tell_the_episodes_of_a_pack_apart() {
        let mut pack = [output("S01E01.mkv"), output("S01E02.mkv")];
        deobfuscate(&mut pack, "generic.series.S01").await;
        let names: Vec<&str> = pack.iter().map(|o| o.path[0].as_str()).collect();
        assert_eq!(names, ["S01E01.mkv", "S01E02.mkv"]);

        for pack in [
            ["1x01.mkv", "1x02.mkv", "1x02.en.srt"],
            ["S01 - E01.mkv", "S01 - E02.mkv", "S01 - E02.en.srt"],
            ["S01E01.mkv", "S01E01-E02.mkv", "S01E01-E02.en.srt"],
        ] {
            let mut outputs = pack.map(output);
            deobfuscate(&mut outputs, "generic.series.S01").await;
            let names = outputs.map(|o| o.path[0].clone());
            assert_eq!(names, pack);
        }

        // Two spellings of one episode are no pack, and a random name beside one is still replaced.
        let mut spellings = [output("S01E01.mkv"), output("1x01.mkv")];
        deobfuscate(&mut spellings, "generic.series").await;
        assert!(spellings.iter().all(|o| o.path[0] == "generic.series.mkv"));
        let mut mixed = [
            output("1x01.mkv"),
            output("1x02.mkv"),
            output("a1b2c3d4e5f6.mkv"),
        ];
        deobfuscate(&mut mixed, "generic.series.S01").await;
        assert_eq!(mixed[2].path[0], "generic.series.S01.mkv");

        // One video alone takes the release's name, which says more than its tag.
        let mut single = [output("S01E05.mkv")];
        deobfuscate(&mut single, "generic.series.S01E05").await;
        assert_eq!(single[0].path[0], "generic.series.S01E05.mkv");
    }

    #[test]
    fn followup_probes_prioritize_media_and_unchecked_edges_within_budget() {
        let outputs = [output("Keep.srt"), output("Drop.srt"), output("Clip.mkv")];
        let uses = vec![
            (0..100).collect(),
            (100..104).collect(),
            (104..204).collect(),
        ];
        // `Drop.srt` already missed (`102`); `Clip.mkv`'s head (`104`) was probed in pass 1.
        let missed = HashSet::from([102]);
        let probed = HashSet::from([102, 104]);

        // Budget 1: media's unchecked tail edge (`203`) beats both media's interior (`154`)
        // and non-media's head (`0`).
        assert_eq!(followup_probes(&outputs, &uses, &missed, &probed, 1), [203]);
        // Budget 2: round-robin reaches `Keep.srt`'s head edge (`0`) before `Clip.mkv`'s
        // interior (`154`).
        assert_eq!(
            followup_probes(&outputs, &uses, &missed, &probed, 2),
            [0, 203]
        );
        // Budget 3: next round visits media (`154`) ahead of `Keep.srt`'s tail (`99`).
        assert_eq!(
            followup_probes(&outputs, &uses, &missed, &probed, 3),
            [0, 154, 203]
        );
        // Budget 4: includes `Keep.srt`'s tail (`99`) and skips already-missed `Drop.srt`.
        assert_eq!(
            followup_probes(&outputs, &uses, &missed, &probed, 4),
            [0, 99, 154, 203]
        );
        // When both media edges (`104`, `203`) were already probed, a tight budget of 1
        // still reaches media's interior (`154`) instead of starving on edge-only spread.
        let both_edges = HashSet::from([102, 104, 203]);
        assert_eq!(
            followup_probes(&outputs, &uses, &missed, &both_edges, 1),
            [154]
        );
        assert_eq!(
            followup_probes(&outputs, &uses, &missed, &probed, 0),
            Vec::<usize>::new()
        );
    }

    #[tokio::test]
    async fn omitted_import_checks_and_member_reads_keep_distinct_posted_identities() {
        use infinidysk_nntp::RepairKey;
        let nzb = BlobId::new();
        let corrupt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fault = Arc::clone(&corrupt);
        let client = Arc::new(Client::new([]));
        client.set_repairs(Box::new(move |key| {
            let (data, offset, file_size) = match key {
                RepairKey::Omitted(key)
                    if key.nzb == nzb
                        && key.generation == 0
                        && key.set == [7; 16]
                        && key.range
                            == (ByteRange {
                                start: 128,
                                end: 131,
                            }) =>
                {
                    let data = if key.file == [1; 16] {
                        b"abc"
                    } else if key.file == [2; 16] {
                        b"xyz"
                    } else {
                        return None;
                    };
                    (data.as_slice(), 128, 200)
                }
                RepairKey::Article("named@loopback") => (&b"new"[..], 0, 3),
                _ => return None,
            };
            let corrupt = fault.load(Ordering::Relaxed);
            Some(Box::pin(async move {
                if corrupt {
                    return Err(infinidysk_nntp::Error::Repair("stored article is corrupt"));
                }
                Ok(Some(Body {
                    announced: data.len() as u64,
                    data: Bytes::from_static(data),
                    offset,
                    file_size,
                    part: None,
                    total: None,
                }))
            }))
        }));
        let mut job = Arc::new(Job {
            rebuilt: Patched::new(),
            client,
            source: Some((nzb, 0)),
            repair: true,
            verify_article_offsets: false,
            inspection: None,
            progress: Arc::new(Progress::default()),
            blocklist: vec![],
            stream_compressed: true,
            workload: Workload::Queue,
            bodies: Mutex::default(),
            unavailable_tails: Mutex::default(),
            conflicts: Mutex::default(),
            password: None,
            keys: Mutex::default(),
            waits: Mutex::default(),
        });
        job.bodies().insert(
            String::new(),
            Held {
                offset: 0,
                data: Bytes::from_static(b"bad"),
            },
        );
        job.bodies().insert(
            "named@loopback".into(),
            Held {
                offset: 0,
                data: Bytes::from_static(b"old"),
            },
        );
        let output = |file: u8| Output {
            path: vec![format!("source-{file}.bin")],
            origin: POSTED,
            meta: FileMeta::Multipart(MultipartFile {
                unverified: None,
                parts: vec![FilePart {
                    segments: Segments {
                        items: vec![Segment {
                            id: String::new(),
                            size: 3,
                            fallbacks: vec![],
                        }],
                        sizes_trusted: true,
                        ..Segments::default()
                    },
                    offset: 128,
                    data: ByteRange {
                        start: 128,
                        end: 131,
                    },
                    split_after: false,
                    proof: Some(Par2Proof {
                        set_id: Some([7; 16]),
                        file_id: [file; 16],
                        file_length: 200,
                        slice_size: 4,
                        slice_md5: vec![],
                        slice_crc32: vec![],
                        file_md5: [3; 16],
                        md5_16k: [4; 16],
                    }),
                }],
                crypt: None,
            }),
        };
        let outputs = check_articles(&job, vec![output(1), output(2)], 1)
            .await
            .unwrap();
        assert_eq!(outputs.len(), 2);
        for (output, expected) in outputs.iter().zip([b"abc", b"xyz"]) {
            assert_eq!(
                Volume::of(output.path.join("/"), &output.meta)
                    .read(&job, 0, 3)
                    .await
                    .unwrap(),
                expected
            );
        }
        assert_eq!(
            job.body("named@loopback", Some(Expect::at(0)))
                .await
                .unwrap()
                .as_ref(),
            b"new"
        );
        assert_eq!(job.bodies().get("").unwrap().data.as_ref(), b"bad");
        corrupt.store(true, Ordering::Relaxed);
        assert!(matches!(
            check_articles(&job, vec![output(1)], 100).await,
            Err(Error::Retry(_))
        ));
        corrupt.store(false, Ordering::Relaxed);
        let mut invalid = output(1);
        let FileMeta::Multipart(file) = &mut invalid.meta else {
            unreachable!()
        };
        file.parts[0].offset = u64::MAX - 1;
        file.parts[0].data = ByteRange {
            start: u64::MAX - 1,
            end: u64::MAX,
        };
        assert!(matches!(
            check_articles(&job, vec![invalid.clone()], 100).await,
            Err(Error::Retry(_))
        ));
        assert!(
            Volume::of("source.bin".into(), &invalid.meta)
                .read(&job, 0, 3)
                .await
                .is_err()
        );
        Arc::get_mut(&mut job).unwrap().source = None;
        assert!(matches!(
            check_articles(&job, vec![output(1)], 100).await,
            Err(Error::Missing(_))
        ));
        assert!(matches!(
            Volume::of("source.bin".into(), &output(1).meta)
                .read(&job, 0, 3)
                .await,
            Err(Error::Missing(_))
        ));
    }

    #[tokio::test]
    async fn a_full_check_fails_at_the_first_missing_video_segment() {
        use infinidysk_nntp::{Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
        use infinidysk_testkit::LoopbackServer;

        let server = LoopbackServer::start(Vec::new()).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 4,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let client = Client::new([Provider {
            pool: Pool::new(endpoint, config, Downloads::new(32)).unwrap(),
            key: "test".to_owned(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]);
        let job = Arc::new(Job {
            rebuilt: Patched::new(),
            client: Arc::new(client),
            source: None,
            repair: false,
            verify_article_offsets: false,
            progress: Arc::new(Progress::default()),
            blocklist: Vec::new(),
            stream_compressed: true,
            workload: Workload::Queue,
            bodies: Mutex::default(),
            unavailable_tails: Mutex::default(),
            conflicts: Mutex::default(),
            password: None,
            keys: Mutex::default(),
            waits: Mutex::default(),
            inspection: None,
        });
        let output = Output {
            path: vec!["media.mkv".to_owned()],
            meta: FileMeta::Nzb(NzbFile {
                segments: Segments {
                    items: (0..200)
                        .map(|index| Segment {
                            id: format!("missing-{index}@loopback"),
                            size: 1000,
                            ..Segment::default()
                        })
                        .collect(),
                    sizes_trusted: true,
                    ..Segments::default()
                },
                proof: None,
            }),
            origin: POSTED,
        };

        let error = check_articles(&job, vec![output], 100).await.unwrap_err();
        assert!(matches!(&error, Error::Missing(_)), "{error}");
        assert_eq!(error.to_string(), missing("media.mkv").to_string());
        let issued = job.progress.issued.load(Ordering::Relaxed);
        // Bounded by the download permits the transport tickets carry, not a per-attempt slot.
        assert!(issued > 0 && issued <= 32, "{issued}");
    }

    #[tokio::test]
    async fn key_derivations_wait_for_a_free_slot() {
        let job = Arc::new(Job {
            rebuilt: Patched::new(),
            client: Arc::new(Client::new([])),
            source: None,
            repair: false,
            verify_article_offsets: false,
            progress: Arc::new(Progress::default()),
            blocklist: Vec::new(),
            stream_compressed: true,
            workload: Workload::Queue,
            bodies: Mutex::default(),
            unavailable_tails: Mutex::default(),
            conflicts: Mutex::default(),
            password: Some("secret".to_owned()),
            keys: Mutex::default(),
            waits: Mutex::default(),
            inspection: None,
        });
        let kdf = Kdf::SevenZip {
            salt: Vec::new(),
            cycles: 0,
        };
        // Other tests share the static semaphore, so wait for every slot, not just the free ones.
        let held = DERIVATIONS
            .acquire_many(u32::try_from(derivation_slots()).unwrap())
            .await
            .unwrap();

        let mut task = tokio::spawn({
            let job = Arc::clone(&job);
            async move { key(&job, "archive.7z", &kdf).await }
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut task)
                .await
                .is_err(),
            "derived while every slot was taken"
        );

        drop(held);
        let derived = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert!(derived.is_ok());
    }

    #[tokio::test]
    async fn a_dropped_key_derivation_frees_its_slot() {
        let job = Arc::new(Job {
            rebuilt: Patched::new(),
            client: Arc::new(Client::new([])),
            source: None,
            repair: false,
            verify_article_offsets: false,
            progress: Arc::new(Progress::default()),
            blocklist: Vec::new(),
            stream_compressed: true,
            workload: Workload::Queue,
            bodies: Mutex::default(),
            unavailable_tails: Mutex::default(),
            conflicts: Mutex::default(),
            password: Some("p".repeat(4096)),
            keys: Mutex::default(),
            waits: Mutex::default(),
            inspection: None,
        });
        // 2^24 rounds over a long password take minutes when nothing stops them.
        let kdf = Kdf::SevenZip {
            salt: Vec::new(),
            cycles: 24,
        };
        let task = tokio::spawn({
            let job = Arc::clone(&job);
            async move { key(&job, "archive.7z", &kdf).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        task.abort();

        let slots = u32::try_from(derivation_slots()).unwrap();
        let all = tokio::time::timeout(Duration::from_secs(10), DERIVATIONS.acquire_many(slots))
            .await
            .expect("the abandoned derivation kept its slot");
        drop(all);
    }

    #[test]
    fn an_import_queued_for_a_check_slot_with_nothing_out_is_only_waiting() {
        let progress = Progress::default();
        assert!(!progress.only_waiting_for_check());
        let queued = Queued::new(&progress.waiting);
        assert!(progress.only_waiting_for_check());
        // A request at a provider is due an answer, so the stall watch applies again.
        progress.request();
        assert!(!progress.only_waiting_for_check());
        progress.answer();
        assert!(progress.only_waiting_for_check());
        // A check that left the queue, granted or dropped, no longer counts.
        drop(queued);
        assert!(!progress.only_waiting_for_check());
    }

    #[test]
    fn progress_never_goes_back_and_stops_short_of_done() {
        let p = Progress::default();
        p.plan(Step::Headers, 10);
        for _ in 0..5 {
            p.request();
            p.answer();
        }
        assert_eq!(p.snapshot().percent, 50);
        assert_eq!(p.snapshot().eta, None, "too early to guess");
        p.plan(Step::Checking, 15);
        let later = p.snapshot();
        assert_eq!((later.percent, later.step), (50, Step::Checking));
        p.plan(Step::Saving, 0);
        assert_eq!(p.snapshot().percent, 99);
    }

    #[tokio::test]
    async fn names_obfuscated_videos_after_their_folder_or_release() {
        let out = |path: &str| Output {
            path: path.split('/').map(str::to_owned).collect(),
            meta: FileMeta::Multipart(MultipartFile {
                unverified: None,
                parts: Vec::new(),
                crypt: None,
            }),
            origin: POSTED,
        };
        let mut outputs = vec![
            out("a1b2c3d4e5f6.mkv"),
            out("a1b2c3d4e5f6.en.srt"),
            out("Episode Folder 01/x9y8z7w6.mkv"),
            out("Readable Name.mkv"),
        ];
        outputs.push(out("READABLE Name.mkv"));
        let outputs = name(outputs, "Release", usize::MAX).await;
        let paths: Vec<String> = outputs.iter().map(|o| o.path.join("/")).collect();
        assert_eq!(
            paths,
            [
                "Release.mkv",
                "Release.en.srt",
                "Episode Folder 01/Episode Folder 01.mkv",
                "Readable Name.mkv",
                "READABLE Name (2).mkv"
            ]
        );
        let capped = name(
            vec![out("a1b2c3d4e5f6.en.srt"), out("a1b2c3d4e5f6.mkv")],
            "Release",
            1,
        )
        .await;
        assert_eq!(capped.len(), 1);
        assert_eq!(capped[0].path, ["Release.en.srt"]);
    }

    #[test]
    fn fails_full_discs_only_for_video_arrs() {
        let disc = [Output {
            path: ["Release", "BDMV", "STREAM", "00086.m2ts"]
                .map(str::to_owned)
                .to_vec(),
            meta: FileMeta::Multipart(MultipartFile {
                unverified: None,
                parts: Vec::new(),
                crypt: None,
            }),
            origin: POSTED,
        }];
        assert!(require(&disc, &[media::Kind::Video], None).is_err());
        assert!(
            require(&disc, &[], None).is_ok(),
            "unowned categories keep it"
        );
        let audiobook = [Output {
            path: ["Release", "book.mp4"].map(str::to_owned).to_vec(),
            ..disc[0].clone()
        }];
        assert!(require(&audiobook, &[media::Kind::Audio], None).is_ok());
    }

    #[test]
    fn a_dropped_file_never_overrides_a_full_disc_rejection() {
        let dropped = || Some(Error::Missing("Release.nfo".to_owned()));
        let disc = [Output {
            path: ["Release", "BDMV", "STREAM", "00086.m2ts"]
                .map(str::to_owned)
                .to_vec(),
            meta: FileMeta::Multipart(MultipartFile {
                unverified: None,
                parts: Vec::new(),
                crypt: None,
            }),
            origin: POSTED,
        }];
        assert!(matches!(
            require(&disc, &[media::Kind::Video], dropped()),
            Err(Error::Unsupported(_))
        ));
        let sidecar = [Output {
            path: ["Release", "Release.srt"].map(str::to_owned).to_vec(),
            ..disc[0].clone()
        }];
        assert!(
            matches!(
                require(&sidecar, &[media::Kind::Video], dropped()),
                Err(Error::Missing(_))
            ),
            "the dropped file may be the obfuscated media"
        );
        assert!(matches!(
            require(&[], &[], dropped()),
            Err(Error::Missing(_))
        ));
        let obfuscated = [Output {
            path: ["Release", "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4"]
                .map(str::to_owned)
                .to_vec(),
            ..disc[0].clone()
        }];
        assert!(
            matches!(
                require(&obfuscated, &[media::Kind::Video], None),
                Err(Error::Failed(_))
            ),
            "an unresolved obfuscated name stays eligible for repair"
        );
        assert!(matches!(
            require(&sidecar, &[media::Kind::Video], None),
            Err(Error::Unrepairable(_))
        ));
    }

    #[tokio::test]
    async fn join_all_admits_a_bounded_window_and_keeps_order() {
        use std::sync::atomic::AtomicUsize;

        struct Drops(Arc<AtomicUsize>);
        impl Drop for Drops {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn gated(
            n: usize,
            started: &Arc<AtomicUsize>,
            dropped: &Arc<AtomicUsize>,
            gate: &Arc<Semaphore>,
        ) -> tokio::task::JoinHandle<Vec<usize>> {
            let futures: Vec<_> = (0..n)
                .map(|i| {
                    let (started, gate) = (Arc::clone(started), Arc::clone(gate));
                    let dropped = Arc::clone(dropped);
                    async move {
                        let _guard = Drops(dropped);
                        started.fetch_add(1, Ordering::SeqCst);
                        let _ = gate.acquire().await;
                        i
                    }
                })
                .collect();
            tokio::spawn(join_all(futures))
        }

        async fn until(what: impl Fn() -> bool) {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !what() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("condition reached in time");
        }

        let started = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let task = gated(1000, &started, &dropped, &gate);
        until(|| started.load(Ordering::SeqCst) >= WINDOW).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(started.load(Ordering::SeqCst), WINDOW);
        gate.close();
        assert_eq!(task.await.unwrap(), (0..1000).collect::<Vec<_>>());

        let started = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let task = gated(1000, &started, &dropped, &gate);
        until(|| started.load(Ordering::SeqCst) >= WINDOW).await;
        task.abort();
        until(|| dropped.load(Ordering::SeqCst) == started.load(Ordering::SeqCst)).await;
    }
    #[tokio::test]
    async fn an_encrypted_volumes_parts_cover_whole_cipher_blocks() {
        let job = Arc::new(Job {
            rebuilt: Patched::new(),
            client: Arc::new(Client::new([])),
            source: None,
            repair: false,
            verify_article_offsets: false,
            progress: Arc::new(Progress::default()),
            blocklist: Vec::new(),
            stream_compressed: true,
            workload: Workload::Queue,
            bodies: Mutex::default(),
            unavailable_tails: Mutex::default(),
            conflicts: Mutex::default(),
            password: None,
            keys: Mutex::default(),
            waits: Mutex::default(),
            inspection: None,
        });
        let part = FilePart {
            segments: Segments {
                items: vec![Segment {
                    id: "a@x".to_owned(),
                    size: 96,
                    fallbacks: Vec::new(),
                }],
                sizes_trusted: true,
                missing: Vec::new(),
                corrupt: Vec::new(),
            },
            offset: 0,
            data: ByteRange { start: 0, end: 96 },
            split_after: false,
            proof: None,
        };
        let mut vol = Volume::new("inner.rar".to_owned(), vec![part]);
        vol.crypt = Some(Crypt {
            key: infinidysk_core::crypt::Key::Aes256([7; 32]),
            iv: [9; BLOCK],
            size: 90,
        });
        // A plaintext range maps to the ciphertext blocks holding it: 10..50 lies in
        // blocks 0..4, so the part covers 0..64.
        let parts = vol.part(10..50, false).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!((parts[0].data.start, parts[0].data.end), (0, 64));
        assert_eq!(parts[0].segments.items[0].id, "a@x");
        // The chain's own IV opens its first block.
        assert_eq!(vol.chain_iv(&job, 0).await.unwrap(), [9; BLOCK]);
    }

    /// A job over a loopback server that posts `files` in parts of `article` bytes, and their NZB.
    async fn posted_job(
        files: &[(String, Vec<u8>)],
        article: usize,
    ) -> (infinidysk_testkit::LoopbackServer, Arc<Job>, Nzb) {
        let posted = files
            .iter()
            .enumerate()
            .map(|(i, (name, data))| {
                let articles = infinidysk_testkit::post(&format!("v{i}"), name, data, article);
                (name.clone(), articles)
            })
            .collect();
        articles_job(posted, article).await
    }

    /// [`posted_job`] for files already split into articles.
    async fn articles_job(
        files: Vec<(String, Vec<infinidysk_testkit::Article>)>,
        article: usize,
    ) -> (infinidysk_testkit::LoopbackServer, Arc<Job>, Nzb) {
        use infinidysk_nntp::{Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
        use infinidysk_testkit::LoopbackServer;

        let mut articles = Vec::new();
        let mut nzb = Nzb::default();
        for (name, posted) in files {
            nzb.files.push(nzb::File {
                subject: name,
                date: None,
                segments: posted
                    .iter()
                    .zip(1..)
                    .map(|(a, number)| nzb::Segment {
                        id: a.message_id.clone(),
                        bytes: u32::try_from(article).unwrap(),
                        number,
                        disputed: false,
                    })
                    .collect(),
                gap: false,
            });
            articles.extend(posted);
        }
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
            max_connections: 4,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let client = Arc::new(Client::new([Provider {
            pool: Pool::new(endpoint, config, Downloads::new(32)).unwrap(),
            key: "test".to_owned(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let job = job(
            &client,
            &Rules::default(),
            None,
            Arc::default(),
            None,
            None,
            false,
            Patched::new(),
        );
        (server, job, nzb)
    }

    #[tokio::test]
    async fn an_omitted_range_needs_one_posting_for_its_protected_file() {
        let index = include_bytes!("../../par2/tests/fixtures/set.par2");
        let set = infinidysk_par2::read(index);
        let file = set.files.iter().find(|f| f.length == 100_000).unwrap();
        let bytes: Vec<u8> = (0..100_000usize)
            .map(|i| ((i * 31 + i / 251) % 256).to_le_bytes()[0])
            .collect();
        let (_server, job, nzb) = posted_job(
            &[
                ("a.bin".into(), bytes.clone()),
                ("b.bin".into(), bytes),
                ("set.par2".into(), index.to_vec()),
            ],
            20_000,
        )
        .await;
        let key = Omitted {
            nzb: BlobId::new(),
            generation: 0,
            set: set.set_id.unwrap(),
            file: file.id,
            file_length: file.length,
            range: ByteRange {
                start: 40_000,
                end: 60_000,
            },
        };
        // Without the ownership check both complete postings would be accepted.
        let result = plan(
            &job,
            &nzb,
            0,
            Instant::now(),
            &mut Timings::default(),
            &[key],
        )
        .await;
        assert!(
            matches!(result, Err(Error::Missing(reason)) if reason.ends_with("the NZB lacks segments of this file"))
        );
    }

    /// One PAR2 set describing `files` by name and length, all opening with `data`'s 16 KiB.
    fn descriptions(data: &[u8], files: &[(&str, u64)]) -> Vec<u8> {
        use md5::{Digest as _, Md5};

        let hash_16k = infinidysk_par2::hash_16k(data);
        let mut index = Vec::new();
        for (name, length) in files {
            let mut name = name.as_bytes().to_vec();
            let id = Md5::digest([&hash_16k[..], &length.to_le_bytes(), &name].concat());
            name.resize(name.len().next_multiple_of(4), 0);
            let rest = [
                &[7; 16][..],
                b"PAR 2.0\0FileDesc",
                &id,
                &Md5::digest(&name),
                &hash_16k,
                &length.to_le_bytes(),
                &name,
            ]
            .concat();
            index.extend_from_slice(b"PAR2\0PKT");
            index.extend_from_slice(&(32 + rest.len() as u64).to_le_bytes());
            index.extend_from_slice(&Md5::digest(&rest));
            index.extend_from_slice(&rest);
        }
        index
    }

    /// Removes each of `fields` from the `=ybegin` line of an article.
    fn without(article: &mut infinidysk_testkit::Article, fields: &[&str]) {
        for field in fields {
            let field = field.as_bytes();
            let at = article.wire.windows(field.len()).position(|w| w == field);
            let at = at.expect("the field is posted");
            article.wire.drain(at..at + field.len());
        }
    }

    async fn outputs(job: &Arc<Job>, nzb: &Nzb) -> Result<Vec<String>, Error> {
        plan(job, nzb, 0, Instant::now(), &mut Timings::default(), &[])
            .await
            .map(|(outputs, ..)| outputs.iter().map(|output| output.path.join("/")).collect())
    }

    /// Below 16 KiB the PAR2 prefix hash covers the whole source, so it proves an article
    /// without `size=` complete even when its `total=` claims more parts.
    #[tokio::test]
    async fn a_short_sizeless_article_with_a_higher_part_count_takes_its_par2_name() {
        let data: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
        let mut posted = infinidysk_testkit::post("v", "clip.mkv", &data, data.len());
        assert_eq!(posted.len(), 1);
        let head = b"=ybegin part=1 total=2 line=128 name=clip.mkv\r\n";
        let wire = &mut posted[0].wire;
        let end = wire.iter().position(|&b| b == b'\n').unwrap();
        wire.splice(..=end, head.iter().copied());
        let index = descriptions(&data, &[("first.mkv", data.len() as u64)]);
        let index = infinidysk_testkit::post("p", "set.par2", &index, data.len());
        let files = vec![("clip.mkv".into(), posted), ("set.par2".into(), index)];
        let (_server, job, nzb) = articles_job(files, data.len()).await;
        assert_eq!(outputs(&job, &nzb).await.unwrap(), ["first.mkv"]);
    }

    /// Two articles of different widths post `total=3` and no `size=`. The first one's width
    /// does not bound the file: the decoded bytes end exactly at the PAR2 length.
    #[tokio::test]
    async fn uneven_sizeless_articles_with_a_higher_part_count_are_measured_against_par2() {
        let data: Vec<u8> = (0..60_000u32).map(|i| (i % 251) as u8).collect();
        let mut posted = [(1, 0..20_000), (3, 20_000..60_000)].map(|(part, range)| {
            let id = format!("u{part}@test");
            infinidysk_testkit::placed(&id, part, 3, data.len(), range.start, &data[range])
        });
        for article in &mut posted {
            without(article, &[&format!(" size={}", data.len())]);
        }
        let index = descriptions(&data, &[("first.mkv", data.len() as u64)]);
        let index = infinidysk_testkit::post("p", "set.par2", &index, 31_000);
        let files = vec![
            ("clip.mkv".into(), posted.to_vec()),
            ("set.par2".into(), index),
        ];
        let (_server, job, nzb) = articles_job(files, 31_000).await;
        assert_eq!(outputs(&job, &nzb).await.unwrap(), ["first.mkv"]);
    }

    /// Nothing in the articles says how long the file is, so a listing that lost its last one
    /// looks whole. PAR2 describes a source with this opening, and its length shows the loss,
    /// also when the opening spans several articles.
    #[tokio::test]
    async fn a_par2_length_shows_that_a_sizeless_listing_lost_its_tail() {
        let data: Vec<u8> = (0..20_480u32).map(|i| (i % 251) as u8).collect();
        for (width, count) in [(17_000, 2), (4096, 5)] {
            let mut posted = infinidysk_testkit::post("v", "clip.mkv", &data, width);
            assert_eq!(posted.len(), count);
            for article in &mut posted {
                without(article, &[&format!(" total={count}"), " size=20480"]);
            }
            let index = descriptions(&data, &[("first.mkv", data.len() as u64)]);
            let index = infinidysk_testkit::post("p", "set.par2", &index, width);
            let files = vec![("clip.mkv".into(), posted), ("set.par2".into(), index)];
            let (_server, job, mut nzb) = articles_job(files, width).await;
            assert_eq!(outputs(&job, &nzb).await.unwrap().len(), 1);

            nzb.files[0].segments.pop();
            assert!(matches!(outputs(&job, &nzb).await, Err(Error::Missing(_))));
        }
    }
}
