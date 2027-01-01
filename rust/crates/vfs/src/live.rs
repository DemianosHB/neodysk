//! Replace the entire reader, including decrypted bytes, at a publication boundary.

use std::collections::BTreeSet;
use std::future::Future;
use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio::sync::watch;

use infinidysk_core::{BlobId, FileMeta, ItemId, ItemKind, blob, media, trace::Trace, wait::Watch};
use infinidysk_db::{Db, Item};
use infinidysk_nntp::Client;
use infinidysk_stream::{Access, Budget, Cache, Gaps, GeometryCache, Report};

use crate::voids::VoidReader;
use crate::{Error, FaultReport, GapEntries, ReadAhead, ReadVersion, Reader, pace::PaceOptions};

type Loading = Pin<Box<dyn Future<Output = io::Result<Reader>> + Send>>;
pub(crate) type Reload = Arc<dyn Fn(ReadVersion) -> Loading + Send + Sync>;
/// Rebuilds the reader for another item mid-stream (release failover, #61).
pub(crate) type ReloadItem =
    Arc<dyn Fn(ItemId) -> Pin<Box<dyn Future<Output = io::Result<Swap>> + Send>> + Send + Sync>;
type Changed = Pin<Box<dyn Future<Output = ()> + Send>>;

/// What a failover swap installs: a reader for the new item, its fence version and size.
pub(crate) struct Swap {
    pub reader: Reader,
    pub version: ReadVersion,
    pub size: u64,
}

/// The inbox a failover swap target arrives on, with the reloader for the new item.
pub(crate) struct FailoverInbox {
    pub rx: watch::Receiver<Option<ItemId>>,
    pub reload: ReloadItem,
    /// Where the reader stands; shared with [`crate::Vfs::read_position`] (#742).
    pub position: Arc<AtomicU64>,
}

/// What a reader holds of its failover registration: the inbox and the shared read position.
#[derive(Clone)]
pub struct FailoverTap {
    pub(crate) rx: watch::Receiver<Option<ItemId>>,
    pub(crate) position: Arc<AtomicU64>,
}

impl std::ops::Deref for FailoverTap {
    type Target = watch::Receiver<Option<ItemId>>;

    fn deref(&self) -> &Self::Target {
        &self.rx
    }
}

impl std::ops::DerefMut for FailoverTap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.rx
    }
}

/// The registry side of a [`FailoverTap`]: the sender swap targets go through.
pub(crate) struct FailoverSlot {
    pub tx: watch::Sender<Option<ItemId>>,
    pub position: Arc<AtomicU64>,
}

impl FailoverSlot {
    pub(crate) fn new() -> Self {
        Self {
            tx: watch::channel(None).0,
            position: Arc::new(AtomicU64::new(0)),
        }
    }
}

/// A release a direct-play failover swaps an open adhoc stream to: its metadata is held in
/// memory, so the swap needs no item in the database (#660).
pub(crate) struct AdhocSwap {
    pub meta: Arc<FileMeta>,
    pub name: String,
    pub geometry: Option<(Arc<GeometryCache>, String)>,
    /// When it was registered: a target no reader took within [`SWAP_TARGET_TTL`] is dropped.
    pub registered: std::time::Instant,
}

/// How long an unclaimed swap target is kept: a reader that closed right after the swap was
/// announced never takes it.
pub(crate) const SWAP_TARGET_TTL: std::time::Duration = std::time::Duration::from_mins(10);

/// The adhoc swap targets registered by [`crate::Vfs::adhoc_swap_target`], by their id.
pub(crate) type AdhocSwaps = Arc<Mutex<std::collections::HashMap<ItemId, AdhocSwap>>>;

