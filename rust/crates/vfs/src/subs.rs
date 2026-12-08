//! Virtual subtitle files (#192, #473): one extraction per track, shared by every reader
//! that asks for it while it runs, and persisted next to the disk cache. A repeat read is
//! served from disk with a known size, and the first one is not restarted when its client
//! gives up waiting.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Instant;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, ReadBuf};
use tokio::sync::mpsc;

use crate::SubtitleFile;
use crate::session::Handle;

/// Bytes of extracted tracks kept on disk before the oldest go.
const CAPACITY_BYTES: u64 = 512_000_000;
/// Bytes one read of the parent takes before its cues are pushed on.
const CHUNK: usize = 64 * 1024;
/// Bytes per MB, for the throughput an extraction logs.
const MB_PER_S: f64 = 1_000_000.0;

/// Identity of an extracted track. The parent's metadata blob and posted size pin its
/// bytes, so a repair that publishes a new revision reads and stores under a new key
/// instead of serving the old text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key(String);

impl Key {
    pub(crate) fn of(sub: &SubtitleFile) -> Self {
        let meta = sub
            .parent
            .meta_blob
            .map_or_else(|| "none".to_owned(), |blob| blob.to_string());
        Self(format!(
            "{}-{}-{meta}-{}",
            sub.parent.id,
            sub.ordinal,
            sub.parent.size.unwrap_or(0)
        ))
    }
}

/// One message of a running extraction, for every reader following it.
pub(crate) enum Message {
    /// The next bytes of the track, as the demuxer reaches them.
    Data(Arc<[u8]>),
    /// The track is complete (`Ok`) or the parent read failed.
    Done(Result<(), String>),
}

/// The result of one extraction, shared by its leader and every follower.
#[derive(Default)]
pub(crate) struct Extraction {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    bytes: Vec<u8>,
    followers: Vec<mpsc::UnboundedSender<Message>>,
    finished: Option<Result<(), String>>,
}

impl Extraction {
    /// Follows this extraction from the start: a late follower receives the bytes so far
    /// at once, then the rest as they arrive.
    fn follow(&self) -> mpsc::UnboundedReceiver<Message> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut state = self.lock();
        if !state.bytes.is_empty() {
            let _ = tx.send(Message::Data(Arc::from(state.bytes.as_slice())));
        }
        match &state.finished {
            Some(result) => {
                let _ = tx.send(Message::Done(result.clone()));
            }
            None => state.followers.push(tx),
        }
        rx
    }

    fn push(&self, chunk: &[u8]) {
        let mut state = self.lock();
        state.bytes.extend_from_slice(chunk);
        let data: Arc<[u8]> = Arc::from(chunk);
        state
            .followers
            .retain(|follower| follower.send(Message::Data(Arc::clone(&data))).is_ok());
    }

    pub(crate) fn finish(&self, result: &Result<(), String>) {
        let mut state = self.lock();
        state.finished = Some(result.clone());
        for follower in state.followers.drain(..) {
            let _ = follower.send(Message::Done(result.clone()));
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.lock().bytes.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The shared extraction a reader attaches to.
pub(crate) struct Attach {
    pub extraction: Arc<Extraction>,
    /// This caller starts the extraction; every other caller follows it.
    pub leader: bool,
}

/// Extracted tracks: the ones on disk, by key and size, and the ones running now.
pub(crate) struct Subtitles {
    /// `<performance.disk_cache_dir>/subtitles`; `None` when nothing is persisted.
    dir: Option<PathBuf>,
    /// Complete tracks on disk and their size.
    done: Mutex<HashMap<Key, u64>>,
    running: Mutex<HashMap<Key, Arc<Extraction>>>,
    started: AtomicU64,
}

impl Subtitles {
    /// Nothing persisted: every read extracts into a shared buffer and forgets it.
    pub(crate) fn disabled() -> Arc<Self> {
        Arc::new(Self {
            dir: None,
            done: Mutex::default(),
            running: Mutex::default(),
            started: AtomicU64::new(0),
        })
    }

    /// Persists extracted tracks under `cache_dir`/`subtitles`, adopting the ones a
    /// previous run left and sweeping them to [`CAPACITY_BYTES`].
    pub(crate) fn new(cache_dir: &Path) -> Arc<Self> {
        let dir = cache_dir.join("subtitles");
        let (dir, done) = match std::fs::create_dir_all(&dir) {
            Ok(()) => {
                let done = scan(&dir);
                sweep(&dir, &done);
                (Some(dir), done)
            }
            Err(error) => {
                tracing::warn!(
                    dir = %dir.display(),
                    reason = %error,
                    "subtitle cache unavailable, extracting on every read"
                );
                (None, HashMap::new())
            }
        };
        Arc::new(Self {
            dir,
            done: Mutex::new(done),
            running: Mutex::default(),
            started: AtomicU64::new(0),
        })
    }

    /// Bytes of the complete extraction of `key`, when it is on disk.
    pub(crate) fn size(&self, key: &Key) -> Option<u64> {
        lock(&self.done).get(key).copied()
    }

    /// The complete extraction of `key`, when it is on disk.
    pub(crate) async fn cached(&self, key: &Key) -> Option<Vec<u8>> {
        let path = self.path(key)?;
        self.size(key)?;
        match tokio::fs::read(&path).await {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    reason = %error,
                    "subtitle cache entry is unreadable, extracting again"
                );
                lock(&self.done).remove(key);
                None
            }
        }
    }

    /// Attaches to the extraction of `key`, starting one when nobody runs it.
    pub(crate) fn attach(self: &Arc<Self>, key: &Key) -> Attach {
        let mut running = lock(&self.running);
        if let Some(extraction) = running.get(key) {
            let attach = Attach {
                extraction: Arc::clone(extraction),
                leader: false,
            };
            drop(running);
            return attach;
        }
        let extraction = Arc::new(Extraction::default());
        running.insert(key.clone(), Arc::clone(&extraction));
        self.started.fetch_add(1, Ordering::Relaxed);
        drop(running);
        Attach {
            extraction,
            leader: true,
        }
    }

    /// Extractions started since the process began.
    pub(crate) fn started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }

    /// Feeds the follower that asked for a track.
    pub(crate) fn follower(extraction: &Arc<Extraction>) -> SharedSubtitles {
        SharedSubtitles::new(extraction.follow())
    }

    /// Reads the whole track out of `handle` into `extraction` as the demuxer produces
    /// it, then stores it and releases the followers. Runs on its own task, so a client
    /// that stops waiting does not stop the extraction (#473).
    pub(crate) async fn drive(
        self: Arc<Self>,
        key: Key,
        mut handle: Handle,
        extraction: Arc<Extraction>,
        path: String,
    ) {
        let started = Instant::now();
        tracing::info!(path = %path, "subtitle extraction started");
        let mut buf = vec![0u8; CHUNK];
        let result = loop {
            match handle.read(&mut buf).await {
                Ok(0) => break Ok(()),
                Ok(read) => extraction.push(&buf[..read]),
                Err(error) => break Err(error),
            }
        };
        let seconds = started.elapsed().as_secs_f64();
        match result {
            Ok(()) => {
                let bytes = extraction.bytes();
                let stored = self.store(&key, &bytes).await;
                let mb_per_s = if seconds > 0.0 {
                    f64::from(u32::try_from(bytes.len()).unwrap_or(u32::MAX)) / MB_PER_S / seconds
                } else {
                    0.0
                };
                tracing::info!(
                    path = %path,
                    bytes = bytes.len(),
                    seconds,
                    mb_per_s,
                    stored,
                    "subtitle extraction finished"
                );
                extraction.finish(&Ok(()));
            }
            Err(error) => {
                tracing::warn!(
                    path = %path,
                    reason = %error,
                    seconds,
                    "subtitle extraction failed"
                );
                extraction.finish(&Err(error.to_string()));
            }
        }
        self.release(&key);
    }

    /// Forgets a running extraction that never started, so the next reader tries again.
    pub(crate) fn release(&self, key: &Key) {
        lock(&self.running).remove(key);
    }

    /// Writes one complete track and adopts its size, so `PROPFIND` and `GET` report it.
    async fn store(&self, key: &Key, bytes: &[u8]) -> bool {
        let Some(path) = self.path(key) else {
            return false;
        };
        let partial = path.with_extension("part");
        if let Err(error) = tokio::fs::write(&partial, bytes).await {
            tracing::warn!(path = %path.display(), reason = %error, "could not cache a subtitle track");
            return false;
        }
        if let Err(error) = tokio::fs::rename(&partial, &path).await {
            tracing::warn!(path = %path.display(), reason = %error, "could not cache a subtitle track");
            let _ = tokio::fs::remove_file(&partial).await;
            return false;
        }
        lock(&self.done).insert(key.clone(), u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        true
    }

    fn path(&self, key: &Key) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        Some(dir.join(format!("{}.sub", key.0)))
    }
}

