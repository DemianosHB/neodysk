//! A mount's checked inode invalidation, called while item writers hold admission.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use infinidysk_core::ItemId;
use infinidysk_vfs::{ArmedWrites, ListingChange, Publication, WriteLease};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use super::{Handle, Inode, Inodes, ROOT, lock};

type Invalidate = Box<dyn Fn(Inode) -> BoxFuture<'static, io::Result<()>> + Send + Sync>;
type InvalidateEntry =
    Box<dyn Fn(Inode, OsString) -> BoxFuture<'static, io::Result<()>> + Send + Sync>;
type Handles = Arc<Mutex<std::collections::HashMap<u64, Handle>>>;

/// Top-level entries a tree-wide listing change touches, by name under the root.
const TREE_TOP: [&str; 3] = ["content", "completed-symlinks", ".ids"];

struct Mounted {
    send: Invalidate,
    send_entry: InvalidateEntry,
    inodes: Arc<Mutex<Inodes>>,
    handles: Handles,
    stopping: CancellationToken,
    /// Cancelled when this session ends or a remount replaces it.
    stopped: CancellationToken,
}

// The mount loop must confirm there is no kernel cache. A missing notifier
// alone (including a mount that has not registered yet) is not such evidence.
#[derive(Default)]
enum Session {
    #[default]
    Unknown,
    Offline,
    Ready(Arc<Mounted>),
}

/// One built-in mount, including remounts.
#[derive(Default)]
pub struct Invalidator {
    mounted: Mutex<Session>,
}

/// A session and its aliases captured before SQL publication, with writers retained.
#[must_use = "apply after publication, or abort if no bytes changed"]
pub struct Invalidation<'a> {
    registry: &'a Invalidator,
    mounted: Arc<Mounted>,
    aliases: BTreeSet<Inode>,
    writers: ArmedWrites<'a>,
}

impl Invalidator {
    pub(super) fn starting(&self) {
        let mut session = lock(&self.mounted);
        if matches!(*session, Session::Unknown) {
            *session = Session::Offline;
        }
    }

    /// Called with publication admission closed. A new session cannot have
    /// cached the old bytes because `ready()` precedes its first request.
    pub fn offline(&self) -> bool {
        matches!(*lock(&self.mounted), Session::Offline)
    }

    fn session(&self) -> io::Result<Arc<Mounted>> {
        match &*lock(&self.mounted) {
            Session::Ready(mount) if !mount.stopping.is_cancelled() => Ok(Arc::clone(mount)),
            _ => Err(unavailable()),
        }
    }

    pub(super) fn ready(
        &self,
        notify: infinidysk_fuse::notify::Notify,
        listings: broadcast::Receiver<ListingChange>,
        inodes: Arc<Mutex<Inodes>>,
        handles: Handles,
        stopping: CancellationToken,
    ) {
        let entry_notify = notify.clone();
        let mounted = Arc::new(Mounted {
            send: Box::new(move |inode| {
                let notify = notify.clone();
                Box::pin(async move { notify.invalid_inode(inode, 0, 0).await })
            }),
            send_entry: Box::new(move |parent, name| {
                let notify = entry_notify.clone();
                Box::pin(async move { notify.invalid_entry(parent, name).await })
            }),
            inodes,
            handles,
            stopping: stopping.clone(),
            stopped: CancellationToken::new(),
        });
        *lock(&self.mounted) = Session::Ready(Arc::clone(&mounted));
        tokio::spawn(watch_entries(mounted, listings, stopping));
    }

    pub(super) fn stopped(&self, inodes: &Arc<Mutex<Inodes>>) {
        let mut mounted = lock(&self.mounted);
        if let Session::Ready(mount) = &*mounted
            && Arc::ptr_eq(&mount.inodes, inodes)
        {
            mount.stopped.cancel();
            *mounted = Session::Offline;
        }
    }

    /// Capture before publication, after the writers drain old replies.
    /// A remount during publication must fail instead of acknowledging another session.
    pub fn prepare<'a>(&'a self, writers: &'a mut [WriteLease]) -> io::Result<Invalidation<'a>> {
        self.capture(writers)?.ok_or_else(unavailable)
    }

