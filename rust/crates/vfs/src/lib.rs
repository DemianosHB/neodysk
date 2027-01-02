//! The tree served by `WebDAV` and FUSE alike:
//!
//! - `/content/<category>/<job>/…`: imported files.
//! - `/.ids/a/b/c/d/e/<id>`: every file by id, sharded by the id's first five hex digits.
//! - `/completed-symlinks/<category>/<job>/…`: completed downloads, each file a link to
//!   its `/.ids` path under the mount directory; a season pack's episodes also show under
//!   `<series>/Season NN` with their `SxxExx` names (`imports.season_pack_split`).
//! - `/nzbs/<category>/<file>`: queued NZBs.
//! - `/README`.

mod external;
mod fence;
mod hide;
mod live;
mod pace;
mod pack;
pub mod rar;
pub use subhash::{HASH_WINDOW, SubtitleHashes, opensubtitles_hash};
mod reader;
mod scope;
mod session;
mod subhash;
mod subs;
mod voids;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::RandomState;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Instant;

use infinidysk_core::{
    BlobId, FileMeta, FilePart, ItemId, ItemKind, Par2Proof, Segment, Segments, Slice, blob,
};
use infinidysk_db::{Db, HealthState, Item, QueueEntry, now_ms};
use infinidysk_nntp::Client;
use infinidysk_stream::{Budget, Cache, Fault, Gaps, GeometryCache, Report};
use tokio::sync::broadcast;
use uuid::Uuid;

pub use external::External;
pub use fence::{
    ArmedWrites, Publication, ReadFence, ReadLease, ReadVersion, RetiredWrites, WriteLease, Writers,
};
pub use infinidysk_db::ListingChange;
pub use live::FailoverTap;
pub use rar::{RarSource, RarSpec, RarState, poll_pump};
pub use reader::{PartsReader, ReadAhead, Reader};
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
        infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
        0,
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
    #[error("server is shutting down")]
    ShuttingDown,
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
    /// A folder the season-pack split makes under `/completed-symlinks/<category>/<job>`;
    /// `dirs` is its path below the job folder, e.g. `["Show", "Season 01"]`.
    PackDir {
        job: Item,
        dirs: Vec<String>,
    },
    /// A file of a season pack's split under `/completed-symlinks`, named by its episode
    /// tag and pointing at `target`.
    PackLink {
        item: Item,
        target: String,
        name: String,
    },
    /// A virtual subtitle file next to its video: `Movie.de.srt` for one embedded track
    /// of `parent`, extracted lazily at read time (#192).
    Subtitle(SubtitleFile),
    /// A synthetic folder between the root and an imported file, resolved by `lookup` only
    /// (never listed) from the `legacy_paths` of a migrated install.
    LegacyDir(String),
    /// A file resolved by `lookup` only, through a migrated install's `legacy_paths`.
    LegacyFile(Item),
    /// A folder or file of the external SABnzbd's completed folder under `/forwarded`.
    External(External),
}

/// One virtual subtitle file served next to its video file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleFile {
    /// The video file the track is embedded in.
    pub parent: Item,
    /// Path of the directory the virtual file appears in (the video's own folder).
    pub dir: String,
    /// Ordinal of the subtitle track among the parent's subtitle streams, in the order
    /// the media analysis lists them and the Matroska `TrackEntry`s appear in.
    pub ordinal: usize,
    /// Two-letter language code used in `name`.
    pub lang: String,
    /// File extension served (`srt`, `ass`, `vtt`).
    pub ext: &'static str,
    /// Virtual file name, `<stem>.<lang>[.forced][.sdh].<ext>`.
    pub name: String,
    /// Bytes of the extracted track, once it is cached; `None` while it still has to be
    /// extracted (#473).
    pub size: Option<u64>,
}

impl SubtitleFile {
    /// The virtual path of this subtitle under `/content`.
    #[must_use]
    pub fn path(&self) -> String {
        format!("{}/{}", self.dir, self.name)
    }
}

/// High bit of an altmount compatibility use counter while its retirement is committing or
/// done. [`admit_altmount_use`] refuses while it is set, so no use can slip past a retirement.
pub const ALTMOUNT_RETIRED_BIT: u64 = 1 << 63;