/// The existing open options, reused when an item revision changes or the failover
/// swaps to another release (#61).
#[derive(Clone)]
pub(crate) struct Opened {
    pub db: Db,
    pub item: Item,
    pub client: Arc<Client>,
    pub budget: Budget,
    pub cache: Option<Arc<Cache>>,
    pub read_ahead: ReadAhead,
    pub read_ahead_repair: Option<u32>,
    pub read_ahead_hedges: u32,
    /// Connections this file may use at once; 0 is unlimited (#569).
    pub max_connections: u32,
    pub trace: Option<Arc<Trace>>,
    pub report: Option<FaultReport>,
    pub gaps: Option<(GapEntries, bool)>,
    /// The healed-geometry cache and this file's key in it; only adhoc opens set it.
    pub geometry: Option<(Arc<GeometryCache>, String)>,
    pub watch: Option<Arc<Watch>>,
    pub fences: crate::fence::Fences,
    pub failover: Option<FailoverTap>,
    /// The in-memory swap targets a failover may name instead of a database item; only
    /// adhoc opens set it (#660).
    pub swaps: Option<AdhocSwaps>,
    /// Bulk work that must never take a permit or lane a player waits for (#473).
    pub bulk: bool,
    /// Serve only articles that decoded and matched their posted CRC, never a partial
    /// body: bytes a FUSE reader takes can stay in the kernel page cache.
    pub whole_articles: bool,
    /// Player-facing HTTP reads pace bounded ranges and carry progress between them.
    pub paced_read_ahead: Option<PaceOptions>,
    /// Also told every zero-filled segment of this read, next to the repair report: a
    /// direct stream checks that its first bytes are the release's own (#526).
    pub observer: Option<Report>,
}

impl Opened {
    /// [`Self::build_plain`], and for a Matroska file that may be filled, its gaps served
    /// as `Void` elements (#1373).
    fn build(
        &self,
        meta: &Arc<FileMeta>,
        source: Option<(BlobId, i64)>,
        version: Option<&ReadVersion>,
    ) -> Result<Reader, Error> {
        let reader = self.build_plain(meta, source, version)?;
        let Some((entries, tolerance)) =
            self.gaps.as_ref().filter(|_| rewritable(meta, &self.item))
        else {
            return Ok(reader);
        };
        let gaps = gaps(entries, &self.item, meta, version, *tolerance);
        let mut around = self.clone();
        around.read_ahead = ReadAhead::Fixed(SURROUNDINGS_READ_AHEAD);
        around.read_ahead_repair = None;
        around.trace = None;
        around.watch = None;
        around.observer = None;
        around.paced_read_ahead = None;
        around.failover = None;
        around.swaps = None;
        around.bulk = false;
        let (around_meta, around_version) = (Arc::clone(meta), version.cloned());
        let surroundings = Arc::new(move || {
            around
                .build_plain(&around_meta, source, around_version.as_ref())
                .map(Reader::uncounted)
        });
        Ok(Reader::Voids(Box::new(VoidReader::new(
            reader,
            surroundings,
            gaps,
            meta.size(),
            self.item.id,
        ))))
    }

    fn build_plain(
        &self,
        meta: &Arc<FileMeta>,
        source: Option<(BlobId, i64)>,
        version: Option<&ReadVersion>,
    ) -> Result<Reader, Error> {
        let report = self.report.as_ref().map(|report| {
            let (report, id) = (Arc::clone(report), self.item.id);
            let version = version.cloned();
            Arc::new(move |index, fault| {
                if version.as_ref().is_none_or(ReadVersion::is_current) {
                    report(id, version.clone(), index, fault);
                }
            }) as Report
        });
        let report = match (report, self.observer.as_ref()) {
            (Some(report), Some(observer)) => {
                let observer = Arc::clone(observer);
                Some(Arc::new(move |index, fault| {
                    report(index, fault);
                    observer(index, fault);
                }) as Report)
            }
            (report, None) => report,
            (None, Some(observer)) => Some(Arc::clone(observer)),
        };
        let reader = Reader::with_read_ahead(
            meta,
            source,
            &self.client,
            &self.budget,
            self.cache.as_ref(),
            self.read_ahead,
            self.read_ahead_repair,
            self.read_ahead_hedges,
            self.max_connections,
            self.trace.as_ref(),
            report.as_ref(),
        )?;
        let reader = if self.bulk {
            reader.with_bulk()
        } else {
            reader
        };
        let reader = if let Some(version) = version {
            let scope = Arc::new((version.clone(), Arc::clone(meta)));
            let access: Access = Arc::new(move |id| {
                let scope = Arc::clone(&scope);
                Box::pin(async move { scope.0.access(id).await })
            });
            reader.with_access(access)
        } else {
            reader
        };
        let reader = match &self.paced_read_ahead {
            Some(options) if !self.bulk && self.gaps.is_some() => {
                let geometry = self.geometry.as_ref().map(|(_, key)| key.as_str());
                let pace = options.for_file(&self.item, meta, source, geometry);
                reader.with_paced_read_ahead(Some(&pace))
            }
            _ => reader,
        };
        let reader = if let Some((entries, tolerance)) = &self.gaps {
            let gaps = gaps(entries, &self.item, meta, version, *tolerance);
            if let Some((cache, key)) = &self.geometry {
                // Seed the posted geometry measured for this file before, and share
                // this reader's quorum measurements back, so the next adhoc open of
                // the same file starts healed (#358, #360).
                gaps.share_geometry(cache, key);
            }
            reader
                .with_filler(meta, &self.item.name)
                .with_gaps(gaps)
                .with_item(self.item.id)
        } else {
            reader.into_strict()
        };
        let reader = if self.whole_articles {
            reader.with_whole_articles()
        } else {
            reader
        };
        Ok(match &self.watch {
            Some(watch) => reader.with_watch(Arc::clone(watch)),
            None => reader,
        })
    }

