//! The tree served by `WebDAV` and FUSE alike:
//!
//! - `/content/<category>/<job>/…`: imported files.
//! - `/.ids/a/b/c/d/e/<id>`: every file by id, sharded by the id's first five hex digits.
//! - `/completed-symlinks/<category>/<job>/…`: completed downloads, each file a link to
//!   its `/.ids` path under the mount directory.
//! - `/nzbs/<category>/<file>`: queued NZBs.
//! - `/README`.

mod fence;
mod live;
pub mod rar;
mod reader;
mod scope;
mod session;

use std::collections::HashMap;
use std::hash::RandomState;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use infinidysk_core::{BlobId, FileMeta, ItemId, ItemKind, blob};
use infinidysk_db::{Db, HealthState, Item, QueueEntry, now_ms};
use infinidysk_nntp::Client;
use infinidysk_stream::{Budget, Cache, Fault, Gaps};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

pub use fence::{
    ArmedWrites, Publication, ReadFence, ReadLease, ReadVersion, RetiredWrites, WriteLease, Writers,
};
pub use infinidysk_db::ListingChange;
pub use rar::{RarSource, RarSpec, RarState, poll_pump};
pub use reader::{PartsReader, Reader};
pub use session::{
    Delivery, FuseOp, FuseOps, Handle, OpInFlight, Origin, PendingOp, PendingRead, ReadHook,
    ReadStage, Request, Session, Sessions, Tracing,
};

/// A reader for `meta` over `client` with a fresh budget: for import-time checks that
/// only read a file's head, like the signature check on a compressed archive member.
pub fn open_with_client(meta: &FileMeta, client: &Arc<Client>) -> Result<Reader, Error> {
    open_with_client_window(meta, client, 1 << 20)
}

/// Like [`open_with_client`], with a caller-chosen read window in bytes (benchmarks).
pub fn open_with_client_window(
    meta: &FileMeta,
    client: &Arc<Client>,
    window: u64,
) -> Result<Reader, Error> {
    Ok(Reader::new(
        meta,
        None,
        client,
        &Budget::new(usize::try_from(window).unwrap_or(usize::MAX)),
        None,
        window,
        None,
        None,
        None,
    )?
    .into_strict())
}

/// What the kernel applied to the FUSE mount, read back after tuning; `None` where
/// unreadable.
#[derive(Clone, Debug, Default)]
pub struct Kernel {
    /// The connection's FUSE control directory.
    pub connection: Option<std::path::PathBuf>,
    pub read_ahead_kb: Option<u64>,
    /// Requests the kernel keeps in flight before it queues the rest.
    pub max_background: Option<u32>,
    pub congestion_threshold: Option<u32>,
}