/// Locks `mutex`, ignoring a panic that poisoned it: every field it guards is rebuilt
/// from disk or replaced whole, so there is no half-written state to protect.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every entry a previous run stored, by key and size.
fn scan(dir: &Path) -> HashMap<Key, u64> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashMap::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let key = Key(name.strip_suffix(".sub")?.to_owned());
            let size = entry.metadata().ok()?.len();
            Some((key, size))
        })
        .collect()
}

/// Drops the oldest entries until the cache holds [`CAPACITY_BYTES`] again.
fn sweep(dir: &Path, done: &HashMap<Key, u64>) {
    let mut total: u64 = done.values().sum();
    if total <= CAPACITY_BYTES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut oldest: Vec<(std::time::SystemTime, PathBuf, u64)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            Some((
                meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                path,
                meta.len(),
            ))
        })
        .collect();
    oldest.sort_by_key(|(modified, _, _)| *modified);
    for (_, path, size) in oldest {
        if total <= CAPACITY_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

/// One reader of a track that is still being extracted: it serves the bytes as they
/// arrive, so the client's first cue is its own rather than the whole parent's.
pub struct SharedSubtitles {
    rx: mpsc::UnboundedReceiver<Message>,
    pending: Option<(Arc<[u8]>, usize)>,
}

impl SharedSubtitles {
    fn new(rx: mpsc::UnboundedReceiver<Message>) -> Self {
        Self { rx, pending: None }
    }
}

impl AsyncRead for SharedSubtitles {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if let Some((data, at)) = &mut this.pending {
                let left = data.len() - *at;
                if left > 0 {
                    let take = left.min(buf.remaining());
                    buf.put_slice(&data[*at..*at + take]);
                    *at += take;
                    return Poll::Ready(Ok(()));
                }
                this.pending = None;
            }
            match this.rx.poll_recv(cx) {
                Poll::Ready(Some(Message::Data(data))) => this.pending = Some((data, 0)),
                Poll::Ready(Some(Message::Done(Ok(()))) | None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Message::Done(Err(reason)))) => {
                    return Poll::Ready(Err(io::Error::other(reason)));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl AsyncSeek for SharedSubtitles {
    fn start_seek(self: std::pin::Pin<&mut Self>, position: io::SeekFrom) -> io::Result<()> {
        match position {
            io::SeekFrom::Current(0) => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a subtitle stream is not seekable until it is extracted",
            )),
        }
    }

    fn poll_complete(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(0))
    }
}