    /// A plain reader without `version`; with it, one that follows repair publications
    /// and, when a failover inbox is set, swaps to another release mid-stream (#61).
    pub(crate) fn reader(
        self,
        meta: &Arc<FileMeta>,
        source: Option<(BlobId, i64)>,
        version: Option<ReadVersion>,
    ) -> Result<Reader, Error> {
        let reader = self.build(meta, source, version.as_ref())?;
        let Some(version) = version else {
            return Ok(reader);
        };
        let size = meta.size();
        let opened = Arc::new(self);
        // The item the open reader currently serves; a failover swap replaces it, and
        // revision reloads then follow the new item.
        let current = Arc::new(Mutex::new((opened.item.id, opened.item.clone())));
        let reload: Reload = {
            let opened = Arc::clone(&opened);
            let current = Arc::clone(&current);
            Arc::new(move |version| {
                let opened = Arc::clone(&opened);
                let current = Arc::clone(&current);
                Box::pin(async move {
                    let result = async {
                        loop {
                            let (item_id, snapshot) = current
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .clone();
                            let item = opened
                                .db
                                .item(item_id)
                                .await?
                                .ok_or(Error::Corrupt("open file was removed"))?;
                            if item.size != snapshot.size
                                || item.kind != snapshot.kind
                                || item.nzb_blob != snapshot.nzb_blob
                            {
                                return Err(Error::Corrupt("open file identity changed"));
                            }
                            let mut current_opened = (*opened).clone();
                            current_opened.item = item.clone();
                            current_opened.failover = None;
                            let metadata = item
                                .meta_blob
                                .ok_or(Error::Corrupt("file has no metadata"))?;
                            let (fresh_source, raw) = if let Some(nzb) = item.nzb_blob {
                                let (generation, raw) = opened
                                    .db
                                    .repair_metadata(item.id, metadata, nzb)
                                    .await?
                                    .ok_or(Error::Corrupt(
                                        "repair source changed while refreshing file",
                                    ))?;
                                if source.is_some_and(|expected| expected != (nzb, generation)) {
                                    return Err(Error::Corrupt("open file source changed"));
                                }
                                (Some((nzb, generation)), raw)
                            } else {
                                (
                                    None,
                                    opened
                                        .db
                                        .blob(metadata)
                                        .await?
                                        .ok_or(Error::Corrupt("metadata blob is missing"))?,
                                )
                            };
                            let meta = Arc::new(blob::decode_meta(&raw)?);
                            if meta.size() != snapshot.size.unwrap_or(0) {
                                return Err(Error::Corrupt("open file size changed"));
                            }
                            if !version.track(item.nzb_blob, &meta).await {
                                if !version.is_current() {
                                    return Err(Error::Corrupt(
                                        "file revision changed during reload",
                                    ));
                                }
                                continue;
                            }
                            return current_opened.build(&meta, fresh_source, Some(&version));
                        }
                    }
                    .await;
                    result.map_err(io::Error::other)
                })
            })
        };
        let failover = opened.failover.as_ref().map(|tap| {
            let (rx, position) = (tap.rx.clone(), Arc::clone(&tap.position));
            let reload: ReloadItem = {
                let opened = Arc::clone(&opened);
                let current = Arc::clone(&current);
                Arc::new(move |next: ItemId| {
                    let opened = Arc::clone(&opened);
                    let current = Arc::clone(&current);
                    Box::pin(async move {
                        let result = async {
                            // A direct-play stream swaps to a release held in memory: no
                            // item in the database, no queue import (#660).
                            let adhoc = opened.swaps.as_ref().and_then(|swaps| {
                                swaps
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .remove(&next)
                            });
                            if let Some(target) = adhoc {
                                let item = crate::adhoc_item(next, &target.meta, &target.name);
                                let version = opened.fences.get(next).version();
                                let size = target.meta.size();
                                let mut swapped = (*opened).clone();
                                swapped.item = item.clone();
                                swapped.failover = None;
                                swapped.swaps = None;
                                swapped.geometry = target.geometry;
                                let reader = swapped.build(&target.meta, None, Some(&version))?;
                                *current.lock().unwrap_or_else(PoisonError::into_inner) =
                                    (next, item);
                                return Ok(Swap {
                                    reader,
                                    version,
                                    size,
                                });
                            }
                            let item = opened
                                .db
                                .item(next)
                                .await?
                                .ok_or(Error::Corrupt("failover target is gone"))?;
                            if item.kind == ItemKind::Directory {
                                return Err(Error::Corrupt("failover target is a directory"));
                            }
                            let (reader, version, size, swapped_item) = {
                                let opening =
                                    crate::open_item(&opened.db, &opened.fences, None, true, &item)
                                        .await?;
                                let size = opening.meta.size();
                                let version = opening
                                    .version
                                    .clone()
                                    .ok_or(Error::Corrupt("failover target is not coordinated"))?;
                                // The swapped-in reader reports faults under the new item.
                                let mut swapped = (*opened).clone();
                                swapped.item = opening.item.clone();
                                swapped.failover = None;
                                let reader =
                                    swapped.build(&opening.meta, opening.source, Some(&version))?;
                                (reader, version, size, opening.item)
                            };
                            *current.lock().unwrap_or_else(PoisonError::into_inner) =
                                (next, swapped_item);
                            Ok(Swap {
                                reader,
                                version,
                                size,
                            })
                        }
                        .await;
                        result.map_err(io::Error::other)
                    })
                })
            };
            FailoverInbox {
                rx,
                reload,
                position,
            }
        });
        Ok(Reader::Live(Box::new(
            LiveReader::new(reader, version, size, reload).with_failover(failover),
        )))
    }
}