/// Counts one use of an altmount compatibility route, unless that route is retiring or
/// retired. Returns whether the use was admitted; the caller then answers as if the route
/// did not exist.
#[must_use]
pub fn admit_altmount_use(counter: &AtomicU64) -> bool {
    counter
        .try_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            (v & ALTMOUNT_RETIRED_BIT == 0 && v < ALTMOUNT_RETIRED_BIT - 1).then_some(v + 1)
        })
        .is_ok()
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
            Self::Item(item)
            | Self::Links(Some(item))
            | Self::Link { item, .. }
            | Self::LegacyFile(item) => item.name.clone(),
            Self::PackDir { dirs, .. } => dirs.last().cloned().unwrap_or_default(),
            Self::LegacyDir(name) | Self::PackLink { name, .. } => name.clone(),
            Self::Shard(prefix) if prefix.is_empty() => ".ids".to_owned(),
            Self::Shard(prefix) => prefix[prefix.len() - 1..].to_owned(),
            Self::IdFile(item) => item.id.to_string(),
            Self::Nzbs => "nzbs".to_owned(),
            Self::NzbCategory(category) => category.clone(),
            Self::Nzb(entry) => entry.file_name.clone(),
            Self::Links(None) => "completed-symlinks".to_owned(),
            Self::Subtitle(sub) => sub.name.clone(),
            Self::External(external) => external.name.clone(),
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Item(item) | Self::Links(Some(item)) if item.kind == ItemKind::Directory => {
                Kind::Dir
            }
            Self::External(external) if external.dir => Kind::Dir,
            Self::Root
            | Self::Shard(_)
            | Self::Nzbs
            | Self::NzbCategory(_)
            | Self::Links(_)
            | Self::PackDir { .. }
            | Self::LegacyDir(_) => Kind::Dir,
            Self::Link { .. } | Self::PackLink { .. } => Kind::Symlink,
            Self::Readme
            | Self::Item(_)
            | Self::IdFile(_)
            | Self::Nzb(_)
            | Self::Subtitle(_)
            | Self::External(_)
            | Self::LegacyFile(_) => Kind::File,
        }
    }

    /// Bytes a read returns; a link's size is its target's length.
    pub fn size(&self) -> u64 {
        self.size_opt().unwrap_or(0)
    }

    /// Bytes a read returns, when known; `None` for a virtual subtitle file that is not
    /// extracted yet (#473).
    #[must_use]
    pub fn size_opt(&self) -> Option<u64> {
        match self {
            Self::Readme => Some(README.len() as u64),
            Self::Item(item) | Self::IdFile(item) | Self::LegacyFile(item) => {
                Some(item.size.unwrap_or(0))
            }
            Self::Nzb(entry) => Some(entry.nzb_size),
            Self::Link { target, .. } | Self::PackLink { target, .. } => Some(target.len() as u64),
            Self::Subtitle(sub) => sub.size,
            Self::External(external) => Some(external.size),
            _ => Some(0),
        }
    }

    /// Unix milliseconds, whole seconds; entries without a date of their own get a fixed one.
    pub fn modified(&self) -> i64 {
        let at = match self {
            Self::Item(item)
            | Self::IdFile(item)
            | Self::LegacyFile(item)
            | Self::Links(Some(item))
            | Self::Link { item, .. }
            | Self::PackDir { job: item, .. }
            | Self::PackLink { item, .. } => item.created_at,
            Self::Nzb(entry) => entry.created_at,
            Self::Subtitle(sub) => sub.parent.created_at,
            Self::External(external) => external.modified,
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
    /// Limits of access links (#1383), for reads served under one; set once at startup.
    link_meter: std::sync::OnceLock<Arc<infinidysk_core::link::LinkMeter>>,
    db: Db,
    client: Arc<Client>,
    budget: RwLock<Budget>,
    cache: Option<Arc<Cache>>,
    report: Option<FaultReport>,
    fences: fence::Fences,
    /// Whether a repair worker may publish while files are open; set before serving.
    publisher: bool,
    /// Bytes each reader keeps in flight ahead of its position and its growth policy.
    read_ahead: RwLock<ReadAhead>,
    /// Read-ahead PAR2 repair window in seconds for files opened from now on; 0 disables.
    read_ahead_repair: AtomicU32,
    read_ahead_hedges: AtomicU32,
    /// Connections one open file may use at once; 0 is unlimited (#569).
    max_connections_per_stream: AtomicU32,
    /// Damage caps for gap-tolerant media; off, every file stops at its 3rd fill in a row.
    gap_tolerance: AtomicBool,
    /// Whether embedded subtitle tracks are exposed as virtual sibling files (`library.subtitles`).
    subtitles: AtomicBool,
    /// Whether a season pack's files also show as `<series>/Season NN/<series> SxxEyy` under
    /// `/completed-symlinks` (`imports.season_pack_split`).
    season_pack_split: AtomicBool,
    /// Extracted subtitle tracks, shared by every reader and persisted when configured
    /// (#473).
    subs_cache: Arc<subs::Subtitles>,
    /// Holes of recently read files, shared by all their readers.
    gaps: GapEntries,
    /// Read-ahead progress shared by consecutive HTTP ranges, bounded and short-lived.
    paces: pace::Paces,
    /// Posted geometry provider quorums measured, keyed by a file's content hash, so an
    /// ephemeral adhoc reader starts healed (#358, #360).
    geometry: Arc<GeometryCache>,
    /// `OpenSubtitles` hashes of files whose geometry is measured, by content hash (#942).
    subtitle_hashes: Arc<SubtitleHashes>,
    /// Mid-stream release failover (#61): per open item, the inbox a swap target arrives on.
    failovers: Mutex<HashMap<ItemId, live::FailoverSlot>>,
    /// Releases a direct-play failover swaps open adhoc streams to, held in memory (#660).
    swap_targets: live::AdhocSwaps,
    /// Where the tree is mounted for the apps that follow links; link targets start here.
    mount_dir: String,
    sessions: Arc<Sessions>,
    /// Decoded metadata by blob and [`Db::blob_epoch`], so reopening a file skips
    /// fetching and decoding it.
    metas: Metas,
    deleted: Arc<hide::Deleted>,
    /// Deletes a download for a client; set only while the `client-delete` experiment is on.
    remover: OnceLock<Remover>,
    /// The `lookup`-only fallback for a migrated install's `legacy_paths`; `None` once retired.
    legacy_paths: RwLock<Option<Arc<LegacyPaths>>>,
    /// The external SABnzbd's completed folder served under `/forwarded` (#571).
    external: RwLock<Option<std::path::PathBuf>>,
}

/// State of the fallback for a migrated install's `legacy_paths`.
struct LegacyPaths {
    /// Files resolved through the fallback; the retirement condition reads it.
    uses: Arc<AtomicU64>,
    /// Every folder on the way to a legacy file, with the [`Db::legacy_epoch`] it was built at.
    dirs: Mutex<Option<(u64, Arc<HashSet<String>>)>>,
    /// Serializes rebuilding `dirs`.
    refresh: tokio::sync::Mutex<()>,
}

impl LegacyPaths {
    /// The folders as of `epoch`, if the cache holds exactly that state.
    fn cached_dirs(&self, epoch: u64) -> Option<Arc<HashSet<String>>> {
        let cached = self.dirs.lock().unwrap_or_else(PoisonError::into_inner);
        cached
            .as_ref()
            .filter(|(cached_epoch, _)| *cached_epoch == epoch)
            .map(|(_, dirs)| Arc::clone(dirs))
    }
}

/// A path part no lookup may resolve: a relative step, or a NUL byte that no file name holds.
fn is_unsafe_part(part: &str) -> bool {
    part == "." || part == ".." || part.contains('\0')
}

/// Deletes a download a client asked to delete, after [`Vfs::remove`]'s own checks: the
/// item, whether a folder delete is recursive (`WebDAV`: true, FUSE `rmdir`: false), the
/// delivery path, and the client (user agent/address or process/ids).
pub type Remover = Box<
    dyn Fn(
            Item,
            bool,
            Delivery,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<Removal, Error>> + Send>>
        + Send
        + Sync,
>;

/// What [`Vfs::remove`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    Removed,
    NotFound,
    /// Client deletes are off: the tree is read-only.
    ReadOnly,
    /// Deleting this item is not allowed; the reason is for the log.
    Refused(&'static str),
    /// A non-recursive delete (`rmdir`) targeted a folder that still holds entries.
    NotEmpty,
    /// Which categories the Arrs use is not known yet; try again later.
    NotReady,
    /// A reader has the item, or a file below it, open.
    Busy,
}

/// Default decoded-metadata cache; `performance.meta_cache_mb` overrides it per preset.
const META_CACHE_BYTES: u64 = 64_000_000;
/// Default healed-geometry cache TTL; `play.geometry-cache-ttl-seconds` overrides it.
const DEFAULT_GEOMETRY_TTL: std::time::Duration = std::time::Duration::from_secs(3600);
/// Fixed overhead per cached `FileMeta` entry (`Arc`, struct headers, cache node).
const META_BASE_BYTES: u64 = 256;
/// Allocator header and alignment overhead per non-empty heap-allocated string or vector.
const HEAP_ALLOC_OVERHEAD: u64 = 16;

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
        meta_weight(meta)
    }
}

/// Deterministic heap-byte estimate for a decoded [`FileMeta`].
fn meta_weight(meta: &FileMeta) -> u64 {
    let body = match meta {
        FileMeta::Nzb(f) => {
            segments_weight(&f.segments).saturating_add(proof_weight(f.proof.as_ref()))
        }
        FileMeta::Multipart(f) => parts_weight(&f.parts),
        FileMeta::Archive(f) => parts_weight(&f.parts),
        FileMeta::Sliced(f) => {
            let slices = (f.slices.len() as u64).saturating_mul(size_of::<Slice>() as u64);
            let parts = f
                .slices
                .iter()
                .fold(0_u64, |acc, s| acc.saturating_add(parts_weight(&s.parts)));
            slices.saturating_add(parts)
        }
    };
    META_BASE_BYTES.saturating_add(body)
}

fn parts_weight(parts: &[FilePart]) -> u64 {
    let base = (parts.len() as u64).saturating_mul(size_of::<FilePart>() as u64);
    parts.iter().fold(base, |acc, part| {
        acc.saturating_add(segments_weight(&part.segments))
            .saturating_add(proof_weight(part.proof.as_ref()))
    })
}

fn segments_weight(segments: &Segments) -> u64 {
    let items_base = (segments.items.len() as u64).saturating_mul(size_of::<Segment>() as u64);
    let damage = (segments
        .missing
        .len()
        .saturating_add(segments.corrupt.len()) as u64)
        .saturating_mul(size_of::<u32>() as u64);
    segments
        .items
        .iter()
        .fold(items_base.saturating_add(damage), |acc, seg| {
            let id = string_weight(&seg.id);
            let fallbacks = if seg.fallbacks.is_empty() {
                0
            } else {
                let vec_bytes = (seg.fallbacks.len() as u64)
                    .saturating_mul(size_of::<String>() as u64)
                    .saturating_add(HEAP_ALLOC_OVERHEAD);
                seg.fallbacks
                    .iter()
                    .fold(vec_bytes, |sum, fb| sum.saturating_add(string_weight(fb)))
            };
            acc.saturating_add(id).saturating_add(fallbacks)
        })
}

fn string_weight(s: &str) -> u64 {
    if s.is_empty() {
        0
    } else {
        (s.len() as u64).saturating_add(HEAP_ALLOC_OVERHEAD)
    }
}