impl Kernel {
    /// Requests the kernel holds that are not answered yet, queued or in our hands.
    #[must_use]
    pub fn waiting(&self) -> Option<u64> {
        let dir = self.connection.as_ref()?;
        std::fs::read_to_string(dir.join("waiting"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Db(#[from] infinidysk_db::Error),
    #[error("stored blob is unreadable")]
    Blob(#[from] blob::Error),
    #[error("stored data is invalid: {0}")]
    Corrupt(&'static str),
}

/// Hex digits of the id prefix that shard `/.ids`.
const SHARD_DEPTH: usize = 5;
const HEX: &[u8; 16] = b"0123456789abcdef";
const README: &str = "\
content             imported files, by category and download
completed-symlinks  completed downloads; each file links to its .ids path
.ids                every file by id
nzbs                queued NZBs, by category
";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Root,
    Readme,
    /// `/content` or anything under it.
    Item(Item),
    /// `/.ids` (empty prefix) or one of its shard directories.
    Shard(String),
    /// A file under `/.ids`, named by its id.
    IdFile(Item),
    Nzbs,
    NzbCategory(String),
    Nzb(QueueEntry),
    /// `/completed-symlinks` (`None`) or a directory under it mirroring `/content`.
    Links(Option<Item>),
    /// A file under `/completed-symlinks`, pointing at `target`.
    Link {
        item: Item,
        target: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Symlink,
}

impl Node {
    pub fn name(&self) -> String {
        match self {
            Self::Root => String::new(),
            Self::Readme => "README".to_owned(),
            Self::Item(item) | Self::Links(Some(item)) | Self::Link { item, .. } => {
                item.name.clone()
            }
            Self::Shard(prefix) if prefix.is_empty() => ".ids".to_owned(),
            Self::Shard(prefix) => prefix[prefix.len() - 1..].to_owned(),
            Self::IdFile(item) => item.id.to_string(),
            Self::Nzbs => "nzbs".to_owned(),
            Self::NzbCategory(category) => category.clone(),
            Self::Nzb(entry) => entry.file_name.clone(),
            Self::Links(None) => "completed-symlinks".to_owned(),
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Item(item) | Self::Links(Some(item)) if item.kind == ItemKind::Directory => {
                Kind::Dir
            }
            Self::Root | Self::Shard(_) | Self::Nzbs | Self::NzbCategory(_) | Self::Links(_) => {
                Kind::Dir
            }
            Self::Link { .. } => Kind::Symlink,
            Self::Readme | Self::Item(_) | Self::IdFile(_) | Self::Nzb(_) => Kind::File,
        }
    }

    /// Bytes a read returns; a link's size is its target's length.
    pub fn size(&self) -> u64 {
        match self {
            Self::Readme => README.len() as u64,
            Self::Item(item) | Self::IdFile(item) => item.size.unwrap_or(0),
            Self::Nzb(entry) => entry.nzb_size,
            Self::Link { target, .. } => target.len() as u64,
            _ => 0,
        }
    }

    /// Unix milliseconds, whole seconds; entries without a date of their own get a fixed one.
    pub fn modified(&self) -> i64 {
        let at = match self {
            Self::Item(item)
            | Self::IdFile(item)
            | Self::Links(Some(item))
            | Self::Link { item, .. } => item.created_at,
            Self::Nzb(entry) => entry.created_at,
            _ => 0,
        };
        // Matches WebDAV dates and C#/rclone mounts, so exact-mtime scanners see no change.
        if at > 0 {
            at - at % 1000
        } else {
            FIXED_MODIFIED
        }
    }
}

/// 2000-01-01 UTC. Constant so media servers never see fixed folders as changed.
const FIXED_MODIFIED: i64 = 946_684_800_000;

/// How often a hidden entry's history row is re-checked while the hide holds.
const DELETE_HIDE: Duration = Duration::from_secs(30);

/// `/completed-symlinks` entries apps deleted, by content path. A hide lifts when its job's
/// history row goes — the download is gone for good then. Nothing stored changes meanwhile;
/// in memory only, so a restart shows the entries again until the row goes.
#[derive(Default)]
struct Deleted {
    hidden: Mutex<HashMap<String, Hide>>,
    hides: AtomicU64,
}

/// One hide: when it was last asked for (that only schedules the re-check; it never shows
/// the entry again on its own), the hide that set it, and the job folder the hidden path
/// belongs to.
#[derive(Clone)]
struct Hide {
    until: Instant,
    id: u64,
    job: ItemId,
}

/// Where a hide stands when its re-check fires.
#[derive(Debug, PartialEq, Eq)]
enum Expiry {
    /// The history row is gone; the entry shows again.
    Shown,
    /// A read or the row re-check kept it hidden until then.
    Later(Instant),
    /// A newer hide of the same path took over.
    Replaced,
}

impl Deleted {
    /// Hides `path` of job `job`; [`Self::expire`] takes the returned hide.
    fn hide(&self, path: &str, job: ItemId, now: Instant) -> u64 {
        let hide = self.hides.fetch_add(1, Ordering::Relaxed);
        let mut all = self.hidden.lock().unwrap_or_else(PoisonError::into_inner);
        all.insert(
            path.to_owned(),
            Hide {
                until: now + DELETE_HIDE,
                id: hide,
                job,
            },
        );
        hide
    }

    /// The current hide of `path`, if any.
    fn peek(&self, path: &str) -> Option<Hide> {
        self.hidden
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .cloned()
    }

    /// Keeps `path` hidden until `until` when the hide `id` still owns it.
    fn touch(&self, path: &str, id: u64, until: Instant) {
        let mut all = self.hidden.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hide) = all.get_mut(path)
            && hide.id == id
        {
            hide.until = until;
        }
    }

    /// Drops `path`'s hide when the hide `id` still owns it.
    fn remove_if(&self, path: &str, id: u64) {
        let mut all = self.hidden.lock().unwrap_or_else(PoisonError::into_inner);
        if all.get(path).is_some_and(|hide| hide.id == id) {
            all.remove(path);
        }
    }

    /// Whether `path` is hidden: a hide holds while its job's history row exists, so a
    /// deleted link stays hidden for good until the download leaves history. Asking keeps
    /// the re-check scheduled for another [`DELETE_HIDE`].
    async fn hides(&self, db: &Db, path: &str, now: Instant) -> bool {
        let Some(hide) = self.peek(path) else {
            return false;
        };
        if db.is_completed_dir(hide.job).await.unwrap_or(true) {
            self.touch(path, hide.id, now + DELETE_HIDE);
            true
        } else {
            self.remove_if(path, hide.id);
            false
        }
    }

    /// Re-checks `hide` of `path` at `now`: the hide holds while the history row exists,
    /// so the entry shows again only once the row is gone.
    async fn expire(&self, db: &Db, path: &str, hide: u64, now: Instant) -> Expiry {
        let Some(current) = self.peek(path) else {
            return Expiry::Shown;
        };
        if current.id != hide {
            return Expiry::Replaced;
        }
        if current.until > now {
            return Expiry::Later(current.until);
        }
        if db.is_completed_dir(current.job).await.unwrap_or(true) {
            let until = now + DELETE_HIDE;
            self.touch(path, hide, until);
            Expiry::Later(until)
        } else {
            self.remove_if(path, hide);
            Expiry::Shown
        }
    }
}

/// Told which segment (flat index across parts) of which file playback zero-filled.
/// The version is `None` for a read no repair publication coordinates.
pub type FaultReport = Arc<dyn Fn(ItemId, Option<ReadVersion>, usize, Fault) + Send + Sync>;
type GapEntries = Arc<Mutex<HashMap<ItemId, (Option<ReadVersion>, Arc<Gaps>)>>>;

struct Opening {
    /// The item the repair context came from, refreshed when the node had no NZB link.
    item: Item,
    meta: Arc<FileMeta>,
    source: Option<(BlobId, i64)>,
    /// `None` when no repair can publish or be served.
    version: Option<ReadVersion>,
    _lease: Option<ReadLease>,
}

pub struct Vfs {
    db: Db,
    client: Arc<Client>,
    budget: Budget,
    cache: Option<Arc<Cache>>,
    report: Option<FaultReport>,
    fences: fence::Fences,
    /// Whether a repair worker may publish while files are open; set before serving.
    publisher: bool,
    /// Bytes each reader keeps in flight ahead of its position.
    read_ahead: AtomicU64,
    /// Read-ahead PAR2 repair window in seconds for files opened from now on; 0 disables.
    read_ahead_repair: AtomicU32,
    /// Damage caps for gap-tolerant media; off, every file stops at its 3rd fill in a row.
    gap_tolerance: AtomicBool,
    /// Holes of recently read files, shared by all their readers.
    gaps: GapEntries,
    /// Mid-stream release failover (#61): per open item, the inbox a swap target arrives on.
    failovers: Mutex<HashMap<ItemId, watch::Sender<Option<ItemId>>>>,
    /// Where the tree is mounted for the apps that follow links; link targets start here.
    mount_dir: String,
    sessions: Arc<Sessions>,
    /// Decoded metadata by blob and [`Db::blob_epoch`], so reopening a file skips
    /// fetching and decoding it.
    metas: Metas,
    deleted: Arc<Deleted>,
}

/// Default decoded-metadata cache: about 570k segments; `performance.meta_cache_mb`
/// overrides it.
const META_CACHE_BYTES: u64 = 64_000_000;
/// Rough decoded size of one segment: its message id and fields.
const SEGMENT_BYTES: u64 = 112;

/// One shard: each shard caps its entries at its share of the capacity, and one large
/// file's metadata is several MB. Opens are too rare to contend on it.
type Metas = quick_cache::sync::Cache<
    (BlobId, u64),
    (i64, Arc<FileMeta>),
    BySegments,
    RandomState,
    quick_cache::sync::DefaultLifecycle<(BlobId, u64), (i64, Arc<FileMeta>)>,
>;

/// A metadata cache weighing entries by their segment count, capped at `capacity_bytes`.
fn metas(capacity_bytes: u64) -> Metas {
    Metas::with_options(
        quick_cache::OptionsBuilder::new()
            .shards(1)
            .estimated_items_capacity(1024)
            .weight_capacity(capacity_bytes)
            .build()
            .expect("both required options are set"),
        BySegments,
        RandomState::new(),
        quick_cache::sync::DefaultLifecycle::default(),
    )
}

#[derive(Clone)]
struct BySegments;

impl quick_cache::Weighter<(BlobId, u64), (i64, Arc<FileMeta>)> for BySegments {
    fn weight(&self, _: &(BlobId, u64), (_, meta): &(i64, Arc<FileMeta>)) -> u64 {
        let segments = match &**meta {
            FileMeta::Nzb(f) => f.segments.items.len(),
            FileMeta::Multipart(f) => f.parts.iter().map(|p| p.segments.items.len()).sum(),
            FileMeta::Archive(f) => f.parts.iter().map(|p| p.segments.items.len()).sum(),
        };
        (segments as u64 + 1) * SEGMENT_BYTES
    }
}

impl Vfs {
    /// Readers fetch up to `read_ahead` bytes ahead and share `budget`.
    pub fn new(
        db: Db,
        client: Arc<Client>,
        budget: Budget,
        read_ahead: u64,
        mount_dir: &str,
    ) -> Self {
        Self {
            db,
            client,
            budget,
            cache: None,
            report: None,
            fences: fence::Fences::default(),
            publisher: false,
            read_ahead: AtomicU64::new(read_ahead),
            read_ahead_repair: AtomicU32::new(0),
            gap_tolerance: AtomicBool::new(true),
            gaps: Arc::default(),
            failovers: Mutex::new(HashMap::new()),
            mount_dir: mount_dir.trim_end_matches('/').to_owned(),
            sessions: Arc::default(),
            metas: metas(META_CACHE_BYTES),
            deleted: Arc::default(),
        }
    }

    /// Rebuilds the decoded-metadata cache with `bytes` of capacity, dropping what it
    /// held; readers already open keep their own copy.
    #[must_use]
    pub fn with_meta_cache(mut self, bytes: u64) -> Self {
        self.metas = metas(bytes);
        self
    }

    /// The NNTP client every reader fetches through.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Lets [`Self::begin_publication`] replace bytes under open readers.
    #[must_use]
    pub const fn with_repair_publisher(mut self) -> Self {
        self.publisher = true;
        self
    }

    /// Whether reads coordinate with repairs: a publisher exists or stored repairs may
    /// be served. Without either, files open the plain reader.
    pub fn coordinates_repairs(&self) -> bool {
        self.publisher || self.db.may_have_repairs()
    }

    /// Shared read admission for every FUSE path and handle of an item.
    pub fn read_fence(&self, item: ItemId) -> ReadFence {
        self.fences.get(item)
    }

    /// [`Self::read_fence`] when reads coordinate with repairs.
    pub fn coordinated_fence(&self, item: ItemId) -> Option<ReadFence> {
        self.coordinates_repairs().then(|| self.fences.get(item))
    }

    pub fn uses_database(&self, db: &Db) -> bool {
        self.db.same_owner(db)
    }

    /// Listing changes from now on; the FUSE mount invalidates kernel entries on them.
    /// A lagging receiver gets `Lagged` and should assume every listing changed.
    #[must_use]
    pub fn subscribe_listings(&self) -> broadcast::Receiver<ListingChange> {
        self.db.subscribe_listings()
    }

    /// Close admission only for this NZB and globally shared named articles.
    pub fn begin_publication(
        &self,
        nzb: BlobId,
        patches: &[infinidysk_core::repair::Patch],
    ) -> std::io::Result<Publication> {
        if !self.publisher {
            return Err(std::io::Error::other(
                "repair publication needs a VFS built with a repair publisher",
            ));
        }
        self.fences.publish(nzb, patches)
    }

    /// Readers serve and keep segments through `cache`.
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<Cache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Tells `report` about every segment playback could not get.
    #[must_use]
    pub fn with_report(mut self, report: FaultReport) -> Self {
        self.report = Some(report);
        self
    }

    /// Read-ahead for files opened from now on.
    pub fn set_read_ahead(&self, bytes: u64) {
        self.read_ahead.store(bytes, Ordering::Relaxed);
    }

    /// Sets the hook [`Sessions`] fires when an external read is worth persisting again.
    pub fn set_read_hook(&self, hook: ReadHook) {
        self.sessions.set_read_hook(hook);
    }

    /// The inbox an open item's reader listens on for a mid-stream release swap (#61).
    /// Dead inboxes (their reader closed) are dropped here.
    pub fn failover_inbox(&self, item: ItemId) -> watch::Receiver<Option<ItemId>> {
        let mut failovers = self
            .failovers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        failovers.retain(|_, tx| tx.receiver_count() > 0);
        failovers
            .entry(item)
            .or_insert_with(|| watch::channel(None).0)
            .subscribe()
    }

    /// Swaps the open readers of `from` to `to` mid-stream; `false` when nobody reads `from`.
    pub fn failover_to(&self, from: ItemId, to: ItemId) -> bool {
        let tx = {
            let failovers = self
                .failovers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            failovers.get(&from).cloned()
        };
        let Some(tx) = tx else {
            return false;
        };
        if tx.send(Some(to)).is_err() {
            self.failovers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&from);
            return false;
        }
        true
    }

    /// Read-ahead PAR2 repair window in seconds for files opened from now on (v1 fork
    /// `repair.readahead.*`); `None` disables the widening.
    pub fn set_read_ahead_repair(&self, window_seconds: Option<u32>) {
        self.read_ahead_repair
            .store(window_seconds.unwrap_or(0), Ordering::Relaxed);
    }

    /// Whether gap-tolerant media may play past damage up to the health caps.
    pub fn set_gap_tolerance(&self, on: bool) {
        self.gap_tolerance.store(on, Ordering::Relaxed);
    }

    /// Decoded bytes all readers may hold together.
    pub const fn budget(&self) -> &Budget {
        &self.budget
    }

    pub const fn db(&self) -> &Db {
        &self.db
    }

    /// Native aliases and active readers retain their source/article identities.
    pub fn repair_pins(
        &self,
    ) -> (
        std::collections::BTreeSet<BlobId>,
        std::collections::BTreeSet<String>,
    ) {
        let gaps = self
            .gaps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.fences.repair_pins(|item| gaps.contains_key(&item))
    }

    /// Item files open now, and traced reads.
    pub const fn sessions(&self) -> &Arc<Sessions> {
        &self.sessions
    }

    /// The node at `path` (`/`-separated, decoded; leading and repeated `/` ignored).
    pub async fn lookup(&self, path: &str) -> Result<Option<Node>, Error> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.iter().any(|p| *p == "." || *p == "..") {
            return Ok(None);
        }
        let Some((top, rest)) = parts.split_first() else {
            return Ok(Some(Node::Root));
        };
        match *top {
            "README" if rest.is_empty() => Ok(Some(Node::Readme)),
            "content" => Ok(self
                .db
                .item_by_path(&content_path(rest))
                .await?
                .filter(visible)
                .map(Node::Item)),
            ".ids" => self.lookup_id(rest).await,
            "nzbs" => self.lookup_nzb(rest).await,
            "completed-symlinks" => self.lookup_link(rest).await,
            _ => Ok(None),
        }
    }

    async fn lookup_id(&self, rest: &[&str]) -> Result<Option<Node>, Error> {
        let (shards, file) = rest.split_at(rest.len().min(SHARD_DEPTH));
        let mut prefix = String::with_capacity(SHARD_DEPTH);
        for shard in shards {
            match shard.as_bytes() {
                [c] if HEX.contains(c) => prefix.push(char::from(*c)),
                _ => return Ok(None),
            }
        }
        let [name] = file else {
            return Ok(file.is_empty().then_some(Node::Shard(prefix)));
        };
        let Ok(id) = name.parse::<ItemId>() else {
            return Ok(None);
        };
        if *name != id.to_string() || !name.starts_with(&prefix) {
            return Ok(None);
        }
        Ok(self
            .db
            .item(id)
            .await?
            .filter(|i| i.kind != ItemKind::Directory && visible(i))
            .map(Node::IdFile))
    }

    async fn lookup_nzb(&self, rest: &[&str]) -> Result<Option<Node>, Error> {
        let (category, file) = match rest {
            [] => return Ok(Some(Node::Nzbs)),
            [category] => (*category, None),
            [category, file] => (*category, Some(*file)),
            _ => return Ok(None),
        };
        let queue = self.db.queue().await?;
        let mut entries = queue.into_iter().filter(|e| e.category == category);
        Ok(match file {
            None => entries
                .next()
                .map(|_| Node::NzbCategory(category.to_owned())),
            Some(file) => entries.find(|e| e.file_name == file).map(Node::Nzb),
        })
    }

    async fn lookup_link(&self, rest: &[&str]) -> Result<Option<Node>, Error> {
        if rest.is_empty() {
            return Ok(Some(Node::Links(None)));
        }
        let now = Instant::now();
        let mut hidden = false;
        for n in 2..=rest.len() {
            if self
                .deleted
                .hides(&self.db, &content_path(&rest[..n]), now)
                .await
            {
                hidden = true;
                break;
            }
        }
        if hidden {
            return Ok(None);
        }
        let Some(item) = self
            .db
            .item_by_path(&content_path(rest))
            .await?
            .filter(visible)
        else {
            return Ok(None);
        };
        let job = match rest.len() {
            1 => None,
            2 => Some(item.id),
            _ => self
                .db
                .item_by_path(&content_path(&rest[..2]))
                .await?
                .map(|i| i.id),
        };
        if let Some(job) = job
            && !self.db.is_completed_dir(job).await?
        {
            return Ok(None);
        }
        Ok(match (rest.len(), item.kind) {
            (_, ItemKind::Directory) => Some(Node::Links(Some(item))),
            (1 | 2, _) => None,
            _ => Some(self.link(item)),
        })
    }

    /// Accepts an app deleting a download's links or folders under
    /// `/completed-symlinks/<category>/` after it imported them: hides `node` until the
    /// job's history row goes. `false` for anything else, which stays read-only.
    pub async fn delete_link(&self, node: &Node) -> bool {
        let (Node::Links(Some(item)) | Node::Link { item, .. }) = node else {
            return false;
        };
        if item.parent == Some(ItemId::CONTENT) {
            return false;
        }
        // The job folder the deleted path belongs to; its history row decides when the
        // hide lifts.
        let job = match job_path(&item.path) {
            Some(path) if path == item.path => item.id,
            Some(path) => match self.db.item_by_path(path).await {
                Ok(Some(job)) => job.id,
                _ => return false,
            },
            None => return false,
        };
        let now = Instant::now();
        let hide = self.deleted.hide(&item.path, job, now);
        if !self.db.listings_heard() {
            return true;
        }
        self.db
            .listing_changed(|| ListingChange::Link(item.path.clone()));
        let (deleted, db, path) = (
            Arc::clone(&self.deleted),
            self.db.clone(),
            item.path.clone(),
        );
        // Re-checks the hide while the history row exists, so a listing read while it was
        // hidden is not kept; announces the end only once the row is gone.
        tokio::spawn(async move {
            let mut until = now + DELETE_HIDE;
            loop {
                tokio::time::sleep_until(until.into()).await;
                match deleted.expire(&db, &path, hide, Instant::now()).await {
                    Expiry::Later(later) => until = later,
                    Expiry::Replaced => return,
                    Expiry::Shown => {
                        db.listing_changed(|| ListingChange::Link(path));
                        return;
                    }
                }
            }
        });
        true
    }

    fn link(&self, item: Item) -> Node {
        let target = self.id_link(item.id);
        Node::Link { item, target }
    }

    /// Where a file's `/.ids` entry is under the mount directory; links point here.
    pub fn id_link(&self, id: ItemId) -> String {
        format!("{}/{}", self.mount_dir, id.ids_path())
    }

    /// Children of a directory, in listing order; empty for files.
    pub async fn list(&self, node: &Node) -> Result<Vec<Node>, Error> {
        Ok(match node {
            Node::Root => {
                let content = self
                    .db
                    .item(ItemId::CONTENT)
                    .await?
                    .ok_or(Error::Corrupt("/content is missing"))?;
                vec![
                    Node::Shard(String::new()),
                    Node::Readme,
                    Node::Links(None),
                    Node::Item(content),
                    Node::Nzbs,
                ]
            }
            Node::Item(item) if item.kind == ItemKind::Directory => self
                .db
                .children(item.id)
                .await?
                .into_iter()
                .filter(visible)
                .map(Node::Item)
                .collect(),
            Node::Shard(prefix) if prefix.len() < SHARD_DEPTH => HEX
                .iter()
                .map(|c| Node::Shard(format!("{prefix}{}", char::from(*c))))
                .collect(),
            Node::Shard(prefix) => {
                let (start, end) = id_range(prefix)?;
                self.db
                    .files_in_id_range(start, end)
                    .await?
                    .into_iter()
                    .filter(visible)
                    .map(Node::IdFile)
                    .collect()
            }
            Node::Nzbs => {
                let mut categories: Vec<String> = self
                    .db
                    .queue()
                    .await?
                    .into_iter()
                    .map(|e| e.category)
                    .filter(|c| !c.is_empty() && !c.contains('/'))
                    .collect();
                categories.sort_unstable();
                categories.dedup();
                categories.into_iter().map(Node::NzbCategory).collect()
            }
            Node::NzbCategory(category) => {
                let mut entries: Vec<QueueEntry> = self
                    .db
                    .queue()
                    .await?
                    .into_iter()
                    .filter(|e| &e.category == category && !e.file_name.contains('/'))
                    .collect();
                entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));
                entries.into_iter().map(Node::Nzb).collect()
            }
            Node::Links(None) => self
                .db
                .children(ItemId::CONTENT)
                .await?
                .into_iter()
                .filter(|i| i.kind == ItemKind::Directory)
                .map(|i| Node::Links(Some(i)))
                .collect(),
            Node::Links(Some(dir)) if dir.parent == Some(ItemId::CONTENT) => {
                let now = Instant::now();
                let mut out = Vec::new();
                for i in self.db.completed_dirs(dir.id).await? {
                    if !self.deleted.hides(&self.db, &i.path, now).await {
                        out.push(Node::Links(Some(i)));
                    }
                }
                out
            }
            Node::Links(Some(dir)) => {
                let now = Instant::now();
                let mut out = Vec::new();
                for i in self.db.children(dir.id).await? {
                    if visible(&i) && !self.deleted.hides(&self.db, &i.path, now).await {
                        out.push(match i.kind {
                            ItemKind::Directory => Node::Links(Some(i)),
                            _ => self.link(i),
                        });
                    }
                }
                out
            }
            _ => Vec::new(),
        })
    }

    /// A reader over a file's bytes; `None` for directories. Item files are listed in
    /// [`sessions`](Self::sessions) while open.
    pub async fn open(&self, node: &Node, origin: Origin) -> Result<Option<Handle>, Error> {
        let memory =
            |bytes: Vec<u8>| Ok(Some(Handle::new(Reader::Memory(Cursor::new(bytes)), None)));
        match node {
            Node::Readme => memory(README.as_bytes().to_vec()),
            Node::Link { target, .. } => memory(target.clone().into_bytes()),
            Node::Nzb(entry) => {
                let raw = self
                    .db
                    .blob(entry.nzb_blob)
                    .await?
                    .ok_or(Error::Corrupt("NZB blob is missing"))?;
                memory(blob::decode_nzb(&raw)?)
            }
            Node::Item(item) | Node::IdFile(item) if item.kind != ItemKind::Directory => {
                let Opening {
                    item: current,
                    meta,
                    source,
                    version,
                    _lease,
                } = self.opening(item).await?;
                let session =
                    self.sessions
                        .start(item.id, item.path.clone(), item.size.unwrap_or(0), origin);
                let reader = live::Opened {
                    db: self.db.clone(),
                    item: current,
                    client: Arc::clone(&self.client),
                    budget: self.budget.clone(),
                    cache: self.cache.clone(),
                    read_ahead: self.read_ahead.load(Ordering::Relaxed),
                    read_ahead_repair: {
                        let window = self.read_ahead_repair.load(Ordering::Relaxed);
                        (window > 0).then_some(window)
                    },
                    trace: session.trace(),
                    report: self.report.clone(),
                    gaps: Some((
                        Arc::clone(&self.gaps),
                        self.gap_tolerance.load(Ordering::Relaxed),
                    )),
                    watch: Some(session.watch()),
                    fences: self.fences.clone(),
                    failover: Some(self.failover_inbox(item.id)),
                }
                .reader(&meta, source, version)?;
                Ok(Some(Handle::new(reader, Some(session))))
            }
            _ => Ok(None),
        }
    }

    /// A reader for media analysis: shared cache, minimum read window, no session or
    /// fault reports, and reads fail instead of zero-filling.
    pub async fn open_analysis(&self, item: &Item) -> Result<Reader, Error> {
        let Opening {
            item,
            meta,
            source,
            version,
            _lease,
        } = self.opening(item).await?;
        let mut reader = live::Opened {
            db: self.db.clone(),
            item,
            client: Arc::clone(&self.client),
            budget: self.budget.clone(),
            cache: self.cache.clone(),
            read_ahead: 0,
            read_ahead_repair: None,
            trace: None,
            report: None,
            gaps: None,
            watch: None,
            fences: self.fences.clone(),
            failover: None,
        }
        .reader(&meta, source, version)?;
        if let Reader::Live(live) = &mut reader {
            live.settle_publications();
        }
        Ok(reader)
    }

    async fn opening(&self, item: &Item) -> Result<Opening, Error> {
        open_item(
            &self.db,
            &self.fences,
            Some(&self.metas),
            self.coordinates_repairs(),
            item,
        )
        .await
    }

    /// Like [`open_analysis`](Self::open_analysis), but uncached, for a file not stored yet.
    pub fn open_meta(&self, meta: &FileMeta) -> Result<Reader, Error> {
        Ok(Reader::new(
            meta,
            None,
            &self.client,
            &self.budget,
            None,
            0,
            None,
            None,
            None,
        )?
        .into_strict())
    }

    /// Opens a file that is not in the tree — e.g. a play candidate streamed straight from
    /// its NZB — with the full playback options: shared budget and cache, read-ahead, and
    /// a session so live read tracking sees it. `name` only labels traces and gap reports.
    pub fn open_adhoc(&self, meta: &FileMeta, name: &str, origin: Origin) -> Result<Handle, Error> {
        let kind = match meta {
            FileMeta::Nzb(_) => ItemKind::NzbFile,
            FileMeta::Multipart(_) | FileMeta::Archive(_) => ItemKind::Multipart,
        };
        let item = Item {
            id: ItemId::new(),
            parent: None,
            name: name.to_owned(),
            path: format!("/adhoc/{name}"),
            kind,
            size: Some(meta.size()),
            meta_blob: None,
            nzb_blob: None,
            created_at: now_ms(),
            release_date: None,
            health_state: HealthState::Unchecked,
            encrypted: meta.encrypted(),
        };
        let session =
            self.sessions
                .start(item.id, item.path.clone(), item.size.unwrap_or(0), origin);
        // A fresh fence version keeps the reader a `LiveReader` so a mid-stream release
        // failover (#61) can swap it; nothing ever publishes on an adhoc item's fence.
        let item_id = item.id;
        let version = self.fences.get(item_id).version();
        let reader = live::Opened {
            db: self.db.clone(),
            item,
            client: Arc::clone(&self.client),
            budget: self.budget.clone(),
            cache: self.cache.clone(),
            read_ahead: self.read_ahead.load(Ordering::Relaxed),
            read_ahead_repair: {
                let window = self.read_ahead_repair.load(Ordering::Relaxed);
                (window > 0).then_some(window)
            },
            trace: session.trace(),
            report: self.report.clone(),
            gaps: Some((
                Arc::clone(&self.gaps),
                self.gap_tolerance.load(Ordering::Relaxed),
            )),
            watch: Some(session.watch()),
            fences: self.fences.clone(),
            failover: Some(self.failover_inbox(item_id)),
        }
        .reader(&Arc::new(meta.clone()), None, Some(version))?;
        Ok(Handle::new(reader, Some(session)))
    }
}

/// Hidden files wait for their replacement and are not served.
fn visible(item: &Item) -> bool {
    item.health_state != HealthState::Hidden
}

/// Admits an item for reading: with `coordinated`, through its repair fence and with a
/// repair source; without, a plain reader. Shared by [`Vfs::opening`] and the failover
/// swap, which reopens another item under the same rules (`metas` may be `None` there).
pub(crate) async fn open_item(
    db: &Db,
    fences: &fence::Fences,
    metas: Option<&Metas>,
    coordinated: bool,
    item: &Item,
) -> Result<Opening, Error> {
    if !coordinated {
        let (_, meta) = meta_of(db, metas, item).await?;
        return Ok(Opening {
            item: item.clone(),
            meta,
            source: None,
            version: None,
            _lease: None,
        });
    }
    // A retained node may predate a restored NZB link; without it the repair
    // context below could not find committed repairs.
    let current;
    let item = if item.nzb_blob.is_none() {
        current = db.item(item.id).await?;
        current.as_ref().unwrap_or(item)
    } else {
        item
    };
    // A health write can advance the metadata generation mid-open; reload a few times.
    let mut stale = 0;
    loop {
        let stamp = fences.stamp();
        let (generation, meta) = meta_of(db, metas, item).await?;
        match fences.admit(stamp, item.id, scope::Scope::new(item.nzb_blob, &meta)) {
            fence::Admission::Retry => {}
            fence::Admission::Wait(mut done) => {
                let _ = done.changed().await;
            }
            fence::Admission::Ready(fence) => {
                let lease = fence.read().await?;
                if stamp != fences.stamp() {
                    continue;
                }
                let Some(source) = repair_context(db, item, generation, &meta).await? else {
                    stale += 1;
                    if stale >= 3 {
                        return Err(Error::Corrupt("repair metadata changed while opening file"));
                    }
                    continue;
                };
                return Ok(Opening {
                    item: item.clone(),
                    meta,
                    source,
                    version: Some(fence.version()),
                    _lease: Some(lease),
                });
            }
        }
    }
}

/// The repair source of an admitted item, or `None` to reload metadata and admit again.
async fn repair_context(
    db: &Db,
    item: &Item,
    meta_generation: i64,
    meta: &FileMeta,
) -> Result<Option<Option<(BlobId, i64)>>, Error> {
    let Some((metadata, nzb)) = item.meta_blob.zip(item.nzb_blob) else {
        return Ok(Some(None));
    };
    let Some((generation, current)) = db.repair_generations(item.id, metadata, nzb).await? else {
        return if db.may_have_repairs() && meta.has_placeholders() {
            Err(Error::Corrupt("repair source changed while opening file"))
        } else {
            Ok(Some(None))
        };
    };
    // Cached metadata can straddle a blob update; never pair it with newer NZB bytes.
    // `None` asks the caller to reload the metadata and admit again.
    if current != meta_generation {
        return Ok(None);
    }
    Ok(Some(Some((nzb, generation))))
}

/// The file's decoded metadata and its blob generation; with `metas`, concurrent first
/// opens fetch it once.
pub(crate) async fn meta_of(
    db: &Db,
    metas: Option<&Metas>,
    item: &Item,
) -> Result<(i64, Arc<FileMeta>), Error> {
    let id = item
        .meta_blob
        .ok_or(Error::Corrupt("file has no metadata"))?;
    // Read before the blob, so an update racing this load lands under a newer epoch.
    let key = (id, db.blob_epoch());
    if let Some(cache) = metas {
        cache
            .get_or_insert_async(&key, async {
                let (generation, raw) = db
                    .blob_with_generation(id)
                    .await?
                    .ok_or(Error::Corrupt("metadata blob is missing"))?;
                Ok((generation, Arc::new(blob::decode_meta(&raw)?)))
            })
            .await
    } else {
        let (generation, raw) = db
            .blob_with_generation(id)
            .await?
            .ok_or(Error::Corrupt("metadata blob is missing"))?;
        Ok((generation, Arc::new(blob::decode_meta(&raw)?)))
    }
}

/// `/content/<rest…>` for path components `rest`.
fn content_path(rest: &[&str]) -> String {
    let mut path = "/content".to_owned();
    for part in rest {
        path.push('/');
        path.push_str(part);
    }
    path
}

/// The job folder `/content/<category>/<job>` a content path belongs to.
fn job_path(path: &str) -> Option<&str> {
    if !path.starts_with("/content/") {
        return None;
    }
    let mut end = path.len();
    let mut slashes = 0;
    for (i, b) in path.bytes().enumerate() {
        if b == b'/' {
            slashes += 1;
            if slashes == 4 {
                end = i;
                break;
            }
        }
    }
    (slashes == 3 || slashes == 4).then_some(&path[..end])
}

/// Ids starting with the hex `prefix`, as `start..end` (`None` = unbounded).
fn id_range(prefix: &str) -> Result<(ItemId, Option<ItemId>), Error> {
    let bits = 4 * u32::try_from(prefix.len()).map_err(|_| Error::Corrupt("shard prefix"))?;
    let value = u128::from_str_radix(prefix, 16).map_err(|_| Error::Corrupt("shard prefix"))?;
    let shift = 128 - bits;
    let end = value
        .checked_add(1)
        .filter(|end| end.leading_zeros() >= 128 - bits)
        .map(|end| ItemId(Uuid::from_u128(end << shift)));
    Ok((ItemId(Uuid::from_u128(value << shift)), end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_ranges_cover_exactly_the_prefix() {
        let (start, end) = id_range("abcde").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(start.0, Uuid::from_u128(0xabcde << 108));
        assert_eq!(end.map(|e| e.0), Some(Uuid::from_u128(0xabcdf << 108)));
        assert_eq!(id_range("fffff").map(|r| r.1).ok(), Some(None));
    }

    #[tokio::test]
    async fn a_hide_holds_while_the_history_row_exists_and_lifts_when_it_goes() {
        use infinidysk_core::JobId;
        use infinidysk_db::{HistoryEntry, JobStatus};

        let path = std::env::temp_dir().join(format!("infinidysk-vfs-{}.sqlite", ItemId::new()));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
        let job = Item::child(&tv, "job", ItemKind::Directory).unwrap();
        db.insert(std::slice::from_ref(&tv), &[]).await.unwrap();
        let history = HistoryEntry {
            id: JobId::new(),
            created_at: 1,
            file_name: "job.nzb".to_owned(),
            job_name: "job".to_owned(),
            category: "tv".to_owned(),
            status: JobStatus::Completed,
            total_bytes: 0,
            download_seconds: 0,
            fail_message: None,
            download_dir: Some(job.id),
            nzb_blob: None,
            storage: None,
            indexer_name: None,
        };
        db.add_history(&history, std::slice::from_ref(&job), &[])
            .await
            .unwrap();

        let deleted = Deleted::default();
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let a = "/content/tv/job/a.mkv";
        let hide = deleted.hide(a, job.id, start);
        assert!(!deleted.hides(&db, "/content/tv/job/b.mkv", at(1)).await);
        assert!(deleted.hides(&db, a, at(1)).await);

        // The re-check does not show the entry again while the history row exists.
        assert!(deleted.hides(&db, a, at(29)).await);
        assert_eq!(
            deleted.expire(&db, a, hide, at(30)).await,
            Expiry::Later(at(59))
        );
        assert_eq!(
            deleted.expire(&db, a, hide, at(60)).await,
            Expiry::Later(at(90))
        );
        assert!(deleted.hides(&db, a, at(89)).await);
        assert_eq!(
            deleted.expire(&db, a, hide, at(120)).await,
            Expiry::Later(at(150))
        );

        // A newer hide of the same path owns its end.
        let old = deleted.hide("/content/tv/old", job.id, at(100));
        let new = deleted.hide("/content/tv/old", job.id, at(110));
        assert_eq!(
            deleted.expire(&db, "/content/tv/old", old, at(150)).await,
            Expiry::Replaced
        );
        assert_eq!(
            deleted.expire(&db, "/content/tv/old", new, at(200)).await,
            Expiry::Later(at(230))
        );

        // When the history row goes, the hide lifts and the entry is dropped.
        db.delete_history(&[history.id]).await.unwrap();
        assert_eq!(deleted.expire(&db, a, hide, at(160)).await, Expiry::Shown);
        assert!(!deleted.hides(&db, a, at(200)).await);
        assert!(
            !deleted
                .hidden
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(a)
        );
    }
}