/// What the reader of a gap's surroundings fetches ahead of itself.
const SURROUNDINGS_READ_AHEAD: u64 = 4 << 20;

/// A Matroska file whose offsets are the posted bytes', with sizes that can be trusted:
/// not a compressed or encrypted member.
fn rewritable(meta: &FileMeta, item: &Item) -> bool {
    let named = item.name.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("mkv") || ext.eq_ignore_ascii_case("webm")
    });
    named
        && match meta {
            FileMeta::Nzb(file) => file.segments.sizes_trusted,
            FileMeta::Multipart(file) => {
                file.crypt.is_none() && file.parts.iter().all(|p| p.segments.sizes_trusted)
            }
            FileMeta::Archive(_) | FileMeta::Sliced(_) => false,
        }
}

fn gaps(
    entries: &GapEntries,
    item: &Item,
    meta: &FileMeta,
    version: Option<&ReadVersion>,
    tolerance: bool,
) -> Arc<Gaps> {
    let mut all = entries.lock().unwrap_or_else(PoisonError::into_inner);
    if !version.is_none_or(ReadVersion::is_current) {
        return Arc::default();
    }
    all.retain(|_, (saved, gaps)| {
        Arc::strong_count(gaps) > 1
            || (saved.as_ref().is_none_or(ReadVersion::is_current) && !gaps.stale())
    });
    let (saved, gaps) = all
        .entry(item.id)
        .or_insert_with(|| (version.cloned(), Arc::default()));
    let same = match (&*saved, version) {
        (None, None) => true,
        (Some(saved), Some(version)) => saved.same(version),
        _ => false,
    };
    if !same {
        // Detached CRC checks may still write to the previous revision's holes.
        *saved = version.cloned();
        *gaps = Arc::default();
    }
    let gaps = Arc::clone(gaps);
    drop(all);
    let parts = meta.segment_lists();
    let (mut known, mut base) = (BTreeSet::new(), 0);
    for part in parts {
        // An index past its own run would name another run's segment, or none.
        let flat = |index: &u32| part.holds(*index).then(|| base + *index as usize);
        known.extend(part.missing.iter().chain(&part.corrupt).filter_map(flat));
        base += part.items.len();
    }
    let budget =
        tolerance && matches!(meta, FileMeta::Nzb(_)) && media::is_gap_tolerant(&item.name);
    gaps.refresh(known, budget);
    gaps
}