fn proof_weight(proof: Option<&Par2Proof>) -> u64 {
    let Some(p) = proof else {
        return 0;
    };
    let md5 = (p.slice_md5.len() as u64).saturating_mul(size_of::<[u8; 16]>() as u64);
    let crc = (p.slice_crc32.len() as u64).saturating_mul(size_of::<u32>() as u64);
    let vec_overhead = if p.slice_md5.is_empty() && p.slice_crc32.is_empty() {
        0
    } else {
        HEAP_ALLOC_OVERHEAD * 2
    };
    md5.saturating_add(crc).saturating_add(vec_overhead)
}

/// Decoded file-metadata cache occupancy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetaCacheStats {
    /// Estimated decoded metadata bytes currently cached.
    pub bytes: u64,
    /// Maximum estimated metadata bytes the cache will hold.
    pub capacity: u64,
    /// Number of cached metadata entries.
    pub items: u64,
}

impl Vfs {
    /// Names the meter of the access links; the first call wins.
    pub fn set_link_meter(&self, meter: Arc<infinidysk_core::link::LinkMeter>) {
        let _ = self.link_meter.set(meter);
    }

    #[must_use]
    pub fn link_meter(&self) -> Option<&Arc<infinidysk_core::link::LinkMeter>> {
        self.link_meter.get()
    }

    fn paced_read_ahead(&self, origin: &Origin) -> Option<pace::PaceOptions> {
        pace::PaceOptions::for_delivery(&self.paces, origin)
    }

    /// Readers fetch up to `read_ahead` bytes ahead and share `budget`.
    pub fn new(
        db: Db,
        client: Arc<Client>,
        budget: Budget,
        read_ahead: u64,
        mount_dir: &str,
    ) -> Self {
        Self {
            link_meter: std::sync::OnceLock::new(),
            db,
            client,
            budget: RwLock::new(budget),
            cache: None,
            report: None,
            fences: fence::Fences::default(),
            publisher: false,
            read_ahead: RwLock::new(ReadAhead::Fixed(read_ahead)),
            read_ahead_repair: AtomicU32::new(0),
            read_ahead_hedges: AtomicU32::new(infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES),
            max_connections_per_stream: AtomicU32::new(0),
            gap_tolerance: AtomicBool::new(true),
            subtitles: AtomicBool::new(true),
            season_pack_split: AtomicBool::new(true),
            subs_cache: subs::Subtitles::disabled(),
            gaps: Arc::default(),
            paces: pace::Paces::default(),
            geometry: Arc::new(GeometryCache::new(DEFAULT_GEOMETRY_TTL)),
            subtitle_hashes: Arc::default(),
            failovers: Mutex::new(HashMap::new()),
            swap_targets: Arc::default(),
            mount_dir: mount_dir.trim_end_matches('/').to_owned(),
            sessions: Arc::default(),
            metas: metas(META_CACHE_BYTES),
            deleted: Arc::default(),
            remover: OnceLock::new(),
            legacy_paths: RwLock::new(None),
            external: RwLock::new(None),
        }
    }

    /// Turns the `lookup`-only fallback for a migrated install's `legacy_paths` on, or off
    /// with `None`. Each file it resolves adds one to `uses`.
    pub fn set_legacy_paths(&self, uses: Option<Arc<AtomicU64>>) {
        let state = uses.map(|uses| {
            Arc::new(LegacyPaths {
                uses,
                dirs: Mutex::new(None),
                refresh: tokio::sync::Mutex::new(()),
            })
        });
        *self
            .legacy_paths
            .write()
            .unwrap_or_else(PoisonError::into_inner) = state;
    }

    /// Whether the fallback for a migrated install's `legacy_paths` is on.
    #[must_use]
    pub fn legacy_paths_enabled(&self) -> bool {
        self.legacy_paths
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// The use counter of the `legacy_paths` fallback, while it is on.
    #[must_use]
    pub fn legacy_paths_uses(&self) -> Option<Arc<AtomicU64>> {
        self.legacy_paths
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|legacy| Arc::clone(&legacy.uses))
    }

    /// Lets clients delete downloads through [`Self::remove`]. Only the first call has an
    /// effect.
    pub fn set_remover(&self, remover: Remover) {
        // A second remover is ignored; startup sets one at most.
        let _ = self.remover.set(remover);
    }

    /// Whether a remover is installed (`client-delete` experiment is on).
    #[must_use]
    pub fn can_remove(&self) -> bool {
        self.remover.get().is_some()
    }

    /// Deletes `node` for a client (`WebDAV` `DELETE` or FUSE `unlink`/`rmdir`): a download's
    /// folder or a file in it while nobody reads it. With `recursive = true`, a folder delete
    /// takes everything below it; with `recursive = false`, a non-empty folder answers
    /// [`Removal::NotEmpty`]. The remover decides the rest.
    pub async fn remove(
        &self,
        node: &Node,
        recursive: bool,
        delivery: Delivery,
        client: &str,
    ) -> Result<Removal, Error> {
        let Some(remover) = self.remover.get() else {
            return Ok(Removal::ReadOnly);
        };
        let Node::Item(item) = node else {
            return Ok(Removal::Refused(
                "only downloads under /content can be deleted",
            ));
        };
        // `/content/<category>/<job>/…`: `/content` and its categories stay.
        if item.path.split('/').filter(|p| !p.is_empty()).count() < 3 {
            return Ok(Removal::Refused("categories cannot be deleted"));
        }
        if self
            .sessions
            .open()
            .iter()
            .any(|s| is_at_or_below(&s.path, &item.path))
        {
            return Ok(Removal::Busy);
        }
        remover(item.clone(), recursive, delivery, client.to_owned()).await
    }

    /// Persists extracted subtitle tracks under `cache_dir`, so a repeat read is served
    /// from disk with a known size instead of re-demuxing the parent (#473).
    #[must_use]
    pub fn with_subtitle_cache(mut self, cache_dir: &std::path::Path) -> Self {
        self.subs_cache = subs::Subtitles::new(cache_dir);
        self
    }

    /// Extractions started since the process began, for the tests that prove one track is
    /// extracted once (#473).
    #[must_use]
    pub fn subtitle_extractions(&self) -> u64 {
        self.subs_cache.started()
    }

    /// Rebuilds the decoded-metadata cache with `bytes` of capacity, dropping what it
    /// held; readers already open keep their own copy.
    #[must_use]
    pub fn with_meta_cache(mut self, bytes: u64) -> Self {
        self.metas = metas(bytes);
        self
    }

    /// Read-ahead races for files opened from now on, as
    /// [`set_read_ahead_hedges`](Self::set_read_ahead_hedges).
    #[must_use]
    pub fn with_read_ahead_hedges(self, segments: u32) -> Self {
        self.set_read_ahead_hedges(segments);
        self
    }