    /// Like `prepare`, but reads the session once: `None` when the mount loop
    /// confirmed it is offline. Admission is closed, so a later session cannot
    /// have cached the old bytes. A teardown after this read does not fail the
    /// plan: `block` and `finish` accept a confirmed offline mount.
    pub fn capture<'a>(
        &'a self,
        writers: &'a mut [WriteLease],
    ) -> io::Result<Option<Invalidation<'a>>> {
        let mounted = match &*lock(&self.mounted) {
            Session::Offline => return Ok(None),
            Session::Ready(mount) if !mount.stopping.is_cancelled() => Arc::clone(mount),
            _ => return Err(unavailable()),
        };
        let items: BTreeSet<_> = writers.iter().map(WriteLease::item).collect();
        let aliases = mounted.aliases(&items);
        Ok(Some(Invalidation {
            registry: self,
            mounted,
            aliases,
            writers: WriteLease::arm(writers),
        }))
    }
}

impl Invalidation<'_> {
    /// Arm before SQL. Failed or cancelled finalization leaves delivery closed.
    /// Also drops every alias's cached pages while the fence is closed, so a warm handle
    /// cannot serve old bytes from the kernel if the publication never finishes. On an
    /// error, do not commit; call `abort`.
    pub async fn block(&mut self) -> io::Result<()> {
        self.writers.block();
        match invalidate(self.registry, &self.mounted, &self.aliases).await {
            // The mount stopped after the snapshot; no kernel cache is left.
            Err(_) if self.registry.offline() => Ok(()),
            result => result,
        }
    }

    /// Release admission only when SQL did not commit and delivery bytes did not change.
    /// Never use this after an uncertain commit; reconcile with `apply` instead.
    pub fn abort(self) {
        self.writers.abort();
    }

    /// SQL may have committed. Retire once, even if later notifications fail.
    /// On shutdown, dropping the retired writes leaves delivery closed.
    /// Register the refresh before returning the future so a new request
    /// cannot restart the job between SQL completion and the first poll.
    pub fn finish(
        self,
        publication: &Publication,
        shutdown: &CancellationToken,
    ) -> io::Result<impl Future<Output = io::Result<()>>> {
        let Self {
            registry,
            mut mounted,
            mut aliases,
            writers,
        } = self;
        let refresh = async move {
            let mut delay = Duration::from_millis(250);
            let mut warned = false;
            loop {
                if let Ok(next) = registry.session()
                    && !Arc::ptr_eq(&mounted, &next)
                {
                    aliases = next.aliases(&publication.items().collect());
                    mounted = next;
                }
                // The kernel write runs on a blocking thread. A timeout can
                // check the session, but must not launch a second write.
                let mut batch = std::pin::pin!(send_batch(registry, &mounted, &aliases, None));
                loop {
                    let (error, retry) =
                        match tokio::time::timeout(REFRESH_TIMEOUT, &mut batch).await {
                            Ok(Ok(())) => return Ok(()),
                            Ok(Err(error)) => (error, true),
                            Err(_) => (
                                io::ErrorKind::TimedOut.into(),
                                current(registry, &mounted).is_err(),
                            ),
                        };
                    if registry.offline() {
                        return Ok(());
                    }
                    if !warned {
                        tracing::warn!(reason = %error, "repair publication is waiting for FUSE refresh");
                        warned = true;
                    }
                    if retry {
                        break;
                    }
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(5));
            }
        };
        let finalize = writers
            .retire()?
            .defer_refresh(publication)?
            .acknowledge_after(refresh);
        Ok(async move {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => Ok(()),
                result = finalize => result,
            }
        })
    }

    /// Retire reader buffers and invalidate every captured inode alias.
    /// An error or cancellation retains reconciliation state even if writers drop.
    pub async fn apply(self) -> io::Result<()> {
        let Self {
            registry,
            mounted,
            aliases,
            writers,
        } = self;
        writers
            .retire()?
            .acknowledge_after(invalidate(registry, &mounted, &aliases))
            .await
    }
}

/// How long one kernel notification may take before the refresh counts as stalled.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(5);

