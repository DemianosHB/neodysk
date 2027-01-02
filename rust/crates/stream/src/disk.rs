//! Disk tier of the segment cache: one checksummed file per article under the cache
//! directory, written behind the reader and evicted least recently used first.

use std::collections::{HashMap, HashSet};
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use infinidysk_core::trace::{Probe, Step};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

const MAGIC: &[u8; 4] = b"IDSC";
/// Version 2 added where the article is posted, under the CRC. Files of version 1 are
/// dropped when read, which
/// also drops wrong articles cached before bodies were checked against their layout.
const VERSION: u16 = 2;
/// Magic, version, id length, data length, CRC32, posted offset, announced length. The
/// CRC covers every byte of the file but itself.
const HEADER: usize = 4 + 2 + 2 + 4 + 4 + 8 + 8;

/// Where a cached article is posted, as its yEnc headers say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Posted {
    pub(crate) offset: u64,
    /// Bytes the headers announce, which can differ from the body's length.
    pub(crate) announced: u64,
}
/// Writes waiting for the writer; more are dropped, the cache is best effort.
const QUEUED_WRITES: usize = 64;
/// Maximum article bytes queued for ordinary [`Disk::offer`] writes; additional offers are
/// skipped even when fewer than [`QUEUED_WRITES`] large articles are queued.
///
/// Rare [`Disk::replace`] writes still wait rather than dropping (so a wrong on-disk copy is
/// not left behind) and charge the same counter so ordinary offers back off while they drain.
const QUEUED_WRITE_BYTES: usize = 64_000_000;
/// Replacements waiting for room in the queue at once; past it a replacement is
/// dropped like an offer, so a busy writer cannot pile up one task per replacement.
const WAITING_REPLACEMENTS: usize = 8;
/// Eviction frees down to this share of the size limit, so it runs in batches.
const EVICT_TO_PERCENT: u64 = 90;
/// Left free on the volume no matter the size limit.
pub const RESERVE: u64 = 1_000_000_000;
/// Sidecar file in the cache directory listing the pinned entries' keys, one 32-digit
/// hex key per line, so the pinned set survives restarts and the scan.
const PINNED_FILE: &str = "pinned.idx";
/// Sidecar of the edge class (#1379): one `<key> <owner>` line of hex numbers per article.
const EDGE_FILE: &str = "edge.idx";
const SWEEP_EVERY: Duration = Duration::from_secs(600);
/// `file_mode` of an instance the settings gave no mode, which is outside every mode.
const MODE_UNSET: u32 = u32::MAX;
/// A hit refreshes the file's mtime at most this often; the next run's scan reads
/// recency back from it.
const TOUCH_EVERY: Duration = Duration::from_secs(60);

/// The open instance per canonical directory. A second instance would scan away the
/// first one's unfinished writes and evict files it indexed.
static OWNERS: Mutex<Vec<(PathBuf, Weak<Disk>)>> = Mutex::new(Vec::new());
static OPENED: AtomicU64 = AtomicU64::new(0);

fn owner(owners: &[(PathBuf, Weak<Disk>)], dir: &Path) -> Option<Arc<Disk>> {
    owners
        .iter()
        .find(|(owned, _)| owned == dir)
        .and_then(|(_, disk)| disk.upgrade())
}

fn owners() -> MutexGuard<'static, Vec<(PathBuf, Weak<Disk>)>> {
    OWNERS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Disk {
    dir: PathBuf,
    max_bytes: AtomicU64,
    max_age_secs: AtomicU64,
    /// Budget of the edge class; `0` turns the class off.
    edge_limit: AtomicU64,
    /// [`playback_clock`] at the last playback read; `0` before the first.
    last_playback: AtomicU64,
    /// One writer of the edge sidecar at a time; `true` once the file was read back, which
    /// has to happen before the first write.
    edge_saving: tokio::sync::Mutex<bool>,
    index: Mutex<Index>,
    writes: mpsc::Sender<Write>,
    /// Article bytes queued in `writes`; see [`QUEUED_WRITE_BYTES`].
    queued_bytes: Arc<AtomicUsize>,
    max_queued_bytes: usize,
    /// Bounds the replacements waiting for room in the queue.
    waiting: Arc<Semaphore>,
    /// Ends this run's unfinished writes, which the scan running alongside must keep.
    tmp_suffix: String,
    /// Mode cached files are chmodded to; [`MODE_UNSET`] leaves what the process umask
    /// gives them.
    file_mode: AtomicU32,
    indexing: AtomicBool,
    /// A write of the edge class is queued and has not yet taken its snapshot.
    edge_save_queued: AtomicBool,
    written: AtomicU64,
    evicted: AtomicU64,
    skipped: AtomicU64,
    failed: AtomicU64,
    /// One reference per queued or running timestamp update, plus the disk's own.
    #[cfg(feature = "bench")]
    pub(crate) touches: Arc<()>,
}

#[derive(Default)]
struct Index {
    entries: HashMap<u128, Entry>,
    total: u64,
    /// Keys exempt from eviction (pinned files' articles).
    pinned: HashSet<u128>,
    /// Bytes held by pinned entries.
    pinned_bytes: u64,
    /// The edge class: article key to the files that have it, whether or not it is held.
    edge: HashMap<u128, Vec<u128>>,
    /// Edge entries held now and not pinned.
    edge_items: u64,
    /// Bytes held by edge entries that are not pinned.
    edge_bytes: u64,
}

#[derive(Clone, Copy)]
struct Entry {
    bytes: u64,
    /// Unix seconds of the last write or hit.
    used: u64,
}

impl Index {
    /// Adds `bytes` of `key` to the per-class totals.
    fn count(&mut self, key: u128, bytes: u64) {
        if self.pinned.contains(&key) {
            self.pinned_bytes += bytes;
        } else if self.edge.contains_key(&key) {
            self.edge_bytes += bytes;
            self.edge_items += 1;
        }
    }

    fn uncount(&mut self, key: u128, bytes: u64) {
        if self.pinned.contains(&key) {
            self.pinned_bytes -= bytes;
        } else if self.edge.contains_key(&key) {
            self.edge_bytes -= bytes;
            self.edge_items -= 1;
        }
    }

    fn insert(&mut self, key: u128, entry: Entry) {
        self.total += entry.bytes;
        self.count(key, entry.bytes);
        if let Some(old) = self.entries.insert(key, entry) {
            self.total -= old.bytes;
            self.uncount(key, old.bytes);
        }
    }

    fn remove(&mut self, key: u128) {
        if let Some(old) = self.entries.remove(&key) {
            self.total -= old.bytes;
            self.uncount(key, old.bytes);
        }
    }