    /// The NNTP client every reader fetches through.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Loads the deleted completed links a previous run stored, so a restart keeps them
    /// hidden until their job's history row goes.
    pub async fn restore_deleted(&self) {
        hide::restore(&self.deleted, &self.db).await;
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

    /// Check known refresh conflicts before starting provider reads. The
    /// final publication check also covers newly discovered shared articles.
    pub fn repair_publication_busy(&self, nzb: BlobId) -> bool {
        self.fences.refresh_busy(nzb)
    }

    /// Keep active refreshes visible outside the recent results window.
    pub fn repair_refreshes(&self) -> Vec<BlobId> {
        self.fences.refreshes()
    }

    /// A repair still waiting for the kernel to discard old pages.
    pub fn repair_refresh_pending(&self, nzb: BlobId) -> bool {
        self.fences.refreshing(nzb)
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

    /// Read-ahead for files opened from now on. Keeps the window fixed.
    pub fn set_read_ahead(&self, bytes: u64) {
        self.set_read_ahead_policy(ReadAhead::Fixed(bytes));
    }

    /// Read-ahead size and growth policy for files opened from now on.
    pub fn set_read_ahead_policy(&self, read_ahead: ReadAhead) {
        *self
            .read_ahead
            .write()
            .unwrap_or_else(PoisonError::into_inner) = read_ahead;
    }

    /// One complete read-ahead policy, so an update cannot mix with an open.
    fn read_ahead_policy(&self) -> ReadAhead {
        *self
            .read_ahead
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the hook [`Sessions`] fires when an external read is worth persisting again.
    pub fn set_read_hook(&self, hook: ReadHook) {
        self.sessions.set_read_hook(hook);
    }

    /// The inbox an open item's reader listens on for a mid-stream release swap (#61).
    /// Dead inboxes (their reader closed) are dropped here.
    pub fn failover_inbox(&self, item: ItemId) -> FailoverTap {
        let mut failovers = self
            .failovers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        failovers.retain(|_, slot| slot.tx.receiver_count() > 0);
        let slot = failovers
            .entry(item)
            .or_insert_with(live::FailoverSlot::new);
        let tap = FailoverTap {
            rx: slot.tx.subscribe(),
            position: Arc::clone(&slot.position),
        };
        drop(failovers);
        tap
    }

    /// The byte the reader of `item` stands at: where its next read starts. `None` when
    /// nobody opened `item` for a mid-stream swap. A failover reads it to map the position
    /// onto the release it swaps to (#742).
    pub fn read_position(&self, item: ItemId) -> Option<u64> {
        self.failovers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&item)
            .map(|slot| slot.position.load(Ordering::Relaxed))
    }

    /// Swaps the open readers of `from` to `to` mid-stream; `false` when nobody reads `from`.
    pub fn failover_to(&self, from: ItemId, to: ItemId) -> bool {
        let tx = {
            let failovers = self
                .failovers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            failovers.get(&from).map(|slot| slot.tx.clone())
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

    /// Read-ahead races for files opened from now on: segments ahead of the reader whose
    /// stalled provider reply is raced by a duplicate request. `0` turns them off.
    pub fn set_read_ahead_hedges(&self, segments: u32) {
        self.read_ahead_hedges.store(segments, Ordering::Relaxed);
    }

    /// Connections one file opened from now on may use at once, next to the global pool
    /// (`play.max_connections_per_stream`, #569). `0` is unlimited.
    pub fn set_max_connections_per_stream(&self, limit: u32) {
        self.max_connections_per_stream
            .store(limit, Ordering::Relaxed);
    }

    /// Whether gap-tolerant media may play past damage up to the health caps.
    pub fn set_gap_tolerance(&self, on: bool) {
        self.gap_tolerance.store(on, Ordering::Relaxed);
    }

    /// Whether embedded subtitle tracks are exposed as virtual sibling files.
    pub fn set_subtitles(&self, on: bool) {
        self.subtitles.store(on, Ordering::Relaxed);
    }

    /// Whether virtual subtitle files are served now.
    pub fn subtitles_enabled(&self) -> bool {
        self.subtitles.load(Ordering::Relaxed)
    }

    /// Whether a season pack's files also show under `<series>/Season NN`.
    pub fn set_season_pack_split(&self, on: bool) {
        self.season_pack_split.store(on, Ordering::Relaxed);
    }

    /// Whether the season pack split is served now (`imports.season_pack_split`).
    pub fn season_pack_split(&self) -> bool {
        self.season_pack_split.load(Ordering::Relaxed)
    }

    /// The split of the download `dir` is or sits below, with the job folder it belongs to,
    /// when the setting is on and a file of it carries an episode tag.
    async fn split(&self, dir: &Item, now: Instant) -> Result<Option<(Item, pack::Split)>, Error> {
        if !self.season_pack_split() {
            return Ok(None);
        }
        let job = self.job_of(dir).await?;
        if self.deleted.hides(&job.path, now) {
            return Ok(None);
        }
        let split = pack::Split::of(&self.db, &job, |item| !self.deleted.hides(&item.path, now));
        Ok(split.await?.map(|split| (job, split)))
    }

    /// The download folder `dir` is or sits below.
    async fn job_of(&self, dir: &Item) -> Result<Item, Error> {
        let parts: Vec<&str> = dir.path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() <= 3 {
            return Ok(dir.clone());
        }
        let path: String = parts[..3].iter().fold(String::new(), |mut path, part| {
            path.push('/');
            path.push_str(part);
            path
        });
        Ok(self
            .db
            .item_by_path(&path)
            .await?
            .filter(visible)
            .unwrap_or_else(|| dir.clone()))
    }

    /// Where `item` shows under `/completed-symlinks`, with the season pack split applied:
    /// the mount path an app reads it at.
    pub async fn link_path(&self, item: &Item) -> Result<String, Error> {
        let below: Vec<&str> = item
            .path
            .strip_prefix("/content/")
            .unwrap_or(&item.path)
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let derived = if self.season_pack_split() && below.len() > 2 {
            let job = self.job_of(item).await?;
            pack::Split::of(&self.db, &job, |_| true)
                .await?
                .as_ref()
                .and_then(|split| split.placement_of(item.id))
                .map(|placement| (placement.dirs.clone(), pack::shown(placement, &item.name)))
        } else {
            None
        };
        Ok(match derived {
            Some(([series, season], name)) if below.len() > 1 => format!(
                "{}/completed-symlinks/{}/{}/{series}/{season}/{name}",
                self.mount_dir, below[0], below[1]
            ),
            _ => format!("{}/completed-symlinks/{}", self.mount_dir, below.join("/")),
        })
    }

    /// The `OpenSubtitles` hashes computed so far, keyed by file content hash (#942).
    pub fn subtitle_hashes(&self) -> &Arc<SubtitleHashes> {
        &self.subtitle_hashes
    }

    /// Computes and stores the `OpenSubtitles` hash of a plain NZB file whose posted geometry
    /// is measured (#942): the first and the last [`HASH_WINDOW`] bytes are read through an
    /// unstored reader, so nothing shows up as a playback. Returns the hash; `None` when
    /// the geometry of `geometry_key` is not measured for this run of segments, the file is
    /// under 128 KiB, a read failed or a segment had to be filled. Costs two segment reads:
    /// call it for releases that are warmed, never while a stream list is built.
    pub async fn warm_subtitle_hash(
        &self,
        meta: &Arc<FileMeta>,
        name: &str,
        geometry_key: &str,
    ) -> Option<String> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let FileMeta::Nzb(file) = &**meta else {
            return None;
        };
        let healed = self.geometry.get(geometry_key)?;
        if healed.segments != file.segments.items.len() || healed.file_size < subhash::MIN_FILE {
            return None;
        }
        if let Some(hash) = self.subtitle_hashes.get(geometry_key, healed.file_size) {
            return Some(hash);
        }
        let filled = Arc::new(AtomicBool::new(false));
        let observer: Report = {
            let filled = Arc::clone(&filled);
            Arc::new(move |_, _| filled.store(true, Ordering::Relaxed))
        };
        let mut reader = self
            .open_unstored(meta, name, Some(geometry_key), Some(observer))
            .ok()?;
        let (mut head, mut tail) = (vec![0u8; HASH_WINDOW], vec![0u8; HASH_WINDOW]);
        reader.read_exact(&mut head).await.ok()?;
        let tail_at = healed.file_size.checked_sub(HASH_WINDOW as u64)?;
        reader.seek(std::io::SeekFrom::Start(tail_at)).await.ok()?;
        reader.read_exact(&mut tail).await.ok()?;
        if filled.load(Ordering::Relaxed) {
            return None;
        }
        let hash = opensubtitles_hash(healed.file_size, &head, &tail)?;
        self.subtitle_hashes
            .store(geometry_key, healed.file_size, hash.clone());
        Some(hash)
    }

    /// The cache of posted geometry provider quorums measured, keyed by file content hash.
    pub fn geometry(&self) -> &Arc<GeometryCache> {
        &self.geometry
    }

    /// How long a measured geometry stays cached for (`play.geometry-cache-ttl-seconds`).
    pub fn set_geometry_ttl(&self, ttl: std::time::Duration) {
        self.geometry.set_ttl(ttl);
    }

    /// Reuse the importer's decoded metadata for a newly inserted blob (generation
    /// zero). A write since publication makes the old epoch unreachable by opens.
    pub fn cache_import(&self, id: BlobId, epoch: u64, meta: FileMeta) {
        if epoch == self.db.blob_epoch() {
            self.metas.insert((id, epoch), (0, Arc::new(meta)));
        }
    }

    /// Decoded file-metadata cache occupancy.
    #[must_use]
    pub fn meta_cache_stats(&self) -> MetaCacheStats {
        MetaCacheStats {
            bytes: self.metas.weight(),
            capacity: self.metas.capacity(),
            items: self.metas.len() as u64,
        }
    }

    /// Decoded bytes all readers may hold together.
    pub fn budget(&self) -> Budget {
        self.budget
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Resizes the shared read-ahead budget; readers already open keep their own copy.
    pub fn set_budget(&self, bytes: usize) {
        *self.budget.write().unwrap_or_else(PoisonError::into_inner) = Budget::new(bytes);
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
        if parts.iter().any(|p| is_unsafe_part(p)) {
            return Ok(None);
        }
        let Some((top, rest)) = parts.split_first() else {
            return Ok(Some(Node::Root));
        };
        match *top {
            // Native roots win: nothing below `README` may fall through to a legacy path.
            "README" => Ok(rest.is_empty().then_some(Node::Readme)),
            "content" => match self.db.item_by_path(&content_path(rest)).await? {
                Some(item) if visible(&item) => Ok(Some(Node::Item(item))),
                _ => self.lookup_subtitle(rest).await,
            },
            ".ids" => self.lookup_id(rest).await,
            "nzbs" => self.lookup_nzb(rest).await,
            "completed-symlinks" => self.lookup_link(rest).await,
            "forwarded" if self.external_enabled() => self.lookup_external(rest).await,
            _ => self.lookup_legacy(&parts).await,
        }
    }

    /// Resolves a migrated install's file for the `/api/files/stream` endpoint. It does not
    /// need [`Self::set_legacy_paths`], and it does not count as a symlink use.
    pub async fn lookup_legacy_stream(&self, path: &str) -> Result<Option<Node>, Error> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() || parts.iter().any(|p| is_unsafe_part(p)) {
            return Ok(None);
        }
        Ok(self
            .legacy_file_item(&parts.join("/"))
            .await?
            .map(Node::LegacyFile))
    }

    /// The flagged fallback for paths no native root owns: a file of `legacy_paths`, or a
    /// synthetic folder on the way to one. Only `lookup` finds them; listings never show them.
    async fn lookup_legacy(&self, parts: &[&str]) -> Result<Option<Node>, Error> {
        let Some(legacy) = self
            .legacy_paths
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return Ok(None);
        };
        let Some(&name) = parts.last() else {
            return Ok(None);
        };
        let vpath = parts.join("/");
        if let Some(item) = self.legacy_file_item(&vpath).await? {
            if !admit_altmount_use(&legacy.uses) {
                return Ok(None);
            }
            return Ok(Some(Node::LegacyFile(item)));
        }
        if self.legacy_dir_exists(&legacy, &vpath).await? {
            if legacy.uses.load(Ordering::Acquire) & ALTMOUNT_RETIRED_BIT != 0 {
                return Ok(None);
            }
            return Ok(Some(Node::LegacyDir(name.to_owned())));
        }
        Ok(None)
    }

    async fn legacy_file_item(&self, vpath: &str) -> Result<Option<Item>, Error> {
        let Some(id) = self.db.legacy_path(vpath).await? else {
            return Ok(None);
        };
        Ok(self
            .db
            .item(id)
            .await?
            .filter(|item| item.kind != ItemKind::Directory && visible(item)))
    }

    /// Whether `vpath` is a folder on the way to a legacy file. The folders come from every
    /// recorded path and are rebuilt only when [`Db::legacy_epoch`] moved, so a lookup is a
    /// set probe.
    async fn legacy_dir_exists(&self, legacy: &LegacyPaths, vpath: &str) -> Result<bool, Error> {
        if let Some(dirs) = legacy.cached_dirs(self.db.legacy_epoch()) {
            return Ok(dirs.contains(vpath));
        }
        // One rebuild at a time; whoever waited finds it done.
        let _refresh = legacy.refresh.lock().await;
        let epoch = self.db.legacy_epoch();
        if let Some(dirs) = legacy.cached_dirs(epoch) {
            return Ok(dirs.contains(vpath));
        }
        let mut dirs = HashSet::new();
        for path in self.db.legacy_paths().await? {
            let mut current = path.as_str();
            while let Some((parent, _)) = current.rsplit_once('/') {
                if parent.is_empty() || !dirs.insert(parent.to_owned()) {
                    break;
                }
                current = parent;
            }
        }
        let found = dirs.contains(vpath);
        // `epoch` was read before the query: a change in between leaves the entry stale
        // for the next lookup, which then rebuilds it.
        *legacy.dirs.lock().unwrap_or_else(PoisonError::into_inner) = Some((epoch, Arc::new(dirs)));
        Ok(found)
    }

    /// Resolves a virtual subtitle name under `/content/…`: `<stem>.<lang>[.forced][.sdh].<ext>`
    /// next to a video whose analysis lists a matching subtitle stream.
    async fn lookup_subtitle(&self, rest: &[&str]) -> Result<Option<Node>, Error> {
        if !self.subtitles_enabled() || rest.len() < 2 {
            return Ok(None);
        }
        let (parents, name) = rest.split_at(rest.len() - 1);
        let dir_path = content_path(parents);
        let Some(dir) = self
            .db
            .item_by_path(&dir_path)
            .await?
            .filter(|i| i.kind == ItemKind::Directory && visible(i))
        else {
            return Ok(None);
        };
        let name = name[0];
        for child in self
            .db
            .children(dir.id)
            .await?
            .into_iter()
            .filter(|i| visible(i) && i.kind != ItemKind::Directory)
        {
            let Some(sub) = self.subtitle_node(&child, &dir_path, name).await? else {
                continue;
            };
            return Ok(Some(Node::Subtitle(sub)));
        }
        Ok(None)
    }

    /// The virtual subtitle `name` of video item `parent`, when its analysis lists a
    /// subtitle stream the name addresses.
    async fn subtitle_node(
        &self,
        parent: &Item,
        dir: &str,
        name: &str,
    ) -> Result<Option<SubtitleFile>, Error> {
        if !infinidysk_core::media::is_analyzable(&parent.name)
            || parent.meta_blob.is_none()
            || !name.starts_with(&format!("{}.", infinidysk_core::subs::stem(&parent.name)))
        {
            return Ok(None);
        }
        let probe = self.db.media_probe(parent.id).await?;
        let Some(info) = probe.info.as_deref() else {
            return Ok(None);
        };
        for stream in infinidysk_db::subs::subtitle_streams(info) {
            let Some(ext) = infinidysk_core::subs::codec_ext(&stream.codec) else {
                continue;
            };
            let candidate = infinidysk_core::subs::virtual_name(
                infinidysk_core::subs::stem(&parent.name),
                &stream,
                ext,
            );
            if candidate == name {
                return Ok(Some(self.sized(SubtitleFile {
                    parent: parent.clone(),
                    dir: dir.to_owned(),
                    ordinal: stream.ordinal,
                    lang: infinidysk_core::subs::lang2(stream.language.as_deref().unwrap_or("und")),
                    ext,
                    name: candidate,
                    size: None,
                })));
            }
        }
        Ok(None)
    }

    /// Virtual subtitle nodes of a directory's video files, appended to its real children.
    async fn subtitle_nodes(&self, dir: &str, children: &[Item]) -> Result<Vec<Node>, Error> {
        if !self.subtitles_enabled() {
            return Ok(Vec::new());
        }
        let videos: Vec<&Item> = children
            .iter()
            .filter(|i| {
                i.kind != ItemKind::Directory
                    && visible(i)
                    && infinidysk_core::media::is_analyzable(&i.name)
                    && i.meta_blob.is_some()
            })
            .collect();
        if videos.is_empty() {
            return Ok(Vec::new());
        }
        let probes = self
            .db
            .media_probes(&videos.iter().map(|i| i.id).collect::<Vec<_>>())
            .await?;
        let taken: std::collections::HashSet<&str> =
            children.iter().map(|i| i.name.as_str()).collect();
        let mut out = Vec::new();
        for video in videos {
            let Some(info) = probes.get(&video.id).and_then(|p| p.info.as_deref()) else {
                continue;
            };
            for stream in infinidysk_db::subs::subtitle_streams(info) {
                let Some(ext) = infinidysk_core::subs::codec_ext(&stream.codec) else {
                    continue;
                };
                let name = infinidysk_core::subs::virtual_name(
                    infinidysk_core::subs::stem(&video.name),
                    &stream,
                    ext,
                );
                // A real sidecar file with the same name wins.
                if taken.contains(name.as_str()) {
                    continue;
                }
                out.push(Node::Subtitle(self.sized(SubtitleFile {
                    parent: video.clone(),
                    dir: dir.to_owned(),
                    ordinal: stream.ordinal,
                    lang: infinidysk_core::subs::lang2(stream.language.as_deref().unwrap_or("und")),
                    ext,
                    name,
                    size: None,
                })));
            }
        }
        Ok(out)
    }

    /// `sub` with the size of its cached extraction, when a previous read stored it.
    fn sized(&self, mut sub: SubtitleFile) -> SubtitleFile {
        sub.size = self.subs_cache.size(&subs::Key::of(&sub));
        sub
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
            if self.deleted.hides(&content_path(&rest[..n]), now) {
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
            return self.lookup_split(rest, now).await;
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

    /// The node a season pack's split shows at `rest`, when it makes one there.
    async fn lookup_split(&self, rest: &[&str], now: Instant) -> Result<Option<Node>, Error> {
        if !self.season_pack_split() || !(3..=5).contains(&rest.len()) {
            return Ok(None);
        }
        let Some(job) = self
            .db
            .item_by_path(&content_path(&rest[..2]))
            .await?
            .filter(visible)
        else {
            return Ok(None);
        };
        if job.kind != ItemKind::Directory || !self.db.is_completed_dir(job.id).await? {
            return Ok(None);
        }
        let Some((_, split)) = self.split(&job, now).await? else {
            return Ok(None);
        };
        let Some((name, parent)) = rest.split_last() else {
            return Ok(None);
        };
        let parent: Vec<String> = parent[2..].iter().map(|part| (*part).to_owned()).collect();
        let Some(shown) = split
            .children(&parent)
            .into_iter()
            .find(|child| child.name() == *name)
        else {
            return Ok(None);
        };
        Ok(Some(match shown {
            pack::Child::Dir(found) => Node::PackDir {
                dirs: [parent, vec![found]].concat(),
                job,
            },
            pack::Child::File(file) => Node::PackLink {
                item: file.item.clone(),
                target: self.id_link(file.item.id),
                name: file.name(),
            },
        }))
    }

    /// Accepts an app deleting a download's links or folders under
    /// `/completed-symlinks/<category>/` after it imported them: hides `node` until the
    /// download's history row goes. `false` for anything else, which stays read-only.
    pub async fn delete_link(&self, node: &Node) -> bool {
        let (Node::Links(Some(item)) | Node::Link { item, .. } | Node::PackLink { item, .. }) =
            node
        else {
            return false;
        };
        if item.parent == Some(ItemId::CONTENT) {
            return false;
        }
        // Without the job the entry still hides, while it is asked for.
        let job = match self.db.job_at(hide::job_dir(&item.path)).await {
            Ok(job) => job.map(|(id, _)| id),
            Err(e) => {
                tracing::warn!(
                    reason = %e,
                    "could not look up the download of a deleted completed link; \
                     it shows again once apps stop asking for it"
                );
                None
            }
        };
        hide::hide(&self.deleted, &self.db, &item.path, job).await;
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
                let mut root = vec![
                    Node::Shard(String::new()),
                    Node::Readme,
                    Node::Links(None),
                    Node::Item(content),
                    Node::Nzbs,
                ];
                if let Some(top) = self.lookup_external(&[]).await? {
                    root.push(top);
                }
                root
            }
            Node::External(dir) if dir.dir => self.list_external(dir).await?,
            Node::Item(item) if item.kind == ItemKind::Directory => {
                let children: Vec<Item> = self
                    .db
                    .children(item.id)
                    .await?
                    .into_iter()
                    .filter(visible)
                    .collect();
                let mut out: Vec<Node> = children.iter().map(|i| Node::Item(i.clone())).collect();
                out.extend(self.subtitle_nodes(&item.path, &children).await?);
                out
            }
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
                    if !self.deleted.hides(&i.path, now) {
                        out.push(Node::Links(Some(i)));
                    }
                }
                out
            }
            Node::Links(Some(dir)) => {
                let now = Instant::now();
                let split = self.split(dir, now).await?;
                let mut out = Vec::new();
                if let Some((job, split)) = &split {
                    let below = below(&job.path, &dir.path);
                    for child in split.children(&below) {
                        out.push(match child {
                            pack::Child::Dir(name) => Node::PackDir {
                                job: job.clone(),
                                dirs: [below.clone(), vec![name]].concat(),
                            },
                            pack::Child::File(file) => Node::PackLink {
                                item: file.item.clone(),
                                target: self.id_link(file.item.id),
                                name: file.name(),
                            },
                        });
                    }
                }
                for i in self.db.children(dir.id).await? {
                    if !visible(&i) || self.deleted.hides(&i.path, now) {
                        continue;
                    }
                    if let Some((job, split)) = &split {
                        let mut path = below(&job.path, &dir.path);
                        path.push(i.name.clone());
                        if !split.keeps(&path) {
                            continue;
                        }
                    }
                    out.push(match i.kind {
                        ItemKind::Directory => Node::Links(Some(i)),
                        _ => self.link(i),
                    });
                }
                out
            }
            Node::PackDir { job, dirs } => {
                let now = Instant::now();
                let Some((_, split)) = self.split(job, now).await? else {
                    return Ok(Vec::new());
                };
                let mut out = Vec::new();
                for child in split.children(dirs) {
                    out.push(match child {
                        pack::Child::Dir(name) => Node::PackDir {
                            job: job.clone(),
                            dirs: [dirs.clone(), vec![name]].concat(),
                        },
                        pack::Child::File(file) => Node::PackLink {
                            item: file.item.clone(),
                            target: self.id_link(file.item.id),
                            name: file.name(),
                        },
                    });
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
            Node::External(file) => self.open_external(file).await,
            Node::Link { target, .. } | Node::PackLink { target, .. } => {
                memory(target.clone().into_bytes())
            }
            Node::Nzb(entry) => {
                let raw = self
                    .db
                    .blob(entry.nzb_blob)
                    .await?
                    .ok_or(Error::Corrupt("NZB blob is missing"))?;
                memory(blob::decode_nzb(&raw)?)
            }
            // A legacy file opens exactly like a native one: same repair fence and lease.
            Node::Item(item) | Node::IdFile(item) | Node::LegacyFile(item)
                if item.kind != ItemKind::Directory =>
            {
                let Opening {
                    item: current,
                    meta,
                    source,
                    version,
                    _lease,
                } = self.opening(item).await?;
                // Bytes a FUSE reader takes can stay in the kernel page cache after a read
                // fails, so it only gets articles that decoded and matched their CRC.
                let whole_articles = origin.delivery == Delivery::Fuse;
                let paced_read_ahead = self.paced_read_ahead(&origin);
                let Some(session) =
                    self.sessions
                        .start(item.id, item.path.clone(), item.size.unwrap_or(0), origin)
                else {
                    return Err(Error::ShuttingDown);
                };
                let reader = live::Opened {
                    db: self.db.clone(),
                    item: current,
                    client: Arc::clone(&self.client),
                    budget: self.budget(),
                    cache: self.cache.clone(),
                    read_ahead: self.read_ahead_policy(),
                    read_ahead_repair: {
                        let window = self.read_ahead_repair.load(Ordering::Relaxed);
                        (window > 0).then_some(window)
                    },
                    read_ahead_hedges: self.read_ahead_hedges.load(Ordering::Relaxed),
                    max_connections: self.max_connections_per_stream.load(Ordering::Relaxed),
                    trace: session.trace(),
                    report: self.report.clone(),
                    gaps: Some((
                        Arc::clone(&self.gaps),
                        self.gap_tolerance.load(Ordering::Relaxed),
                    )),
                    geometry: None,
                    watch: Some(session.watch()),
                    fences: self.fences.clone(),
                    failover: Some(self.failover_inbox(item.id)),
                    // A library failover swaps to a release held in memory (#1257).
                    swaps: Some(Arc::clone(&self.swap_targets)),
                    bulk: false,
                    whole_articles,
                    paced_read_ahead,
                    observer: None,
                }
                .reader(&meta, source, version)?;
                Ok(Some(Handle::new(reader, Some(session))))
            }
            Node::Subtitle(sub) if self.subtitles_enabled() => {
                self.open_subtitle(sub, origin).await
            }
            _ => Ok(None),
        }
    }

    /// A virtual subtitle file: its cached extraction when a previous read stored it,
    /// otherwise the bytes of the shared extraction as they are demuxed (#473). The
    /// extraction runs on its own task, so a client that stops waiting does not restart
    /// it for the next one.
    async fn open_subtitle(
        &self,
        sub: &SubtitleFile,
        origin: Origin,
    ) -> Result<Option<Handle>, Error> {
        let key = subs::Key::of(sub);
        if let Some(bytes) = self.subs_cache.cached(&key).await {
            return Ok(Some(Handle::new(Reader::Memory(Cursor::new(bytes)), None)));
        }
        let attach = self.subs_cache.attach(&key);
        if attach.leader {
            let Some(extracted) = self.extraction_reader(sub, origin.clone()).await? else {
                attach.extraction.finish(&Err(
                    Error::Corrupt("the parent file is not readable").to_string()
                ));
                self.subs_cache.release(&key);
                return Ok(None);
            };
            let cache = Arc::clone(&self.subs_cache);
            let extraction = Arc::clone(&attach.extraction);
            let path = sub.path();
            tokio::spawn(async move {
                cache.drive(key, extracted, extraction, path).await;
            });
        }
        let Some(session) = self.sessions.start(
            sub.parent.id,
            sub.path(),
            sub.parent.size.unwrap_or(0),
            origin,
        ) else {
            return Err(Error::ShuttingDown);
        };
        let reader = Reader::Shared(Box::new(subs::Subtitles::follower(&attach.extraction)));
        Ok(Some(Handle::new(reader, Some(session))))
    }

    /// The parent's bytes, demuxed down to `sub`'s track, read with bulk priority: an
    /// extraction never competes with a player (#473).
    async fn extraction_reader(
        &self,
        sub: &SubtitleFile,
        origin: Origin,
    ) -> Result<Option<Handle>, Error> {
        let Opening {
            item: current,
            meta,
            source,
            version,
            _lease,
        } = self.opening(&sub.parent).await?;
        let whole_articles = origin.delivery == Delivery::Fuse;
        let Some(session) =
            self.sessions
                .start(current.id, sub.path(), current.size.unwrap_or(0), origin)
        else {
            return Err(Error::ShuttingDown);
        };
        let failover_id = current.id;
        let reader = live::Opened {
            db: self.db.clone(),
            item: current,
            client: Arc::clone(&self.client),
            budget: self.budget(),
            cache: self.cache.clone(),
            read_ahead: self.read_ahead_policy(),
            read_ahead_repair: {
                let window = self.read_ahead_repair.load(Ordering::Relaxed);
                (window > 0).then_some(window)
            },
            read_ahead_hedges: self.read_ahead_hedges.load(Ordering::Relaxed),
            max_connections: self.max_connections_per_stream.load(Ordering::Relaxed),
            trace: session.trace(),
            report: self.report.clone(),
            gaps: Some((
                Arc::clone(&self.gaps),
                self.gap_tolerance.load(Ordering::Relaxed),
            )),
            geometry: None,
            watch: Some(session.watch()),
            fences: self.fences.clone(),
            failover: Some(self.failover_inbox(failover_id)),
            // A library failover swaps to a release held in memory (#1257).
            swaps: Some(Arc::clone(&self.swap_targets)),
            bulk: true,
            whole_articles,
            paced_read_ahead: None,
            observer: None,
        }
        .reader(&meta, source, version)?;
        let reader = Reader::Subtitles(Box::new(reader::SubtitlesReader::new(reader, sub.ordinal)));
        Ok(Some(Handle::new(reader, Some(session))))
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
            budget: self.budget(),
            cache: self.cache.clone(),
            read_ahead: ReadAhead::Fixed(0),
            read_ahead_repair: None,
            read_ahead_hedges: infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            max_connections: 0,
            trace: None,
            report: None,
            gaps: None,
            geometry: None,
            watch: None,
            fences: self.fences.clone(),
            failover: None,
            swaps: None,
            bulk: false,
            whole_articles: false,
            paced_read_ahead: None,
            observer: None,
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

    /// The decoded metadata of a stored file item.
    ///
    /// # Errors
    ///
    /// When the item has no metadata or it cannot be read.
    pub async fn item_meta(&self, item: &Item) -> Result<Arc<FileMeta>, Error> {
        meta_of(&self.db, None, item).await.map(|(_, meta)| meta)
    }

    /// Like [`open_analysis`](Self::open_analysis), but uncached, for a file not stored yet.
    pub fn open_meta(&self, meta: &FileMeta) -> Result<Reader, Error> {
        self.open_meta_with_source(meta, None)
    }

    /// Open an unpublished file with the NZB generation that verified its omitted articles.
    pub fn open_meta_with_source(
        &self,
        meta: &FileMeta,
        source: Option<(BlobId, i64)>,
    ) -> Result<Reader, Error> {
        let budget = self.budget();
        Ok(Reader::new(
            meta,
            source,
            &self.client,
            &budget,
            None,
            0,
            None,
            infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            0,
            None,
            None,
        )?
        .into_strict())
    }

    /// A reader for analysing a file that is not stored, such as the seek index a failover
    /// swap builds for a release nobody plays yet (#947). It reads the way
    /// [`open_adhoc`](Self::open_adhoc) does, with the same posted-geometry cache and key and
    /// the same gap handling, so the bytes at an offset are the bytes the playback serves at
    /// it; but it starts no session, arms no watch, has no failover inbox and takes the
    /// bulk lane, so nothing it reads shows up as a playback. `observer` hears every
    /// zero-filled segment, so the caller can refuse a result built on filler.
    pub fn open_unstored(
        &self,
        meta: &Arc<FileMeta>,
        name: &str,
        geometry_key: Option<&str>,
        observer: Option<Report>,
    ) -> Result<Reader, Error> {
        live::Opened {
            db: self.db.clone(),
            item: adhoc_item(ItemId::new(), meta, name),
            client: Arc::clone(&self.client),
            budget: self.budget(),
            cache: self.cache.clone(),
            read_ahead: ReadAhead::Fixed(0),
            read_ahead_repair: None,
            read_ahead_hedges: infinidysk_stream::DEFAULT_READ_AHEAD_HEDGES,
            max_connections: 0,
            trace: None,
            report: None,
            gaps: Some((
                Arc::clone(&self.gaps),
                self.gap_tolerance.load(Ordering::Relaxed),
            )),
            geometry: geometry_key.map(|key| (Arc::clone(&self.geometry), key.to_owned())),
            watch: None,
            fences: self.fences.clone(),
            failover: None,
            swaps: None,
            bulk: true,
            whole_articles: false,
            paced_read_ahead: None,
            observer,
        }
        .reader(meta, None, None)
    }

    /// Opens a file that is not in the tree — e.g. a play candidate streamed straight from
    /// its NZB — with the full playback options: shared budget and cache, read-ahead, and
    /// a session so live read tracking sees it. `name` only labels traces and gap reports.
    /// `geometry_key`, when given, is the file's content hash: the reader starts with the
    /// posted geometry a provider quorum measured for that file before, and shares its own
    /// measurements back (#358, #360).
    pub fn open_adhoc(
        &self,
        meta: &Arc<FileMeta>,
        name: &str,
        origin: Origin,
        geometry_key: Option<&str>,
        observer: Option<Report>,
    ) -> Result<Handle, Error> {
        let item = adhoc_item(ItemId::new(), meta, name);
        let whole_articles = origin.delivery == Delivery::Fuse;
        let paced_read_ahead = self.paced_read_ahead(&origin);
        let Some(session) =
            self.sessions
                .start_adhoc(item.id, item.path.clone(), item.size.unwrap_or(0), origin)
        else {
            return Err(Error::ShuttingDown);
        };
        // A fresh fence version keeps the reader a `LiveReader` so a mid-stream release
        // failover (#61) can swap it; nothing ever publishes on an adhoc item's fence.
        let item_id = item.id;
        let version = self.fences.get(item_id).version();
        let reader = live::Opened {
            db: self.db.clone(),
            item,
            client: Arc::clone(&self.client),
            budget: self.budget(),
            cache: self.cache.clone(),
            read_ahead: self.read_ahead_policy(),
            read_ahead_repair: {
                let window = self.read_ahead_repair.load(Ordering::Relaxed);
                (window > 0).then_some(window)
            },
            read_ahead_hedges: self.read_ahead_hedges.load(Ordering::Relaxed),
            max_connections: self.max_connections_per_stream.load(Ordering::Relaxed),
            trace: session.trace(),
            report: self.report.clone(),
            gaps: Some((
                Arc::clone(&self.gaps),
                self.gap_tolerance.load(Ordering::Relaxed),
            )),
            geometry: geometry_key.map(|key| (Arc::clone(&self.geometry), key.to_owned())),
            watch: Some(session.watch()),
            fences: self.fences.clone(),
            failover: Some(self.failover_inbox(item_id)),
            swaps: Some(Arc::clone(&self.swap_targets)),
            bulk: false,
            whole_articles,
            paced_read_ahead,
            observer,
        }
        .reader(meta, None, Some(version))?;
        Ok(Handle::new(reader, Some(session)))
    }

    /// Registers a release held in memory as the target of a direct-play failover swap and
    /// returns the id to hand to [`Vfs::failover_to`]: the open adhoc reader swaps to it
    /// without a database item (#660). The target is dropped when the reader takes it;
    /// [`Vfs::drop_adhoc_swap_target`] removes one nobody took.
    #[must_use]
    pub fn adhoc_swap_target(
        &self,
        meta: Arc<FileMeta>,
        name: &str,
        geometry_key: Option<&str>,
    ) -> ItemId {
        let id = ItemId::new();
        let mut targets = self
            .swap_targets
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        targets.retain(|_, target| target.registered.elapsed() < live::SWAP_TARGET_TTL);
        targets.insert(
            id,
            live::AdhocSwap {
                registered: std::time::Instant::now(),
                meta,
                name: name.to_owned(),
                geometry: geometry_key.map(|key| (Arc::clone(&self.geometry), key.to_owned())),
            },
        );
        drop(targets);
        id
    }

    /// Forgets a swap target no reader took.
    pub fn drop_adhoc_swap_target(&self, id: ItemId) {
        self.swap_targets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }
}

/// The in-memory item an adhoc stream (or a swap target of one) reads.
pub(crate) fn adhoc_item(id: ItemId, meta: &FileMeta, name: &str) -> Item {
    let kind = match meta {
        FileMeta::Nzb(_) => ItemKind::NzbFile,
        FileMeta::Multipart(_) | FileMeta::Archive(_) | FileMeta::Sliced(_) => ItemKind::Multipart,
    };
    Item {
        id,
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
        pinned: false,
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

/// The path components of `item` below the folder `parent`.
fn below(parent: &str, item: &str) -> Vec<String> {
    item.strip_prefix(parent)
        .unwrap_or(item)
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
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

/// Whether `path` is `dir` or below it; `/a/b2` is not below `/a/b`.
fn is_at_or_below(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_altmount_use_is_admitted_until_its_route_retires_or_saturates() {
        let counter = AtomicU64::new(0);
        assert!(admit_altmount_use(&counter));
        assert!(admit_altmount_use(&counter));
        assert_eq!(counter.load(Ordering::Relaxed), 2);

        counter.fetch_or(ALTMOUNT_RETIRED_BIT, Ordering::AcqRel);
        assert!(!admit_altmount_use(&counter));
        assert_eq!(counter.load(Ordering::Relaxed), ALTMOUNT_RETIRED_BIT | 2);

        // The count never reaches the retired bit, however many uses pile up.
        let full = AtomicU64::new(ALTMOUNT_RETIRED_BIT - 1);
        assert!(!admit_altmount_use(&full));
        assert_eq!(full.load(Ordering::Relaxed), ALTMOUNT_RETIRED_BIT - 1);
    }

    use super::*;

    #[test]
    fn meta_weight_accounts_for_message_ids_fallbacks_and_par2_hashes() {
        use infinidysk_core::NzbFile;

        let plain = FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: vec![Segment {
                    id: "part1@example.test".to_owned(),
                    size: 750_000,
                    fallbacks: Vec::new(),
                }],
                sizes_trusted: true,
                missing: Vec::new(),
                corrupt: Vec::new(),
            },
            proof: None,
        });
        let with_extras = FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: vec![Segment {
                    id: "part1@example.test".to_owned(),
                    size: 750_000,
                    fallbacks: vec![
                        "fallback1@example.test".to_owned(),
                        "fallback2@example.test".to_owned(),
                    ],
                }],
                sizes_trusted: true,
                missing: vec![0],
                corrupt: Vec::new(),
            },
            proof: Some(Par2Proof {
                set_id: None,
                file_length: 750_000,
                slice_size: 750,
                slice_md5: vec![[0_u8; 16]; 1000],
                slice_crc32: vec![0_u32; 1000],
                file_id: [0_u8; 16],
                file_md5: [0_u8; 16],
                md5_16k: [0_u8; 16],
            }),
        });

        let w_plain = meta_weight(&plain);
        let w_extras = meta_weight(&with_extras);
        assert!(w_plain > META_BASE_BYTES);
        // 1000 PAR2 slices alone add 20,000 bytes, plus fallbacks and the damage array.
        assert!(
            w_extras >= w_plain + 20_000,
            "expected PAR2 + fallbacks to add >= 20 KB: plain={w_plain}, extras={w_extras}"
        );

        // A cache that fits the plain entry drops the heavier one instead of overshooting.
        let cache = metas(w_plain + 64);
        cache.insert((BlobId(Uuid::from_u128(1)), 0), (1, Arc::new(plain)));
        assert_eq!(cache.weight(), w_plain);
        cache.insert((BlobId(Uuid::from_u128(2)), 0), (1, Arc::new(with_extras)));
        assert!(cache.weight() <= w_plain + 64);
    }

    #[test]
    fn id_ranges_cover_exactly_the_prefix() {
        let (start, end) = id_range("abcde").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(start.0, Uuid::from_u128(0xabcde << 108));
        assert_eq!(end.map(|e| e.0), Some(Uuid::from_u128(0xabcdf << 108)));
        assert_eq!(id_range("fffff").map(|r| r.1).ok(), Some(None));
    }

    #[test]
    fn a_reader_below_a_deleted_folder_counts_and_a_sibling_does_not() {
        let job = "/content/manual/job";
        assert!(is_at_or_below(job, job));
        assert!(is_at_or_below("/content/manual/job/a.mkv", job));
        assert!(!is_at_or_below("/content/manual/job2/a.mkv", job));
        assert!(!is_at_or_below("/content/manual", job));
    }
}