/// Each notification gets its own `REFRESH_TIMEOUT`, so a large alias batch
/// that keeps making progress does not fail; a stalled notification still does.
async fn invalidate(
    registry: &Invalidator,
    mounted: &Arc<Mounted>,
    aliases: &BTreeSet<Inode>,
) -> io::Result<()> {
    send_batch(registry, mounted, aliases, Some(REFRESH_TIMEOUT)).await
}

/// `limit` bounds each notification. Without it, the caller owns the timeout.
async fn send_batch(
    registry: &Invalidator,
    mounted: &Arc<Mounted>,
    aliases: &BTreeSet<Inode>,
    limit: Option<Duration>,
) -> io::Result<()> {
    for &inode in aliases {
        current(registry, mounted)?;
        let send = (mounted.send)(inode);
        let sent = match limit {
            Some(limit) => tokio::time::timeout(limit, send).await.map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "FUSE cache refresh timed out")
            })?,
            None => send.await,
        };
        // An evicted inode has no kernel pages left to invalidate.
        if let Err(error) = sent
            && error.raw_os_error() != Some(nix::libc::ENOENT)
        {
            return Err(error);
        }
    }
    current(registry, mounted)
}

fn current(registry: &Invalidator, mounted: &Arc<Mounted>) -> io::Result<()> {
    if !Arc::ptr_eq(&registry.session()?, mounted) {
        return Err(unavailable());
    }
    Ok(())
}