    /// Replaces the pinned set, recounting the bytes of entries held now.
    fn set_pinned(&mut self, pinned: HashSet<u128>) {
        self.pinned = pinned;
        self.recount();
    }

    /// Takes these files off every edge article, and out of the class the articles no
    /// file has any more; `true` when one of them had any. The caller recounts.
    fn drop_owners(&mut self, gone: &HashSet<u128>) -> bool {
        let mut had = false;
        self.edge.retain(|_, owners| {
            let before = owners.len();
            owners.retain(|o| !gone.contains(o));
            had |= owners.len() < before;
            !owners.is_empty()
        });
        had
    }

    fn recount(&mut self) {
        self.pinned_bytes = 0;
        self.edge_bytes = 0;
        self.edge_items = 0;
        for (key, entry) in &self.entries {
            if self.pinned.contains(key) {
                self.pinned_bytes += entry.bytes;
            } else if self.edge.contains_key(key) {
                self.edge_bytes += entry.bytes;
                self.edge_items += 1;
            }
        }
    }
}

/// What the disk tier holds now, and counters since it started; sizes are bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskStats {
    pub dir: PathBuf,
    /// Still indexing files an earlier run left; `bytes` and `items` grow meanwhile.
    pub indexing: bool,
    pub bytes: u64,
    pub items: u64,
    /// `limit`, lowered so the volume keeps 1 GB free.
    pub capacity: u64,
    pub limit: u64,
    /// Free space on the volume.
    pub free: Option<u64>,
    pub max_age: Duration,
    pub written: u64,
    pub evicted: u64,
    /// Writes dropped because the writer was behind.
    pub skipped: u64,
    pub failed: u64,
    /// Entries pinned against eviction, and the bytes they hold.
    pub pinned_items: u64,
    pub pinned_bytes: u64,
    /// Entries of the edge class held now and not pinned, and their bytes.
    pub edge_items: u64,
    pub edge_bytes: u64,
    /// The edge class's budget; `0` while it is off.
    pub edge_limit: u64,
}

impl Disk {
    /// Creates `dir` and checks it is writable, then indexes what it already holds in the
    /// background. Returns the instance still open on `dir`, with the new limits, if a
    /// task or reader still holds one.
    pub(crate) async fn open(
        dir: PathBuf,
        max_bytes: u64,
        max_age_secs: u64,
        file_mode: Option<u32>,
        edge_limit: u64,
    ) -> io::Result<Arc<Self>> {
        tokio::fs::create_dir_all(&dir).await?;
        // Resolved, so reads survive the configured symlink being removed.
        let dir = tokio::fs::canonicalize(&dir).await?;
        let open = owner(&owners(), &dir);
        if let Some(disk) = open {
            disk.set_limits(max_bytes, max_age_secs);
            disk.set_file_mode(file_mode);
            disk.set_edge_limit(edge_limit);
            return Ok(disk);
        }
        let run = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp_suffix = format!(".{run:x}-{:x}.tmp", OPENED.fetch_add(1, Ordering::Relaxed));
        let probe = dir.join(format!(".probe{tmp_suffix}"));
        tokio::fs::write(&probe, b"probe").await?;
        tokio::fs::remove_file(&probe).await?;
        let (writes, queue) = mpsc::channel(QUEUED_WRITES);
        let disk = {
            let mut owners = owners();
            if let Some(disk) = owner(&owners, &dir) {
                drop(owners);
                disk.set_limits(max_bytes, max_age_secs);
                disk.set_file_mode(file_mode);
                disk.set_edge_limit(edge_limit);
                return Ok(disk);
            }
            let disk = Arc::new(Self {
                dir: dir.clone(),
                max_bytes: AtomicU64::new(max_bytes),
                max_age_secs: AtomicU64::new(max_age_secs),
                edge_limit: AtomicU64::new(edge_limit),
                last_playback: AtomicU64::new(0),
                edge_saving: tokio::sync::Mutex::new(false),
                index: Mutex::default(),
                writes,
                queued_bytes: Arc::new(AtomicUsize::new(0)),
                max_queued_bytes: QUEUED_WRITE_BYTES,
                waiting: Arc::new(Semaphore::new(WAITING_REPLACEMENTS)),
                tmp_suffix,
                file_mode: AtomicU32::new(file_mode.unwrap_or(MODE_UNSET)),
                indexing: AtomicBool::new(true),
                edge_save_queued: AtomicBool::new(false),
                written: AtomicU64::new(0),
                evicted: AtomicU64::new(0),
                skipped: AtomicU64::new(0),
                failed: AtomicU64::new(0),
                #[cfg(feature = "bench")]
                touches: Arc::default(),
            });
            owners.retain(|(_, disk)| disk.strong_count() > 0);
            owners.push((dir, Arc::downgrade(&disk)));
            disk
        };
        let weak = Arc::downgrade(&disk);
        let (dir, ours) = (disk.dir.clone(), disk.tmp_suffix.clone());
        infinidysk_nntp::spawn_named("disk-cache-scan", async move {
            scan(weak.clone(), dir, ours).await;
            if let Some(disk) = weak.upgrade() {
                disk.indexing.store(false, Ordering::Relaxed);
            }
        });
        infinidysk_nntp::spawn_named(
            "disk-cache-writer",
            write_behind(Arc::downgrade(&disk), queue),
        );
        infinidysk_nntp::spawn_named("disk-cache-sweep", sweep(Arc::downgrade(&disk)));
        Ok(disk)
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn set_limits(&self, max_bytes: u64, max_age_secs: u64) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
        self.max_age_secs.store(max_age_secs, Ordering::Relaxed);
    }

    pub(crate) fn set_file_mode(&self, file_mode: Option<u32>) {
        self.file_mode
            .store(file_mode.unwrap_or(MODE_UNSET), Ordering::Relaxed);
    }

    /// The mode for the next file written, `None` leaving the process umask's.
    fn mode(&self) -> Option<u32> {
        match self.file_mode.load(Ordering::Relaxed) {
            MODE_UNSET => None,
            mode => Some(mode),
        }
    }

    pub(crate) fn stats(&self) -> DiskStats {
        let (bytes, items, pinned_items, pinned_bytes, edge_items, edge_bytes) = {
            let index = self.lock();
            (
                index.total,
                index.entries.len() as u64,
                index.pinned.len() as u64,
                index.pinned_bytes,
                index.edge_items,
                index.edge_bytes,
            )
        };
        let limit = self.max_bytes.load(Ordering::Relaxed);
        let free = free_space(&self.dir);
        DiskStats {
            dir: self.dir.clone(),
            indexing: self.indexing.load(Ordering::Relaxed),
            bytes,
            items,
            capacity: capped(limit, bytes, free),
            limit,
            free,
            max_age: Duration::from_secs(self.max_age_secs.load(Ordering::Relaxed)),
            written: self.written.load(Ordering::Relaxed),
            evicted: self.evicted.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            pinned_items,
            pinned_bytes,
            edge_items,
            edge_bytes,
            edge_limit: self.edge_limit.load(Ordering::Relaxed),
        }
    }