/// An open file keeps its cursor while replacing all buffered source data.
pub struct LiveReader {
    inner: Option<Reader>,
    version: ReadVersion,
    changed: Changed,
    reload: Reload,
    loading: Option<Loading>,
    failover: Option<FailoverInbox>,
    swapping: Option<Pin<Box<dyn Future<Output = io::Result<Swap>> + Send>>>,
    pos: u64,
    /// Mirrors `pos` for [`crate::Vfs::read_position`] (#742).
    shared_pos: Option<Arc<AtomicU64>>,
    size: u64,
    positioned: bool,
    end: Option<u64>,
    /// A failover swapped in a release of another length: this response cannot keep its
    /// announced length, so every read now fails (#526).
    swapped_length: bool,
    // Only for readers that hold no lease, so waiting cannot hold up a writer.
    settle: bool,
    settling: Option<Changed>,
}

impl LiveReader {
    pub(crate) fn new(reader: Reader, version: ReadVersion, size: u64, reload: Reload) -> Self {
        Self {
            inner: Some(reader),
            changed: Box::pin(version.clone().changed()),
            version,
            reload,
            loading: None,
            failover: None,
            swapping: None,
            pos: 0,
            shared_pos: None,
            size,
            positioned: true,
            end: None,
            swapped_length: false,
            settle: false,
            settling: None,
        }
    }

    /// The length of the release this reader serves now. A healed reader knows the
    /// measured one, also when the measurement landed after the response began; every
    /// other reader's length is its metadata's (#946).
    fn current_len(&self) -> u64 {
        self.inner
            .as_ref()
            .and_then(Reader::effective_len)
            .unwrap_or(self.size)
    }

    /// Listens for a mid-stream release failover swap (#61).
    pub(crate) fn with_failover(mut self, failover: Option<FailoverInbox>) -> Self {
        self.shared_pos = failover.as_ref().map(|f| Arc::clone(&f.position));
        self.failover = failover;
        self
    }

    /// For readers that hold no read lease between reads: a blocked revision waits
    /// for its active publication to end before failing.
    pub(crate) fn settle_publications(&mut self) {
        self.settle = true;
    }

    fn publish_pos(&self) {
        if let Some(shared) = &self.shared_pos {
            shared.store(self.pos, Ordering::Relaxed);
        }
    }

    pub(crate) fn set_end(&mut self, end: u64) {
        self.end = Some(end);
        if let Some(reader) = &mut self.inner {
            reader.set_end(end);
        }
    }

    fn reader(&mut self) -> io::Result<Pin<&mut Reader>> {
        self.inner
            .as_mut()
            .map(Pin::new)
            .ok_or_else(|| io::Error::other("file reader is being refreshed"))
    }