/// Invalidates kernel entries when a listing changes, so imports and deletions show up
/// without waiting out the entry TTL. Runs per session in the background, outside
/// request handlers and locks; invalidating a directory entry drops its cached subtree.
async fn watch_entries(
    mounted: Arc<Mounted>,
    mut listings: broadcast::Receiver<ListingChange>,
    stopping: CancellationToken,
) {
    loop {
        let change = tokio::select! {
            () = mounted.stopped.cancelled() => return,
            () = stopping.cancelled() => return,
            change = listings.recv() => change,
        };
        let entries: Vec<(Inode, OsString)> = match change {
            Ok(ListingChange::Nzbs) => vec![(ROOT, OsString::from("nzbs"))],
            Ok(ListingChange::Completed) => vec![(ROOT, OsString::from("completed-symlinks"))],
            Ok(ListingChange::Tree) => TREE_TOP
                .iter()
                .map(|name| (ROOT, OsString::from(*name)))
                .collect(),
            Err(broadcast::error::RecvError::Lagged(_)) => TREE_TOP
                .iter()
                .copied()
                .chain(["nzbs"])
                .map(|name| (ROOT, OsString::from(name)))
                .collect(),
            Ok(ListingChange::Items(items)) => {
                let table = lock(&mounted.inodes);
                items
                    .iter()
                    .filter_map(|(path, _)| entry_for(path, &table))
                    .collect()
            }
            Ok(ListingChange::Link(path)) => {
                let mut entries = {
                    let table = lock(&mounted.inodes);
                    entry_for(&path, &table).into_iter().collect::<Vec<_>>()
                };
                // The deleted link also lived under `/completed-symlinks`, whose mount
                // path the content path does not reveal.
                entries.push((ROOT, OsString::from("completed-symlinks")));
                entries
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        for (parent, name) in entries {
            if mounted.stopped.is_cancelled() || stopping.is_cancelled() {
                return;
            }
            // An entry the kernel never cached has nothing to invalidate.
            if let Err(error) = (mounted.send_entry)(parent, name.clone()).await
                && error.raw_os_error() != Some(nix::libc::ENOENT)
            {
                debug!(parent, name = %name.to_string_lossy(), reason = %error, "FUSE entry invalidation failed");
            }
        }
    }
}

/// The kernel entry a changed mount `path` lives under: its parent's inode and its name.
/// `None` when the parent was never looked up, so the kernel cannot hold the entry.
fn entry_for(path: &str, table: &Inodes) -> Option<(Inode, OsString)> {
    let (parent, name) = path.rsplit_once('/')?;
    if name.is_empty() {
        return None;
    }
    let parent = if parent.is_empty() { "/" } else { parent };
    let ino = *table.by_path.get(parent)?;
    Some((ino, OsString::from(name)))
}

impl Mounted {
    fn aliases(&self, items: &BTreeSet<ItemId>) -> BTreeSet<Inode> {
        let mut aliases: BTreeSet<_> = lock(&self.inodes)
            .owners
            .iter()
            .filter_map(|(&inode, fence)| items.contains(&fence.item()).then_some(inode))
            .collect();
        // A forgotten lookup can still have an open handle until release completes.
        aliases.extend(lock(&self.handles).values().filter_map(|handle| {
            match handle {
                Handle::File(file, attr)
                    if file
                        .fence
                        .as_ref()
                        .is_some_and(|fence| items.contains(&fence.item())) =>
                {
                    Some(attr.ino)
                }
                _ => None,
            }
        }));
        aliases
    }
}

fn unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "FUSE invalidation is unavailable",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinidysk_db::Db;
    use infinidysk_nntp::Client;
    use infinidysk_stream::Budget;
    use infinidysk_vfs::Vfs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    fn mounted(send: Invalidate, item: ItemId, vfs: &Vfs) -> Arc<Mounted> {
        Arc::new(Mounted {
            send,
            send_entry: Box::new(|_, _| Box::pin(async { Ok(()) })),
            inodes: Arc::new(Mutex::new(Inodes {
                next: 40,
                by_ino: std::collections::HashMap::new(),
                by_path: std::collections::HashMap::new(),
                owners: [
                    (11, vfs.read_fence(item)),
                    (22, vfs.read_fence(item)),
                    (33, vfs.read_fence(ItemId::new())),
                ]
                .into(),
            })),
            handles: Arc::default(),
            stopping: CancellationToken::new(),
            stopped: CancellationToken::new(),
        })
    }

    #[tokio::test]
    async fn listing_changes_invalidate_the_changed_entries() {
        let (tx, rx) = broadcast::channel(16);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mount = Arc::new(Mounted {
            send: Box::new(|_| Box::pin(async { Ok(()) })),
            send_entry: Box::new({
                let calls = Arc::clone(&calls);
                move |parent, name| {
                    let calls = Arc::clone(&calls);
                    Box::pin(async move {
                        lock(&calls).push((parent, name.to_string_lossy().into_owned()));
                        Ok(())
                    })
                }
            }),
            inodes: Arc::new(Mutex::new(Inodes {
                next: 40,
                by_ino: std::collections::HashMap::from([
                    (ROOT, ("/".into(), 1)),
                    (7, ("/content/tv".into(), 1)),
                ]),
                by_path: std::collections::HashMap::from([
                    ("/".into(), ROOT),
                    ("/content/tv".into(), 7),
                ]),
                owners: std::collections::HashMap::default(),
            })),
            handles: Arc::default(),
            stopping: CancellationToken::new(),
            stopped: CancellationToken::new(),
        });
        let task = tokio::spawn(watch_entries(
            Arc::clone(&mount),
            rx,
            CancellationToken::new(),
        ));
        tx.send(ListingChange::Items(
            vec![("/content/tv/new file".to_owned(), None)].into(),
        ))
        .unwrap();
        tx.send(ListingChange::Nzbs).unwrap();
        tx.send(ListingChange::Tree).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while lock(&calls).len() < 5 {
            assert!(
                std::time::Instant::now() < deadline,
                "entries were not invalidated: {:?}",
                *lock(&calls)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        mount.stopped.cancel();
        task.await.unwrap();
        assert_eq!(
            *lock(&calls),
            [
                (7, "new file".to_owned()),
                (ROOT, "nzbs".to_owned()),
                (ROOT, "content".to_owned()),
                (ROOT, "completed-symlinks".to_owned()),
                (ROOT, ".ids".to_owned()),
            ]
        );
    }

    #[test]
    fn entry_for_maps_a_changed_path_to_its_parents_entry() {
        let table = Inodes {
            next: 40,
            by_ino: std::collections::HashMap::from([(ROOT, ("/".into(), 1))]),
            by_path: std::collections::HashMap::from([("/".into(), ROOT)]),
            owners: std::collections::HashMap::default(),
        };
        assert_eq!(
            entry_for("/content", &table),
            Some((ROOT, OsString::from("content")))
        );
        assert_eq!(entry_for("/content/tv", &table), None, "parent unknown");
        assert_eq!(entry_for("/", &table), None, "no name");
    }

    async fn vfs() -> Vfs {
        Vfs::new(
            Db::connect("sqlite::memory:").await.unwrap(),
            Arc::new(Client::new([])),
            Budget::new(1),
            0,
            "/mnt",
        )
        .with_repair_publisher()
    }

    #[tokio::test]
    async fn stalled_refresh_retires_once_and_releases_unrelated_publications() {
        use infinidysk_core::BlobId;

        enum End {
            DuringCommit,
            Remount,
            Unmount,
            Shutdown,
        }

        let vfs = vfs().await;
        tokio::time::pause();
        for end in [End::DuringCommit, End::Remount, End::Unmount, End::Shutdown] {
            let nzb = BlobId::new();
            let item = ItemId::new();
            let fence = vfs.read_fence(item);
            // Select this fence for reconciliation without needing a live reader.
            fence.write().await.block();
            let before = fence.version();
            let sends = Arc::new(AtomicUsize::new(0));
            let release = Arc::new(Notify::new());
            let old = mounted(
                Box::new({
                    let sends = Arc::clone(&sends);
                    let release = Arc::clone(&release);
                    move |_| {
                        let call = sends.fetch_add(1, Ordering::Relaxed);
                        let release = Arc::clone(&release);
                        Box::pin(async move {
                            if call < 2 {
                                return Ok(()); // Both aliases flushed before SQL.
                            }
                            if call == 2 {
                                tokio::spawn(async move { release.notified().await })
                                    .await
                                    .unwrap();
                            }
                            Err(io::ErrorKind::BrokenPipe.into())
                        })
                    }
                }),
                item,
                &vfs,
            );
            let invalidator = Invalidator {
                mounted: Mutex::new(Session::Ready(Arc::clone(&old))),
            };
            let publication = vfs.begin_publication(nzb, &[]).unwrap();
            let mut writers = publication.writers().await;
            let shutdown = CancellationToken::new();
            let refreshed = Arc::new(Mutex::new(Vec::new()));
            let remount = || {
                let calls = Arc::clone(&refreshed);
                *lock(&invalidator.mounted) = Session::Ready(mounted(
                    Box::new(move |inode| {
                        lock(&calls).push(inode);
                        Box::pin(async { Ok(()) })
                    }),
                    item,
                    &vfs,
                ));
                invalidator.stopped(&old.inodes);
            };
            let mut finish = {
                let mut native = invalidator.prepare(&mut writers).unwrap();
                native.block().await.unwrap();
                if matches!(end, End::DuringCommit) {
                    remount();
                }
                Box::pin(native.finish(&publication, &shutdown).unwrap())
            };
            assert!(vfs.repair_refresh_pending(nzb));
            if matches!(end, End::DuringCommit) {
                futures_util::FutureExt::now_or_never(finish)
                    .expect("the replacement session is ready without backoff")
                    .unwrap();
                assert_eq!(*lock(&refreshed), [11, 22]);
                continue;
            }
            assert!(!before.is_current());
            let after = fence.version();
            assert!(
                tokio::time::timeout(REFRESH_TIMEOUT * 2, &mut finish)
                    .await
                    .is_err()
            );
            assert_eq!(sends.load(Ordering::Relaxed), 3, "one post-commit write");
            if matches!(end, End::Remount) {
                release.notify_one();
                assert!(
                    tokio::time::timeout(Duration::from_secs(1), &mut finish)
                        .await
                        .is_err()
                );
                assert!(
                    sends.load(Ordering::Relaxed) > 3,
                    "retry after a completed error"
                );
            }
            assert!(after.is_current());
            assert!(fence.try_read().is_err());
            assert!(vfs.begin_publication(nzb, &[]).is_err());
            let other = vfs.begin_publication(BlobId::new(), &[]).unwrap();
            assert!(other.writers().await.is_empty());

            match end {
                End::DuringCommit | End::Remount => remount(),
                End::Unmount => invalidator.stopped(&old.inodes),
                End::Shutdown => shutdown.cancel(),
            }
            tokio::time::timeout(Duration::from_secs(6), finish)
                .await
                .unwrap()
                .unwrap();
            drop(writers);
            drop(publication);
            assert!(!vfs.repair_refresh_pending(nzb));
            assert!(vfs.begin_publication(BlobId::new(), &[]).is_err());
            drop(other);
            assert!(after.is_current());
            assert_eq!(fence.try_read().is_err(), matches!(end, End::Shutdown));
            if matches!(end, End::Remount) {
                assert_eq!(*lock(&refreshed), [11, 22]);
            }
        }
    }

    #[tokio::test]
    async fn unfinished_invalidation_stays_blocked_after_all_owners_drop() {
        for failure in 0..3 {
            let vfs = vfs().await;
            let item = ItemId::new();
            let mount = mounted(
                Box::new(move |_| {
                    Box::pin(async move {
                        match failure {
                            1 => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
                            2 => std::future::pending().await,
                            _ => Ok(()),
                        }
                    })
                }),
                item,
                &vfs,
            );
            let invalidator = Invalidator {
                mounted: Mutex::new(Session::Ready(mount)),
            };
            let mut writers = vec![vfs.read_fence(item).write().await];
            let publication = invalidator.prepare(&mut writers).unwrap();
            match failure {
                0 => drop(publication),
                1 => assert!(publication.apply().await.is_err()),
                _ => assert!(
                    tokio::time::timeout(Duration::from_millis(10), publication.apply())
                        .await
                        .is_err()
                ),
            }
            drop(writers);
            drop(invalidator);
            assert!(
                vfs.read_fence(item).read().await.is_err(),
                "unfinished publication must survive loss of handles and writers"
            );
        }
    }

    #[tokio::test]
    async fn blocking_drops_every_alias_cache_before_an_unfinished_publication() {
        let vfs = vfs().await;
        let item = ItemId::new();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&sent);
        let mount = mounted(
            Box::new(move |inode| {
                lock(&log).push(inode);
                Box::pin(async { Ok(()) })
            }),
            item,
            &vfs,
        );
        let invalidator = Invalidator {
            mounted: Mutex::new(Session::Ready(mount)),
        };
        let mut writers = vec![vfs.read_fence(item).write().await];
        let mut publication = invalidator.prepare(&mut writers).unwrap();
        publication.block().await.unwrap();
        assert_eq!(*lock(&sent), [11, 22], "both warm aliases lose their pages");
        drop(publication);
        drop(writers);
        assert!(
            vfs.read_fence(item).read().await.is_err(),
            "refills after the unfinished publication must reach the closed fence"
        );
    }

    #[tokio::test]
    async fn a_slow_batch_that_keeps_progressing_is_not_a_stalled_refresh() {
        let vfs = vfs().await;
        tokio::time::pause();
        for stalled in [false, true] {
            let item = ItemId::new();
            let mount = mounted(
                Box::new(move |inode| {
                    Box::pin(async move {
                        // Two aliases at 4 s each pass the 5 s limit in total.
                        if stalled && inode == 22 {
                            std::future::pending::<()>().await;
                        }
                        tokio::time::sleep(REFRESH_TIMEOUT * 4 / 5).await;
                        Ok(())
                    })
                }),
                item,
                &vfs,
            );
            let invalidator = Invalidator {
                mounted: Mutex::new(Session::Ready(mount)),
            };
            let mut writers = vec![vfs.read_fence(item).write().await];
            let blocked = invalidator.prepare(&mut writers).unwrap().block().await;
            if stalled {
                assert_eq!(blocked.unwrap_err().kind(), io::ErrorKind::TimedOut);
            } else {
                blocked.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn abort_reopens_only_publications_without_previous_unfinished_work() {
        let vfs = vfs().await;
        let item = ItemId::new();
        let invalidator = Invalidator {
            mounted: Mutex::new(Session::Ready(mounted(
                Box::new(|_| Box::pin(async { Ok(()) })),
                item,
                &vfs,
            ))),
        };
        let fence = vfs.read_fence(item);
        let mut writers = [fence.write().await];
        invalidator.prepare(&mut writers).unwrap().abort();
        drop(writers);
        drop(fence.read().await.unwrap());
        let mut writers = [fence.write().await];
        drop(invalidator.prepare(&mut writers).unwrap());
        invalidator.prepare(&mut writers).unwrap().abort();
        drop(writers);
        assert!(
            fence.read().await.is_err(),
            "abort cannot clear earlier reconciliation"
        );
        let mut writers = [fence.write().await];
        invalidator
            .prepare(&mut writers)
            .unwrap()
            .apply()
            .await
            .unwrap();
        drop(writers);
        drop(fence.read().await.unwrap());
    }

    #[tokio::test]
    #[allow(clippy::significant_drop_tightening)] // Eviction must occur after prepare captures aliases and before apply consumes the guard.
    async fn an_alias_evicted_after_prepare_does_not_block_the_remaining_aliases() {
        let vfs = vfs().await;
        let item = ItemId::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mount = mounted(
            Box::new({
                let calls = Arc::clone(&calls);
                move |inode| {
                    lock(&calls).push(inode);
                    Box::pin(async move {
                        if inode == 11 {
                            Err(io::Error::from_raw_os_error(nix::libc::ENOENT))
                        } else {
                            Ok(())
                        }
                    })
                }
            }),
            item,
            &vfs,
        );
        let invalidator = Invalidator {
            mounted: Mutex::new(Session::Ready(Arc::clone(&mount))),
        };
        let fence = vfs.read_fence(item);
        let mut writers = [fence.write().await];
        let plan = invalidator.prepare(&mut writers).unwrap();
        lock(&mount.inodes).owners.remove(&11);
        plan.apply()
            .await
            .expect("eviction already invalidated this alias");
        assert_eq!(*lock(&calls), [11, 22]);
        drop(writers);
        drop(fence.read().await.unwrap());
    }

    #[tokio::test]
    async fn every_alias_is_acknowledged_and_other_items_keep_reading() {
        let vfs = Arc::new(vfs().await);
        let item = ItemId::new();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mount = mounted(
            Box::new({
                let calls = Arc::clone(&calls);
                move |inode| {
                    lock(&calls).push(inode);
                    Box::pin(async { Ok(()) })
                }
            }),
            item,
            &vfs,
        );
        let invalidator = Invalidator {
            mounted: Mutex::new(Session::Ready(Arc::clone(&mount))),
        };
        let fence = vfs.read_fence(item);
        let fs = super::super::Fs::new(
            Arc::clone(&vfs),
            Arc::default(),
            0,
            0,
            CancellationToken::new(),
            None,
        );
        let file = vfs
            .open(
                &super::super::Node::Readme,
                infinidysk_vfs::Origin {
                    delivery: infinidysk_vfs::Delivery::Fuse,
                    client: "test".into(),
                    player: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        let attr = fs.attr(44, &super::super::Node::Readme);
        let open = Arc::new(super::super::OpenFile {
            path: "/README".into(),
            fence: Some(fence.clone()),
            session: None,
            reader: tokio::sync::Mutex::new(Some(file)),
            pos: super::super::AtomicU64::new(0),
            waiting: Mutex::default(),
            bufs: std::sync::Arc::new(Mutex::default()),
            order_span: 0,
            moved: Notify::new(),
            read_failures: super::super::AtomicU64::new(0),
        });
        lock(&mount.handles).insert(1, Handle::File(open, attr));
        let mut writers = vec![fence.write().await];
        invalidator
            .prepare(&mut writers)
            .unwrap()
            .apply()
            .await
            .unwrap();
        assert_eq!(*lock(&calls), [11, 22, 44]);
        lock(&mount.handles).clear();
        lock(&calls).clear();
        invalidator
            .prepare(&mut writers)
            .unwrap()
            .apply()
            .await
            .unwrap();
        assert_eq!(*lock(&calls), [11, 22]);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), fence.read())
                .await
                .is_err()
        );
        drop(vfs.read_fence(ItemId::new()).read().await.unwrap());
        drop(writers);
        drop(fence.read().await.unwrap());
    }

    #[tokio::test]
    async fn failed_or_cancelled_notifications_never_acknowledge_the_batch() {
        let vfs = vfs().await;
        let item = ItemId::new();
        let fence = vfs.read_fence(item);
        let mut writers = vec![fence.write().await];
        let invalidator = Invalidator::default();
        assert_eq!(
            invalidator.prepare(&mut writers).err().unwrap().kind(),
            io::ErrorKind::NotConnected
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let mount = mounted(
            Box::new({
                let calls = Arc::clone(&calls);
                move |_| {
                    let next = calls.fetch_add(1, Ordering::Relaxed);
                    Box::pin(async move {
                        match next {
                            1 => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
                            2 => std::future::pending().await,
                            _ => Ok(()),
                        }
                    })
                }
            }),
            item,
            &vfs,
        );
        *lock(&invalidator.mounted) = Session::Ready(Arc::clone(&mount));
        assert_eq!(
            invalidator
                .prepare(&mut writers)
                .unwrap()
                .apply()
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(
            tokio::time::timeout(
                Duration::from_millis(10),
                invalidator.prepare(&mut writers).unwrap().apply()
            )
            .await
            .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(10), fence.read())
                .await
                .is_err()
        );
        invalidator
            .prepare(&mut writers)
            .unwrap()
            .apply()
            .await
            .unwrap();
        mount.stopping.cancel();
        assert_eq!(
            invalidator.prepare(&mut writers).err().unwrap().kind(),
            io::ErrorKind::NotConnected
        );
        drop(writers);
    }

    #[tokio::test]
    async fn an_old_session_cannot_acknowledge_or_clear_a_remounted_session() {
        let vfs = vfs().await;
        let item = ItemId::new();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let old = mounted(
            Box::new({
                let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                move |_| {
                    let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                    Box::pin(async move {
                        entered.notify_one();
                        release.notified().await;
                        Ok(())
                    })
                }
            }),
            item,
            &vfs,
        );
        let invalidator = Arc::new(Invalidator {
            mounted: Mutex::new(Session::Ready(Arc::clone(&old))),
        });
        let fence = vfs.read_fence(item);
        let task = tokio::spawn({
            let invalidator = Arc::clone(&invalidator);
            async move {
                invalidator
                    .prepare(&mut [fence.write().await])
                    .unwrap()
                    .apply()
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(1), entered.notified())
            .await
            .unwrap();
        let new = mounted(Box::new(|_| Box::pin(async { Ok(()) })), item, &vfs);
        *lock(&invalidator.mounted) = Session::Ready(Arc::clone(&new));
        invalidator.stopped(&old.inodes);
        release.notify_one();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotConnected
        );
        assert!(Arc::ptr_eq(&invalidator.session().unwrap(), &new));
        invalidator.stopped(&new.inodes);
        assert!(invalidator.offline());
    }

    #[tokio::test]
    #[allow(clippy::significant_drop_tightening)] // False positive: `abort` consumes `publication`.
    async fn a_mount_stopping_after_the_snapshot_does_not_fail_publication() {
        let vfs = vfs().await;
        let item = ItemId::new();
        let fence = vfs.read_fence(item);
        let mut writers = [fence.write().await];
        let invalidator = Invalidator::default();
        assert_eq!(
            invalidator.capture(&mut writers).err().unwrap().kind(),
            io::ErrorKind::NotConnected
        );
        invalidator.starting();
        assert!(invalidator.capture(&mut writers).unwrap().is_none());
        let mount = mounted(Box::new(|_| Box::pin(async { Ok(()) })), item, &vfs);
        *lock(&invalidator.mounted) = Session::Ready(Arc::clone(&mount));
        let mut publication = invalidator.capture(&mut writers).unwrap().unwrap();
        invalidator.stopped(&mount.inodes);
        publication.block().await.unwrap();
        publication.abort();
        drop(writers);
    }

    #[tokio::test]
    async fn publication_cannot_switch_to_a_session_created_after_its_snapshot() {
        let vfs = vfs().await;
        let item = ItemId::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let old = mounted(
            Box::new({
                let calls = Arc::clone(&calls);
                move |_| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Box::pin(async { Ok(()) })
                }
            }),
            item,
            &vfs,
        );
        let invalidator = Invalidator {
            mounted: Mutex::new(Session::Ready(old)),
        };
        let fence = vfs.read_fence(item);
        let mut writers = [fence.write().await];
        let publication = invalidator.prepare(&mut writers).unwrap();
        *lock(&invalidator.mounted) = Session::Ready(mounted(
            Box::new(|_| Box::pin(async { Ok(()) })),
            item,
            &vfs,
        ));
        assert_eq!(
            publication.apply().await.unwrap_err().kind(),
            io::ErrorKind::NotConnected
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), fence.read())
                .await
                .is_err()
        );
        drop(writers);
    }
}