    /// Replaces the set of pinned entries, persisted in the cache directory so a restart
    /// keeps exempting them from eviction.
    pub(crate) fn set_pinned(self: &Arc<Self>, pinned: HashSet<u128>) {
        {
            let mut index = self.lock();
            index.set_pinned(pinned);
        }
        // An unpinned article counts against the class again.
        self.trim_edge();
        let weak = Arc::downgrade(self);
        let dir = self.dir.clone();
        infinidysk_nntp::spawn_named("disk-cache-pins", async move {
            persist_pinned(weak, dir).await;
        });
    }

    pub(crate) fn note_playback(&self) {
        self.last_playback
            .store(playback_clock(), Ordering::Relaxed);
    }

    pub(crate) fn quiet_for(&self, quiet: Duration) -> bool {
        let last = self.last_playback.load(Ordering::Relaxed);
        let quiet = u64::try_from(quiet.as_millis()).unwrap_or(u64::MAX);
        last == 0 || playback_clock() >= last.saturating_add(quiet)
    }

    pub(crate) fn set_edge_limit(self: &Arc<Self>, bytes: u64) {
        self.edge_limit.store(bytes, Ordering::Relaxed);
        self.trim_edge();
    }

    /// Evicts now when the edge class is over its budget, not at the next write or sweep.
    fn trim_edge(self: &Arc<Self>) {
        if self.edge_over(&self.lock()) {
            let disk = Arc::clone(self);
            infinidysk_nntp::spawn_named("disk-cache-edge-trim", async move {
                disk.evict().await;
            });
        }
    }

    /// Makes these the edge articles of file `owner`, held or not; what it had before
    /// leaves the class.
    pub(crate) async fn load_edge(&self) {
        let mut loaded = self.edge_saving.lock().await;
        load_edge_once(self, &mut loaded).await;
    }

    pub(crate) fn add_edge(self: &Arc<Self>, owner: u128, keys: impl IntoIterator<Item = u128>) {
        let keys: Vec<u128> = keys.into_iter().collect();
        {
            let mut index = self.lock();
            let had = index.drop_owners(&HashSet::from([owner]));
            if keys.is_empty() && !had {
                return;
            }
            for key in keys {
                let owners = index.edge.entry(key).or_default();
                if !owners.contains(&owner) {
                    owners.push(owner);
                }
            }
            index.recount();
        }
        self.save_edge();
        self.trim_edge();
    }

    /// Takes the articles of these files out of the edge class.
    pub(crate) fn remove_edge_owners(self: &Arc<Self>, owners: &HashSet<u128>) {
        {
            let mut index = self.lock();
            index.drop_owners(owners);
            index.recount();
        }
        self.save_edge();
    }

    pub(crate) fn edge_owners(&self) -> HashSet<u128> {
        self.lock().edge.values().flatten().copied().collect()
    }

    fn save_edge(self: &Arc<Self>) {
        // A queued write has yet to look at the class, so it takes this change with it.
        if self.edge_save_queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let dir = self.dir.clone();
        infinidysk_nntp::spawn_named("disk-cache-edge", async move {
            persist_edge(weak, dir).await;
        });
    }

    /// Whether the edge class holds more than its budget.
    fn edge_over(&self, index: &Index) -> bool {
        let limit = self.edge_limit.load(Ordering::Relaxed);
        limit > 0 && index.edge_bytes > limit
    }

    fn capacity(&self, held: u64) -> u64 {
        capped(
            self.max_bytes.load(Ordering::Relaxed),
            held,
            free_space(&self.dir),
        )
    }