    fn finish_read(
        &mut self,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
        before: usize,
        result: Poll<io::Result<()>>,
    ) -> Poll<io::Result<()>> {
        // A publication that failed after commit while this read ran leaves old bytes unsafe.
        if result.is_ready() && self.version.blocked() {
            buf.set_filled(before);
            self.inner = None;
            return Poll::Ready(Err(io::Error::other(
                "repair publication needs reconciliation",
            )));
        }
        if result.is_ready() && !self.version.is_current() {
            buf.set_filled(before);
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.pos += (buf.filled().len() - before) as u64;
        self.publish_pos();
        result
    }

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.swapped_length {
            return Poll::Ready(Err(io::Error::other(
                "the failover release has another length, so this read ends",
            )));
        }
        // A later publication can arm the item as the awaited one ends; wait for it too.
        while self.settle && self.version.blocked() {
            if self.settling.is_none() {
                let Some(mut done) = self.version.publication() else {
                    break;
                };
                self.settling = Some(Box::pin(async move {
                    let _ = done.wait_for(|done| *done).await;
                }));
            }
            if let Some(settling) = &mut self.settling {
                ready!(settling.as_mut().poll(cx));
                self.settling = None;
            }
        }
        if self.version.blocked() {
            return Poll::Ready(Err(io::Error::other(
                "repair publication needs reconciliation",
            )));
        }
        // A mid-stream release failover (#61) swaps the whole source at the current
        // cursor, as long as the new release has the same length.
        if let Some(inbox) = &mut self.failover {
            loop {
                if !inbox.rx.has_changed().unwrap_or(false) {
                    break;
                }
                if let Some(next) = *inbox.rx.borrow_and_update() {
                    self.loading = None;
                    self.swapping = Some((inbox.reload)(next));
                }
            }
        }
        if let Some(swapping) = &mut self.swapping {
            match swapping.as_mut().poll(cx) {
                Poll::Ready(Ok(swap)) => {
                    self.swapping = None;
                    // The response announced a length and an ETag for the release it
                    // opened. A release of another length cannot be served under that
                    // claim: the body would end short or run past it, so the read ends
                    // and the client's next request gets a coherent entity with the new
                    // ETag (#526). A release of the same length keeps the stream going
                    // from the cursor (#61).
                    // Both lengths are the effective ones: a healed reader's measured
                    // length, not the NZB's claim, so two releases of the same claimed
                    // size but another real length do not splice (#946). The response
                    // also promised its `end`: a release shorter than that cannot keep it.
                    let next_len = swap.reader.effective_len().unwrap_or(swap.size);
                    if next_len != self.current_len() || self.end.is_some_and(|end| end > next_len)
                    {
                        self.swapped_length = true;
                        self.inner = None;
                        self.loading = None;
                        return Poll::Ready(Err(io::Error::other(
                            "the failover release has another length, so this read ends",
                        )));
                    }
                    self.inner = Some(swap.reader);
                    self.version = swap.version;
                    self.changed = Box::pin(self.version.clone().changed());
                    self.size = next_len;
                    self.positioned = false;
                    if let Some(end) = self.end {
                        self.reader()?.set_end(end);
                    }
                }
                // The swap target could not be opened; the current release keeps serving.
                Poll::Ready(Err(_)) => {
                    self.swapping = None;
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                Poll::Pending => return Poll::Pending,
            }
        }
        // Register even when the underlying fetch is pending, so retirement wakes it.
        // A completed notification is replaced, never polled again.
        while self.changed.as_mut().poll(cx).is_ready() || !self.version.is_current() {
            self.inner = None;
            self.loading = None;
            self.version = self.version.latest();
            self.changed = Box::pin(self.version.clone().changed());
        }
        if self.inner.is_none() {
            let loading = self
                .loading
                .get_or_insert_with(|| (self.reload)(self.version.clone()));
            let result = ready!(loading.as_mut().poll(cx));
            self.loading = None;
            // A superseded reload's result, even an error, is retried at the new revision.
            if !self.version.is_current() {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            let mut reader = result?;
            if let Some(end) = self.end {
                reader.set_end(end);
            }
            self.inner = Some(reader);
            self.positioned = false;
        }
        if !self.positioned {
            let pos = self.pos;
            self.reader()?.start_seek(SeekFrom::Start(pos))?;
            self.positioned = true;
        }
        ready!(self.reader()?.poll_complete(cx))?;
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for LiveReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.poll_ready(cx))?;
        let before = buf.filled().len();
        let result = this.reader()?.poll_read(cx, buf);
        this.finish_read(cx, buf, before, result)
    }
}

impl AsyncSeek for LiveReader {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let this = self.get_mut();
        let pos = match position {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(by) => this.pos.checked_add_signed(by),
            SeekFrom::End(by) => this.current_len().checked_add_signed(by),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file seek"))?;
        this.pos = pos;
        this.publish_pos();
        this.positioned = false;
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        let this = self.get_mut();
        ready!(this.poll_ready(cx))?;
        Poll::Ready(Ok(this.pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fence::Fences;
    use infinidysk_core::trace::{Event, Step};
    use infinidysk_core::{ItemId, NzbFile, Segment as MetaSegment, Segments};
    use infinidysk_nntp::{Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_stream::Budget;
    use infinidysk_testkit::{Corpus, LoopbackServer};
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    use tokio::sync::Notify;

    #[tokio::test]
    async fn a_read_completed_during_retirement_discards_bytes_and_keeps_its_cursor() {
        struct Wakes(AtomicUsize);
        impl std::task::Wake for Wakes {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let registry = Fences::default();
        let fence = registry.get(ItemId::new());
        let reload: Reload =
            Arc::new(|_| Box::pin(async { Ok(Reader::Memory(Cursor::new(vec![3; 20]))) }));
        let mut reader = LiveReader::new(
            Reader::Memory(Cursor::new(vec![1; 20])),
            fence.version(),
            20,
            reload,
        );
        reader.seek(SeekFrom::Start(5)).await.unwrap();
        let mut bytes = [0; 6];
        let mut buf = ReadBuf::new(&mut bytes);
        buf.put_slice(&[9]);
        let before = buf.filled().len();
        let wakes = Arc::new(Wakes(AtomicUsize::new(0)));
        let waker = std::task::Waker::from(Arc::clone(&wakes));
        let mut cx = Context::from_waker(&waker);
        // Schedule retirement exactly between the inner read and its delivery.
        let completed = reader.reader().unwrap().poll_read(&mut cx, &mut buf);
        assert!(completed.is_ready());
        fence
            .write()
            .await
            .retire()
            .unwrap()
            .acknowledge_after(async { Ok(()) })
            .await
            .unwrap();
        assert!(
            reader
                .finish_read(&mut cx, &mut buf, before, completed)
                .is_pending()
        );
        assert_eq!(
            buf.filled(),
            &[9],
            "superseded bytes never reach the caller"
        );
        assert_eq!(wakes.0.load(Ordering::Relaxed), 1, "reload is scheduled");
        let mut fresh = [0; 3];
        reader.read_exact(&mut fresh).await.unwrap();
        assert_eq!(fresh, [3; 3]);
        assert_eq!(reader.stream_position().await.unwrap(), 8);
    }

    #[tokio::test]
    async fn another_retirement_cancels_a_pending_reload_without_losing_the_cursor() {
        let fence = Fences::default().get(ItemId::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let reload: Reload = Arc::new({
            let calls = Arc::clone(&calls);
            let started = Arc::clone(&started);
            move |_| {
                let first = calls.fetch_add(1, Ordering::Relaxed) == 0;
                let started = Arc::clone(&started);
                Box::pin(async move {
                    if first {
                        started.notify_one();
                        std::future::pending::<()>().await;
                    }
                    Ok(Reader::Memory(Cursor::new(vec![3; 20])))
                })
            }
        });
        let mut reader = LiveReader::new(
            Reader::Memory(Cursor::new(vec![1; 20])),
            fence.version(),
            20,
            reload,
        );
        reader.seek(SeekFrom::End(-9)).await.unwrap();
        let mut first = [0; 2];
        reader.read_exact(&mut first).await.unwrap();
        assert_eq!(first, [1; 2]);
        fence
            .write()
            .await
            .retire()
            .unwrap()
            .acknowledge_after(async { Ok(()) })
            .await
            .unwrap();
        let reading = tokio::spawn(async move {
            let mut bytes = [0; 3];
            reader.read_exact(&mut bytes).await.unwrap();
            (reader, bytes)
        });
        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .unwrap();
        fence
            .write()
            .await
            .retire()
            .unwrap()
            .acknowledge_after(async { Ok(()) })
            .await
            .unwrap();
        let (mut reader, bytes) = tokio::time::timeout(Duration::from_secs(1), reading)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, [3; 3]);
        assert_eq!(reader.stream_position().await.unwrap(), 16);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(reader.seek(SeekFrom::Current(-17)).await.is_err());
    }

    #[tokio::test]
    async fn a_rebuilt_player_reader_keeps_pacing_but_a_failover_item_starts_at_the_floor() {
        const ARTICLE: usize = 128 * 1024;
        const COUNT: usize = 600;
        let corpus = Corpus::generate(1025, COUNT, ARTICLE);
        let server = LoopbackServer::start(corpus.articles.clone())
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 4,
                pipeline_depth: 4,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(32),
        )
        .unwrap();
        let client = Arc::new(Client::new([Provider {
            pool,
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let meta = Arc::new(FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: corpus
                    .articles
                    .iter()
                    .map(|article| MetaSegment {
                        id: article.message_id.clone(),
                        size: u32::try_from(ARTICLE).unwrap(),
                        fallbacks: Vec::new(),
                    })
                    .collect(),
                sizes_trusted: true,
                ..Segments::default()
            },
            proof: None,
        }));
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let item = crate::adhoc_item(ItemId::new(), &meta, "member.bin");
        let options = crate::pace::PaceOptions::for_delivery(
            &crate::pace::Paces::default(),
            &crate::Origin {
                delivery: crate::Delivery::Play,
                client: "player".into(),
                player: None,
            },
        )
        .unwrap();
        let opened = Opened {
            db,
            item: item.clone(),
            client,
            budget: Budget::new(128 * 1024 * 1024),
            cache: None,
            read_ahead: ReadAhead::Fixed(256 * ARTICLE as u64),
            read_ahead_repair: None,
            read_ahead_hedges: 0,
            max_connections: 0,
            trace: None,
            report: None,
            gaps: Some((Arc::default(), true)),
            geometry: None,
            watch: None,
            fences: Fences::default(),
            failover: None,
            swaps: None,
            bulk: false,
            whole_articles: true,
            paced_read_ahead: Some(options),
            observer: None,
        };
        let read_opening = |opened: &Opened, meta: &Arc<FileMeta>, end: usize| {
            let trace = Arc::new(Trace::new(10_000));
            let mut opened = opened.clone();
            opened.trace = Some(Arc::clone(&trace));
            let mut reader = opened.build(meta, None, None).unwrap();
            reader.set_end(end as u64);
            (reader, trace)
        };
        let (mut first, first_trace) = read_opening(&opened, &meta, 256 * ARTICLE);
        first.seek(SeekFrom::Start(0)).await.unwrap();
        first.read_exact(&mut [0; 1]).await.unwrap();
        let floor = queued_len(&first_trace);
        let opening_floor = 8_000_000_usize.div_ceil(ARTICLE);
        assert!(
            (opening_floor..=opening_floor + 2).contains(&floor),
            "the player reader did not open at the floor: {floor}"
        );
        first
            .read_exact(&mut vec![0; 256 * ARTICLE - 1])
            .await
            .unwrap();
        drop(first);

        let (mut rebuilt, rebuilt_trace) = read_opening(&opened, &meta, 512 * ARTICLE);
        rebuilt
            .seek(SeekFrom::Start((256 * ARTICLE) as u64))
            .await
            .unwrap();
        rebuilt.read_exact(&mut [0; 1]).await.unwrap();
        let rebuilt_window = queued(&rebuilt_trace);
        assert_eq!(
            rebuilt_window,
            (256..512).collect::<Vec<_>>(),
            "a rebuild of the same file lost its full paced window"
        );
        drop(rebuilt);

        let mut swapped = opened.clone();
        swapped.item = crate::adhoc_item(ItemId::new(), &meta, "other.bin");
        let (mut failover, failover_trace) = read_opening(&swapped, &meta, 512 * ARTICLE);
        failover
            .seek(SeekFrom::Start((256 * ARTICLE) as u64))
            .await
            .unwrap();
        failover.read_exact(&mut [0; 1]).await.unwrap();
        assert!(
            (opening_floor..=opening_floor + 2).contains(&queued_len(&failover_trace)),
            "a failover to another item inherited the old file's window"
        );
    }

    fn queued(trace: &Trace) -> Vec<u32> {
        let mut segments: Vec<u32> = trace
            .records()
            .0
            .into_iter()
            .filter_map(|record| match record.event {
                Event::Segment {
                    segment,
                    step: Step::Queued,
                    hedge: false,
                } => Some(segment),
                _ => None,
            })
            .collect();
        segments.sort_unstable();
        segments.dedup();
        segments
    }

    fn queued_len(trace: &Trace) -> usize {
        queued(trace).len()
    }
}