    /// Queues `data`, posted as `posted` says, for writing unless a file for the article
    /// exists; dropped when the writer is behind by count or queued bytes.
    pub(crate) fn offer(&self, message_id: &str, posted: Posted, data: Bytes) {
        if self.lock().entries.contains_key(&key(message_id)) {
            return;
        }
        let Some(queued) = try_reserve_bytes(&self.queued_bytes, data.len(), self.max_queued_bytes)
        else {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if self.queue(message_id, posted, data, false, queued).is_err() {
            self.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// [`offer`](Self::offer) in place of the article's file, which held another copy.
    ///
    /// The single writer orders it with offers for the same article: an offer queued
    /// before it is overwritten, and one queued after it finds the file and is dropped.
    /// When the writer is behind, the replacement waits for room instead of being
    /// dropped, up to [`WAITING_REPLACEMENTS`] at once. Removing the file here instead
    /// would race the writer.
    pub(crate) fn replace(&self, message_id: &str, posted: Posted, data: Bytes) {
        let queued = force_reserve_bytes(&self.queued_bytes, data.len());
        if let Err(TrySendError::Full(write)) = self.queue(message_id, posted, data, true, queued) {
            let Ok(permit) = self.waiting.clone().try_acquire_owned() else {
                self.skipped.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let writes = self.writes.clone();
            infinidysk_nntp::spawn_named("disk-cache-replace", async move {
                writes.send(write).await.ok();
                drop(permit);
            });
        }
    }

    fn queue(
        &self,
        message_id: &str,
        posted: Posted,
        data: Bytes,
        replace: bool,
        queued: QueuedBytes,
    ) -> Result<(), TrySendError<Write>> {
        let write = Write {
            message_id: message_id.into(),
            posted,
            data,
            replace,
            _queued: queued,
        };
        self.writes.try_send(write)
    }

    /// The article's body and where it is posted.
    pub(crate) async fn get(
        &self,
        message_id: &str,
        probe: Option<&Probe>,
    ) -> Option<(Bytes, Posted)> {
        let key = key(message_id);
        let stale = self.hit(key, now())?;
        if let Some(probe) = probe {
            probe.step(Step::DiskRead);
        }
        let path = self.path(key);
        let file = tokio::fs::read(&path).await.ok();
        let Some(data) = file.and_then(|file| decode(file, message_id)) else {
            tracing::debug!(path = %path.display(), "dropping unreadable cache file");
            self.lock().remove(key);
            let _ = tokio::fs::remove_file(&path).await;
            return None;
        };
        if stale {
            // The next run's scan reads recency back from the file time.
            #[cfg(feature = "bench")]
            let touch = Arc::clone(&self.touches);
            tokio::task::spawn_blocking(move || {
                let result =
                    std::fs::File::open(path).and_then(|file| file.set_modified(SystemTime::now()));
                #[cfg(feature = "bench")]
                drop(touch);
                result
            });
        }
        Some(data)
    }

    /// Marks a hit on `key` and returns whether the file's mtime is stale enough to
    /// refresh; `None` when the article is not cached.
    fn hit(&self, key: u128, now: u64) -> Option<bool> {
        let mut index = self.lock();
        let entry = index.entries.get_mut(&key)?;
        let stale = now.saturating_sub(entry.used) >= TOUCH_EVERY.as_secs();
        entry.used = now;
        drop(index);
        Some(stale)
    }

    fn path(&self, key: u128) -> PathBuf {
        let name = format!("{key:032x}");
        self.dir.join(&name[..2]).join(name)
    }

    /// Where this instance writes `key` before renaming it into place.
    pub(crate) fn tmp_path(&self, key: u128) -> PathBuf {
        let mut tmp = self.path(key).into_os_string();
        tmp.push(&self.tmp_suffix);
        PathBuf::from(tmp)
    }

    fn lock(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Deletes least recently used files until under the size limit, and any older than
    /// the age limit. Pinned entries are exempt from both. Edge entries go only when their
    /// own budget is exceeded, or when nothing else is left to make room.
    async fn evict(&self) {
        let victims = self.choose_victims();
        for key in victims {
            let _ = tokio::fs::remove_file(self.path(key)).await;
        }
    }

    /// Takes the entries to delete out of the index.
    fn choose_victims(&self) -> Vec<u128> {
        let oldest = now().saturating_sub(self.max_age_secs.load(Ordering::Relaxed));
        let mut edge_limit = self.edge_limit.load(Ordering::Relaxed);
        let mut index = self.lock();
        let capacity = self.capacity(index.total);
        // Room stays for what is being played, however large the class may be.
        edge_limit = edge_limit.min(capacity / 5 * 4);
        let target = if index.total > capacity {
            capacity / 100 * EVICT_TO_PERCENT
        } else {
            u64::MAX
        };
        let mut entries: Vec<(u128, Entry)> = index
            .entries
            .iter()
            .filter(|(k, _)| !index.pinned.contains(k))
            .map(|(k, e)| (*k, *e))
            .collect();
        entries.sort_unstable_by_key(|(_, e)| e.used);
        let (edge, normal): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .partition(|(k, _)| edge_limit > 0 && index.edge.contains_key(k));
        let before = index.total;
        let mut victims = Vec::new();
        let mut drop = |index: &mut Index, key: u128| {
            index.remove(key);
            victims.push(key);
        };
        let mut edge = edge.into_iter();
        // 1. The edge class over its budget.
        if edge_limit > 0 && index.edge_bytes > edge_limit {
            let keep = edge_limit / 100 * EVICT_TO_PERCENT;
            while index.edge_bytes > keep {
                let Some((key, _)) = edge.next() else { break };
                drop(&mut index, key);
            }
        }
        // 2. Everything else, by size and age.
        for (key, entry) in normal {
            if index.total <= target && entry.used >= oldest {
                // Entries are oldest first: nothing evictable remains.
                break;
            }
            drop(&mut index, key);
        }
        // 3. Still too large, so the edge class makes room too.
        while index.total > target {
            let Some((key, _)) = edge.next() else { break };
            drop(&mut index, key);
        }
        self.evicted
            .fetch_add(before - index.total, Ordering::Relaxed);
        victims
    }
}

/// `limit`, lowered so the volume keeps [`RESERVE`] free.
fn capped(limit: u64, held: u64, free: Option<u64>) -> u64 {
    free.map_or(limit, |free| limit.min(held + free.saturating_sub(RESERVE)))
}

/// Bytes free for unprivileged writes on the volume holding `dir`, or its nearest
/// existing parent.
pub fn free_space(dir: &Path) -> Option<u64> {
    dir.ancestors().find_map(|dir| {
        let stat = nix::sys::statvfs::statvfs(dir).ok()?;
        #[allow(clippy::useless_conversion)] // The block counts are u32 on macOS.
        let free = u64::from(stat.blocks_available()).saturating_mul(stat.fragment_size());
        Some(free)
    })
}

pub(crate) fn key(message_id: &str) -> u128 {
    let digest = Sha256::digest(message_id.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    u128::from_be_bytes(bytes)
}

/// Milliseconds since the first call, never `0`.
fn playback_clock() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    u64::try_from(START.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .saturating_add(1)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn encode(message_id: &str, posted: Posted, data: &[u8]) -> Option<Vec<u8>> {
    let id_len = u16::try_from(message_id.len()).ok()?;
    let data_len = u32::try_from(data.len()).ok()?;
    let mut file = Vec::with_capacity(HEADER + message_id.len() + data.len());
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&VERSION.to_le_bytes());
    file.extend_from_slice(&id_len.to_le_bytes());
    file.extend_from_slice(&data_len.to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&posted.offset.to_le_bytes());
    file.extend_from_slice(&posted.announced.to_le_bytes());
    file.extend_from_slice(message_id.as_bytes());
    file.extend_from_slice(data);
    let crc = checksum(&file);
    file[12..16].copy_from_slice(&crc.to_le_bytes());
    Some(file)
}

/// CRC32 of every byte of `file` but the CRC field.
fn checksum(file: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&file[..12]);
    hasher.update(&file[16..]);
    hasher.finalize()
}

/// The body in `file` and where it is posted, if it is intact and belongs to
/// `message_id`. The body shares `file`'s buffer instead of being copied out of it.
fn decode(file: Vec<u8>, message_id: &str) -> Option<(Bytes, Posted)> {
    let (header, rest) = file.split_at_checked(HEADER)?;
    let u16_at = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let u32_at = |at: usize| {
        u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    if &header[..4] != MAGIC || u16_at(4) != VERSION {
        return None;
    }
    let id_len = usize::from(u16_at(6));
    let (id, data) = rest.split_at_checked(id_len)?;
    let u64_at = |at: usize| {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&header[at..at + 8]);
        u64::from_le_bytes(bytes)
    };
    let intact = id == message_id.as_bytes()
        && u32::try_from(data.len()).ok()? == u32_at(8)
        && checksum(&file) == u32_at(12);
    let posted = Posted {
        offset: u64_at(16),
        announced: u64_at(24),
    };
    intact.then(|| (Bytes::from(file).slice(HEADER + id_len..), posted))
}

/// Indexes files left by earlier runs and removes their unfinished writes; `ours` is
/// the temp suffix of `disk`, whose directory is `dir`.
async fn scan(disk: Weak<Disk>, dir: PathBuf, ours: String) {
    let Ok(mut shards) = tokio::fs::read_dir(&dir).await else {
        return;
    };
    while let Ok(Some(shard)) = shards.next_entry().await {
        let Ok(mut files) = tokio::fs::read_dir(shard.path()).await else {
            continue;
        };
        while let Ok(Some(file)) = files.next_entry().await {
            let name = file.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".tmp") {
                if !name.ends_with(&ours) {
                    // Held while deleting, so no newer instance can own the directory.
                    let Some(_owner) = disk.upgrade() else {
                        return;
                    };
                    let _ = tokio::fs::remove_file(file.path()).await;
                }
                continue;
            }
            let (Ok(key), Ok(meta)) = (u128::from_str_radix(&name, 16), file.metadata().await)
            else {
                continue;
            };
            let used = meta
                .modified()
                .ok()
                .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let Some(disk) = disk.upgrade() else {
                return;
            };
            let mut index = disk.lock();
            if !index.entries.contains_key(&key) {
                index.insert(
                    key,
                    Entry {
                        bytes: meta.len(),
                        used,
                    },
                );
            }
        }
    }
    if let Some(disk) = disk.upgrade() {
        load_pinned(&disk).await;
        disk.load_edge().await;
        disk.evict().await;
    }
}

async fn load_edge_once(disk: &Disk, loaded: &mut bool) {
    if std::mem::replace(loaded, true) {
        return;
    }
    let text = match tokio::fs::read_to_string(disk.dir.join(EDGE_FILE)).await {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(reason = %error, "the edge cache list was not read back");
            return;
        }
    };
    let stored: Option<Vec<(u128, u128)>> = text
        .lines()
        .map(|line| {
            let (key, owner) = line.split_once(' ')?;
            Some((
                u128::from_str_radix(key, 16).ok()?,
                u128::from_str_radix(owner, 16).ok()?,
            ))
        })
        .collect();
    let Some(stored) = stored else {
        tracing::warn!(
            reason = "the file is damaged",
            "the edge cache list was not read back"
        );
        return;
    };
    let mut index = disk.lock();
    for (key, owner) in stored {
        // A file filled since the start keeps the article along with the stored ones.
        let owners = index.edge.entry(key).or_default();
        if !owners.contains(&owner) {
            owners.push(owner);
        }
    }
    index.recount();
}

/// Writes the edge class to its sidecar file, renamed into place.
async fn persist_edge(disk: Weak<Disk>, dir: PathBuf) {
    let Some(disk) = disk.upgrade() else {
        return;
    };
    let mut loaded = disk.edge_saving.lock().await;
    load_edge_once(&disk, &mut loaded).await;
    disk.edge_save_queued.store(false, Ordering::Release);
    let mut keys: Vec<(u128, u128)> = {
        let index = disk.lock();
        index
            .edge
            .iter()
            .flat_map(|(k, owners)| owners.iter().map(|o| (*k, *o)))
            .collect()
    };
    keys.sort_unstable();
    let mut text = String::new();
    for (key, owner) in keys {
        use std::fmt::Write as _;
        let _ = writeln!(text, "{key:032x} {owner:032x}");
    }
    let tmp = dir.join(format!("{EDGE_FILE}.{}", disk.tmp_suffix));
    let saved = match tokio::fs::write(&tmp, text).await {
        Ok(()) => {
            if let Some(mode) = disk.mode() {
                let _ = tokio::fs::set_permissions(&tmp, Permissions::from_mode(mode)).await;
            }
            tokio::fs::rename(&tmp, dir.join(EDGE_FILE)).await
        }
        Err(error) => Err(error),
    };
    if let Err(error) = saved {
        tracing::warn!(reason = %error, "the edge cache list was not saved");
    }
}

/// Reads the pinned set the sidecar file persisted, so a restart keeps exempting those
/// entries from eviction before the app re-applies the set.
async fn load_pinned(disk: &Arc<Disk>) {
    let Ok(text) = tokio::fs::read_to_string(disk.dir.join(PINNED_FILE)).await else {
        return;
    };
    let pinned: HashSet<u128> = text
        .lines()
        .filter_map(|line| u128::from_str_radix(line.trim(), 16).ok())
        .collect();
    disk.lock().set_pinned(pinned);
}

/// Writes the pinned set to the sidecar file, renamed into place like a segment write.
async fn persist_pinned(disk: Weak<Disk>, dir: PathBuf) {
    let Some(disk) = disk.upgrade() else {
        return;
    };
    let mut keys: Vec<u128> = {
        let index = disk.lock();
        index.pinned.iter().copied().collect()
    };
    keys.sort_unstable();
    let mut text = String::new();
    for key in keys {
        use std::fmt::Write as _;
        let _ = writeln!(text, "{key:032x}");
    }
    let path = dir.join(PINNED_FILE);
    let tmp = dir.join(format!("{PINNED_FILE}.{}", disk.tmp_suffix));
    if tokio::fs::write(&tmp, text).await.is_ok() {
        if let Some(mode) = disk.mode() {
            let _ = tokio::fs::set_permissions(&tmp, Permissions::from_mode(mode)).await;
        }
        let _ = tokio::fs::rename(&tmp, &path).await;
    }
}

/// A body queued for the writer.
struct Write {
    message_id: Arc<str>,
    posted: Posted,
    data: Bytes,
    /// Overwrites a file the article has; an offer never does.
    replace: bool,
    /// Holds the article's bytes against [`QUEUED_WRITE_BYTES`] until this write is done.
    _queued: QueuedBytes,
}

/// Tracks article bytes queued in `Disk::writes` until the `Write` is processed or dropped.
struct QueuedBytes {
    bytes: usize,
    counter: Arc<AtomicUsize>,
}

impl Drop for QueuedBytes {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

fn try_reserve_bytes(
    counter: &Arc<AtomicUsize>,
    bytes: usize,
    limit: usize,
) -> Option<QueuedBytes> {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(bytes)?;
        if next > limit {
            return None;
        }
        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => {
                return Some(QueuedBytes {
                    bytes,
                    counter: Arc::clone(counter),
                });
            }
            Err(actual) => current = actual,
        }
    }
}

fn force_reserve_bytes(counter: &Arc<AtomicUsize>, bytes: usize) -> QueuedBytes {
    counter.fetch_add(bytes, Ordering::Relaxed);
    QueuedBytes {
        bytes,
        counter: Arc::clone(counter),
    }
}

async fn write_behind(disk: Weak<Disk>, mut queue: mpsc::Receiver<Write>) {
    while let Some(write) = queue.recv().await {
        let Some(disk) = disk.upgrade() else {
            return;
        };
        let key = key(&write.message_id);
        // Another write for the article landed after this offer was queued.
        if !write.replace && disk.lock().entries.contains_key(&key) {
            continue;
        }
        let Some(file) = encode(&write.message_id, write.posted, &write.data) else {
            continue;
        };
        let bytes = file.len() as u64;
        let path = disk.path(key);
        let tmp = disk.tmp_path(key);
        let written = async {
            if let Some(shard) = path.parent() {
                tokio::fs::create_dir_all(shard).await?;
            }
            // Owned: tokio copies a borrowed buffer before moving it to a blocking thread.
            tokio::fs::write(&tmp, file).await?;
            if let Some(mode) = disk.mode() {
                tokio::fs::set_permissions(&tmp, Permissions::from_mode(mode)).await?;
            }
            tokio::fs::rename(&tmp, &path).await
        }
        .await;
        if let Err(error) = written {
            tracing::debug!(reason = %error, "segment cache write failed");
            disk.failed.fetch_add(1, Ordering::Relaxed);
            let _ = tokio::fs::remove_file(&tmp).await;
            continue;
        }
        disk.written.fetch_add(bytes, Ordering::Relaxed);
        let (total, edge_over) = {
            let mut index = disk.lock();
            index.insert(key, Entry { bytes, used: now() });
            (index.total, disk.edge_over(&index))
        };
        if edge_over || total > disk.capacity(total) {
            disk.evict().await;
        }
    }
}

async fn sweep(disk: Weak<Disk>) {
    loop {
        tokio::time::sleep(SWEEP_EVERY).await;
        let Some(disk) = disk.upgrade() else {
            return;
        };
        disk.evict().await;
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt as _;

    use super::*;

    #[test]
    fn queued_bytes_cap_rejects_overflow_and_releases_on_drop() {
        let counter = Arc::new(AtomicUsize::new(0));
        let first = try_reserve_bytes(&counter, 40, 64).expect("room for 40 bytes");
        assert_eq!(counter.load(Ordering::Relaxed), 40);

        // Exactly at the limit fits; one byte more does not.
        let second = try_reserve_bytes(&counter, 24, 64).expect("exactly at the limit");
        assert_eq!(counter.load(Ordering::Relaxed), 64);
        assert!(
            try_reserve_bytes(&counter, 1, 64).is_none(),
            "one byte over the cap is refused"
        );
        assert_eq!(
            counter.load(Ordering::Relaxed),
            64,
            "a refused reservation charges nothing"
        );

        drop(second);
        assert_eq!(
            counter.load(Ordering::Relaxed),
            40,
            "dropping returns the bytes"
        );
        drop(first);

        // A replacement charges the counter even when it is already full.
        let forced = force_reserve_bytes(&counter, 8);
        assert_eq!(counter.load(Ordering::Relaxed), 8);
        drop(forced);
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }

    const fn posted(offset: u64, announced: u64) -> Posted {
        Posted { offset, announced }
    }

    #[test]
    fn files_round_trip_and_reject_damage() {
        let file = encode("a@b", posted(7, 4), b"body").unwrap();
        assert_eq!(
            decode(file.clone(), "a@b"),
            Some((Bytes::from_static(b"body"), posted(7, 4)))
        );
        for (at, what) in [(16, "posted offset"), (24, "announced length")] {
            let mut damaged = file.clone();
            damaged[at] ^= 1;
            assert_eq!(decode(damaged, "a@b"), None, "flipped {what}");
        }
        assert_eq!(decode(file.clone(), "other@b"), None, "wrong article");
        let mut damaged = file.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert_eq!(decode(damaged, "a@b"), None, "flipped bit");
        assert_eq!(
            decode(file[..file.len() - 1].to_vec(), "a@b"),
            None,
            "truncated"
        );
    }

    #[tokio::test]
    async fn a_replaced_file_holds_the_new_copy_and_an_old_version_is_dropped() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-replace-{}", std::process::id()));
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !disk.stats().indexing).await;
        disk.offer("a@b", posted(5, 5), Bytes::from_static(b"wrong"));
        until(|| disk.stats().items == 1).await;
        disk.offer("a@b", posted(0, 5), Bytes::from_static(b"right"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            disk.get("a@b", None).await.unwrap().1.offset,
            5,
            "an offer keeps a file"
        );

        let right = Some((Bytes::from_static(b"right"), posted(0, 5)));
        let written = |id| {
            let (disk, right) = (&disk, &right);
            async move {
                for _ in 0..500 {
                    if disk.get(id, None).await == *right {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                false
            }
        };
        disk.replace("a@b", posted(0, 5), Bytes::from_static(b"right"));
        assert!(written("a@b").await);

        // An offer queued before a replacement is overwritten; one after it is dropped.
        disk.offer("c@d", posted(5, 5), Bytes::from_static(b"wrong"));
        disk.replace("c@d", posted(0, 5), Bytes::from_static(b"right"));
        disk.offer("c@d", posted(5, 5), Bytes::from_static(b"wrong"));
        assert!(written("c@d").await);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            disk.get("c@d", None).await,
            right,
            "the later offer is dropped"
        );

        // A version 1 file, as an earlier release wrote it.
        let path = disk.path(key("a@b"));
        let mut old = std::fs::read(&path).unwrap();
        old[4..6].copy_from_slice(&1_u16.to_le_bytes());
        std::fs::write(&path, old).unwrap();
        assert_eq!(disk.get("a@b", None).await, None);
        assert!(!path.exists(), "the old file is removed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_stale_hit_refreshes_the_file_time_and_a_recent_one_does_not() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-touch-{}", std::process::id()));
        {
            let disk = Disk::open(dir.clone(), 1 << 30, u64::MAX, None, 0)
                .await
                .unwrap();
            disk.offer("a@b", posted(0, 4), Bytes::from_static(b"body"));
            until(|| disk.stats().items == 1).await;
        }
        let name = format!("{:032x}", key("a@b"));
        let path = dir.join(&name[..2]).join(name);
        let old = UNIX_EPOCH + Duration::from_secs(1_000_000);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();

        // A restart reads recency back from the file time, so the first hit is stale.
        let disk = Disk::open(dir.clone(), 1 << 30, u64::MAX, None, 0)
            .await
            .unwrap();
        until(|| !disk.stats().indexing && disk.stats().items == 1).await;
        assert!(disk.get("a@b", None).await.is_some());
        let modified = || std::fs::metadata(&path).unwrap().modified().unwrap();
        for _ in 0..500 {
            if modified() > old {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(modified() > old, "a stale hit refreshes the file time");
        let touched = modified();
        assert!(disk.get("a@b", None).await.is_some());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            modified(),
            touched,
            "a recent hit leaves the file time alone"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_scan_keeps_writes_in_progress() {
        let dir = std::env::temp_dir().join(format!("infinidysk-disk-scan-{}", std::process::id()));
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        let shard = dir.join("00");
        std::fs::create_dir_all(&shard).unwrap();
        let ours = disk.tmp_path(1);
        let earlier = shard.join(format!("{:032x}.tmp", 2));
        std::fs::write(&ours, b"").unwrap();
        std::fs::write(&earlier, b"").unwrap();

        scan(
            Arc::downgrade(&disk),
            disk.dir.clone(),
            disk.tmp_suffix.clone(),
        )
        .await;
        assert!(ours.exists(), "this run's write was removed");
        assert!(!earlier.exists(), "an earlier run's write was kept");
        std::fs::remove_dir_all(dir).unwrap();
    }

    async fn until(done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached");
    }

    #[tokio::test]
    async fn reopening_a_directory_keeps_the_live_writer_s_files() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-reopen-{}", std::process::id()));
        let first = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !first.stats().indexing).await;
        let shard = dir.join("00");
        std::fs::create_dir_all(&shard).unwrap();
        // The cache let go of `first`, but its writer still holds it mid-write.
        let first_writing = first.tmp_path(1);
        std::fs::write(&first_writing, b"").unwrap();

        let second = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !second.stats().indexing).await;
        assert!(first_writing.exists(), "the new scan removed a live write");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_closed_instance_s_scan_leaves_the_next_one_s_writes() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-old-scan-{}", std::process::id()));
        let first = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !first.stats().indexing).await;
        // What a scan of `first` captured before `first` closed.
        let (first_dir, first_suffix) = (first.dir.clone(), first.tmp_suffix.clone());
        let closed = Arc::downgrade(&first);
        drop(first);
        until(|| closed.strong_count() == 0).await;

        let second = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !second.stats().indexing).await;
        let writing = second.tmp_path(1);
        std::fs::create_dir_all(writing.parent().unwrap()).unwrap();
        std::fs::write(&writing, b"").unwrap();

        scan(closed, first_dir, first_suffix).await;
        assert!(
            writing.exists(),
            "a closed instance's scan removed a live write"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn reopening_through_another_path_keeps_reading_the_same_files() {
        let base =
            std::env::temp_dir().join(format!("infinidysk-disk-alias-{}", std::process::id()));
        let real = base.join("real");
        let alias = base.join("alias");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let first = Disk::open(alias.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        first.offer("a@b", posted(0, 4), Bytes::from_static(b"body"));
        until(|| first.stats().items == 1).await;

        let second = Disk::open(real, 1 << 30, 3600, None, 0).await.unwrap();
        std::fs::remove_file(alias).unwrap();
        assert_eq!(
            second.get("a@b", None).await,
            Some((Bytes::from_static(b"body"), posted(0, 4))),
            "the cache still read through the removed link"
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn reopening_a_directory_removes_abandoned_writes() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-abandon-{}", std::process::id()));
        let first = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !first.stats().indexing).await;
        let shard = dir.join("00");
        std::fs::create_dir_all(&shard).unwrap();
        let abandoned = first.tmp_path(1);
        let legacy = shard.join(format!("{:032x}.tmp", 2));
        std::fs::write(&abandoned, b"").unwrap();
        std::fs::write(&legacy, b"").unwrap();
        let gone = Arc::downgrade(&first);
        drop(first);
        until(|| gone.strong_count() == 0).await;

        let second = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !second.stats().indexing).await;
        assert!(!abandoned.exists(), "a closed run's write was kept");
        assert!(!legacy.exists(), "an earlier version's write was kept");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn pinned_entries_are_exempt_from_eviction_and_survive_a_restart() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-pinned-{}", std::process::id()));
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !disk.stats().indexing).await;
        disk.offer("a@b", posted(0, 4), Bytes::from_static(b"body"));
        disk.offer("c@d", posted(0, 4), Bytes::from_static(b"body"));
        until(|| disk.stats().items == 2).await;
        disk.set_pinned([key("a@b")].into_iter().collect());
        until(|| disk.stats().pinned_items == 1).await;
        assert!(disk.stats().pinned_bytes > 0);

        // The size trim evicts the unpinned entry only.
        disk.set_limits(0, 3600);
        disk.evict().await;
        let stats = disk.stats();
        assert_eq!(stats.items, 1, "only the pinned entry stays");
        assert!(disk.get("a@b", None).await.is_some());
        assert!(disk.get("c@d", None).await.is_none());

        // The pinned set is persisted in the sidecar file.
        until(|| std::fs::exists(dir.join(PINNED_FILE)).unwrap_or(false)).await;

        // A restart loads it back before any re-apply.
        let closed = Arc::downgrade(&disk);
        drop(disk);
        until(|| closed.strong_count() == 0).await;
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !disk.stats().indexing && disk.stats().items == 1).await;
        assert_eq!(disk.stats().pinned_items, 1, "the sidecar restored the pin");
        disk.set_limits(0, 3600);
        disk.evict().await;
        assert!(
            disk.get("a@b", None).await.is_some(),
            "the pin survived the restart"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn unpinning_makes_an_entry_evictable_again() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-unpin-{}", std::process::id()));
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !disk.stats().indexing).await;
        disk.offer("a@b", posted(0, 4), Bytes::from_static(b"body"));
        until(|| disk.stats().items == 1).await;
        disk.set_pinned([key("a@b")].into_iter().collect());
        until(|| disk.stats().pinned_items == 1).await;
        disk.set_pinned(HashSet::new());
        assert_eq!(disk.stats().pinned_items, 0);
        disk.set_limits(0, 3600);
        disk.evict().await;
        assert_eq!(disk.stats().items, 0, "unpinned entries evict again");
        let closed = Arc::downgrade(&disk);
        drop(disk);
        until(|| closed.strong_count() == 0).await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_configured_mode_chmods_the_files_it_lands() {
        let dir = std::env::temp_dir().join(format!("infinidysk-disk-mode-{}", std::process::id()));
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, Some(0o664), 0)
            .await
            .unwrap();
        let mode = |message_id: &str| {
            std::fs::metadata(disk.path(key(message_id)))
                .unwrap()
                .mode()
                & 0o777
        };
        disk.offer("a@b", posted(0, 4), Bytes::from_static(b"body"));
        until(|| disk.stats().items == 1).await;
        assert_eq!(mode("a@b"), 0o664);

        // A live change reaches the next write, without reopening the directory.
        disk.set_file_mode(Some(0o600));
        disk.offer("c@d", posted(0, 4), Bytes::from_static(b"body"));
        until(|| disk.stats().items == 2).await;
        assert_eq!(mode("c@d"), 0o600);

        // A mask that leaves no bit at all is a mode, not an unset one.
        disk.set_file_mode(Some(0));
        disk.offer("e@f", posted(0, 4), Bytes::from_static(b"body"));
        until(|| disk.stats().items == 3).await;
        assert_eq!(mode("e@f"), 0);
        disk.set_file_mode(None);
        assert_eq!(disk.mode(), None);

        let closed = Arc::downgrade(&disk);
        drop(disk);
        until(|| closed.strong_count() == 0).await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stats_count_writes_and_evictions() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-disk-stats-{}", std::process::id()));
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        disk.offer("a@b", posted(0, 4), Bytes::from_static(b"body"));
        for _ in 0..500 {
            let stats = disk.stats();
            if stats.items == 1 && !stats.indexing {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let stats = disk.stats();
        assert!(!stats.indexing);
        assert_eq!((stats.items, stats.written), (1, stats.bytes));

        disk.set_limits(0, 3600);
        disk.evict().await;
        let after = disk.stats();
        assert_eq!((after.items, after.evicted), (0, stats.written));
        let closed = Arc::downgrade(&disk);
        drop(disk);
        until(|| closed.strong_count() == 0).await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    const ARTICLE: u64 = 100_000;

    async fn settled(disk: &Arc<Disk>, items: u64) {
        until(|| disk.stats().items == items).await;
    }

    /// Writes `names` oldest first, one article each.
    async fn write(disk: &Arc<Disk>, names: &[&str]) {
        let held = disk.stats().items;
        for (at, name) in names.iter().enumerate() {
            disk.offer(name, posted(0, ARTICLE), Bytes::from(vec![0; 100_000]));
            settled(disk, held + at as u64 + 1).await;
        }
        // Recency is in whole seconds, so the order of these writes is set by hand.
        let mut index = disk.lock();
        for (at, name) in names.iter().enumerate() {
            let used = now() - 100 + at as u64;
            index.entries.get_mut(&key(name)).unwrap().used = used;
        }
    }

    fn held(disk: &Disk, names: &[&str]) -> Vec<bool> {
        let index = disk.lock();
        names
            .iter()
            .map(|n| index.entries.contains_key(&key(n)))
            .collect()
    }

    async fn open_empty(name: &str) -> (Arc<Disk>, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-edge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
            .await
            .unwrap();
        until(|| !disk.stats().indexing).await;
        (disk, dir)
    }

    #[tokio::test]
    async fn eviction_takes_normal_entries_first_and_edge_entries_over_their_budget() {
        let (disk, dir) = open_empty("order").await;
        // Oldest first: the edge articles are the oldest of all.
        let names = ["e1@x", "e2@x", "pn@x", "n1@x", "n2@x"];
        write(&disk, &names).await;
        let file = disk.stats().bytes / 5;
        disk.set_edge_limit(file * 10);
        disk.add_edge(1, [key("e1@x"), key("e2@x"), key("pn@x")]);
        disk.set_pinned([key("pn@x")].into());
        assert_eq!(
            disk.stats().edge_items,
            2,
            "a pinned article counts as pinned"
        );

        // Room for four: the oldest normal entry goes, no edge entry.
        disk.set_limits(file * 45 / 10, 3600);
        disk.evict().await;
        assert_eq!(held(&disk, &names), [true, true, true, false, true]);

        // Room for the pin and one more: every normal entry goes first, then edge ones.
        disk.set_limits(file * 23 / 10, 3600);
        disk.evict().await;
        assert_eq!(held(&disk, &names), [false, true, true, false, false]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn the_edge_class_stays_within_its_budget_and_is_spared_by_age() {
        let (disk, dir) = open_empty("budget").await;
        let names = ["e1@x", "e2@x", "e3@x", "ol@x"];
        write(&disk, &names).await;
        let file = disk.stats().bytes / 4;
        disk.add_edge(1, [key("e1@x"), key("e2@x"), key("e3@x")]);
        disk.set_edge_limit(file * 25 / 10);
        // Everything is older than an age of one second.
        disk.set_limits(1 << 30, 1);
        disk.evict().await;
        assert_eq!(held(&disk, &names), [false, true, true, false]);

        // Off, the class is nothing special.
        disk.set_edge_limit(0);
        disk.evict().await;
        assert_eq!(held(&disk, &names), [false; 4]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_full_edge_class_leaves_room_for_what_is_playing() {
        let (disk, dir) = open_empty("room").await;
        let names = ["e1@x", "e2@x", "e3@x", "e4@x", "n1@x"];
        write(&disk, &names).await;
        let file = disk.stats().bytes / 5;
        disk.add_edge(1, [key("e1@x"), key("e2@x"), key("e3@x"), key("e4@x")]);
        disk.set_edge_limit(file * 10);
        disk.set_limits(file * 45 / 10, 3600);
        disk.evict().await;
        assert_eq!(held(&disk, &names), [false, true, true, true, true]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn an_article_of_two_files_stays_until_both_leave() {
        let (disk, dir) = open_empty("shared").await;
        write(&disk, &["a@x"]).await;
        disk.add_edge(1, [key("a@x")]);
        disk.add_edge(2, [key("a@x")]);
        disk.remove_edge_owners(&[2].into());
        assert_eq!(disk.stats().edge_items, 1);
        assert_eq!(disk.edge_owners(), [1].into());
        disk.add_edge(1, []);
        assert_eq!(disk.stats().edge_items, 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn unpinning_an_edge_article_trims_the_class_at_once() {
        let (disk, dir) = open_empty("unpin-edge").await;
        let names = ["e1@x", "e2@x"];
        write(&disk, &names).await;
        let file = disk.stats().bytes / 2;
        disk.set_pinned([key("e1@x")].into());
        disk.add_edge(1, names.map(key));
        disk.set_edge_limit(file * 15 / 10);
        disk.set_pinned(HashSet::new());
        until(|| disk.stats().items == 1).await;
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn the_edge_class_survives_a_restart_and_a_damaged_sidecar_is_ignored() {
        let (disk, dir) = open_empty("restart").await;
        write(&disk, &["edge@x"]).await;
        disk.add_edge(7, [key("edge@x")]);
        until(|| {
            std::fs::read_to_string(dir.join(EDGE_FILE)).is_ok_and(|text| text.lines().count() == 1)
        })
        .await;
        let reopen = async |disk: Arc<Disk>| {
            drop(disk);
            until(|| owner(&owners(), &dir.canonicalize().unwrap()).is_none()).await;
            let disk = Disk::open(dir.clone(), 1 << 30, 3600, None, 0)
                .await
                .unwrap();
            until(|| !disk.stats().indexing).await;
            disk
        };
        let disk = reopen(disk).await;
        assert_eq!(disk.edge_owners(), [7].into());

        std::fs::write(dir.join(EDGE_FILE), "not a line\nzz 1\n").unwrap();
        let disk = reopen(disk).await;
        assert!(disk.edge_owners().is_empty());
        assert_eq!(disk.stats().items, 1);
        std::fs::remove_dir_all(dir).ok();
    }
}
