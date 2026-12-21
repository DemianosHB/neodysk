//! Hands finished jobs to the Arrs (`infinidysk-lab:docs/strm-support-proposal.md` §4.2): a
//! folder in `/completed-symlinks`, or STRM files plus release subtitles in the completed STRM
//! directory. The daily cleanup removes what no Arr took.

use std::collections::HashMap;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::fd::AsFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use infinidysk_core::{BlobId, FileMeta, ItemId, episode, media};
use infinidysk_db::{Db, Handoff, Item};
use infinidysk_queue::{HandoffJob, HandoffWriter, Written};
use infinidysk_vfs::Vfs;
use tokio::io::AsyncReadExt as _;
use tokio::sync::oneshot;
use tracing::{info, warn};

use crate::config::{ImportStrategy, Imports, Settings};
use crate::confined::{Entry, Modes, Root};
use crate::probe::MediaInfo;
use nix::sys::stat::{Mode, fchmod};

/// Release subtitles written beside the STRMs; Arrs import them with the video.
const SUBTITLES: [&str; 7] = ["srt", "ass", "ssa", "vtt", "sub", "idx", "sup"];
pub const MAX_SUBTITLE_BYTES: u64 = 10_000_000;
/// Anything larger is not one of our STRMs.
pub const MAX_STRM_BYTES: u64 = 8192;
/// Progress sampling window for completed STRM directory calls.
const FS_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Config {
    strategy: ImportStrategy,
    strm_dir: String,
    public_url: String,
    strm_key: String,
    /// Write the media server's `.nfo` beside each STRM once an analysis found its streams.
    strm_probe: bool,
    /// Name each episode of a season pack after its `SxxExx` tag, in its own season folder.
    season_pack_split: bool,
    mount_dir: String,
    modes: Modes,
}

impl Config {
    fn new(s: &Settings) -> Self {
        Self {
            strategy: s.imports.strategy,
            strm_dir: s.imports.strm_dir.trim_end_matches('/').to_owned(),
            public_url: s.network.public_address(),
            strm_key: s.imports.strm_key.0.clone(),
            strm_probe: s.imports.strm_probe,
            season_pack_split: s.imports.season_pack_split,
            mount_dir: s.mount.dir.trim_end_matches('/').to_owned(),
            modes: s.imports.write_modes(),
        }
    }

    /// The STRM playback URL of `item`, C#'s format.
    fn strm_url(&self, item: ItemId, ext: &str) -> String {
        strm_url(&self.public_url, &self.strm_key, item, ext)
    }
}

/// The STRM playback URL of `item` at `public_url`, signed with `key`, C#'s format.
pub fn strm_url(public_url: &str, key: &str, item: ItemId, ext: &str) -> String {
    let ids = item.ids_path();
    let key = infinidysk_webdav::strm_key(key, &ids);
    format!("{public_url}/view/{ids}?downloadKey={key}&extension={ext}")
}

/// Writes each job's handoff with the settings current at the time.
pub struct Writer {
    vfs: Arc<Vfs>,
    /// `PUID`/`PGID`: owner of what we write when running as root, so Arrs can move it.
    owner: (u32, u32),
    config: RwLock<Config>,
    /// Held while a call into the completed STRM directory runs, even after the job gave up
    /// on it, so a dead share ties up one blocking thread at most.
    busy: Arc<tokio::sync::Mutex<()>>,
    /// `busy` for a folder settings would switch to, so a hung one leaves handoffs alone.
    probing: Arc<tokio::sync::Mutex<()>>,
}

impl Writer {
    pub fn new(vfs: Arc<Vfs>, owner: (u32, u32), settings: &Settings) -> Self {
        Self {
            vfs,
            owner,
            config: RwLock::new(Config::new(settings)),
            busy: Arc::default(),
            probing: Arc::default(),
        }
    }

    pub fn configure(&self, settings: &Settings) {
        *self.config.write().unwrap_or_else(PoisonError::into_inner) = Config::new(settings);
    }

    /// Checks that STRM files can be written in `dir` under `imports`, creating it if
    /// missing. The settings are the ones being saved, which the writer does not hold yet.
    pub async fn probe(&self, dir: &str, imports: &Imports) -> Result<(), String> {
        let (dir, owner) = (PathBuf::from(dir), self.owner);
        let gate = if dir == Path::new(&self.config().strm_dir) {
            &self.busy
        } else {
            &self.probing
        };
        let dir_mode = imports.write_modes().dir();
        bounded(
            gate,
            FS_TIMEOUT,
            move |_| {
                let probed = (|| -> io::Result<()> {
                    make_dir(&dir, owner, dir_mode)?;
                    let probe = dir.join(format!(".infinidysk-probe-{}", ItemId::new()));
                    fs::write(&probe, b"")?;
                    fs::remove_file(&probe)
                })();
                probed.map_err(|e| e.to_string())
            },
            |()| {},
        )
        .await
    }

    /// The public URL the settings hold now.
    pub fn public_url(&self) -> String {
        self.config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .public_url
            .clone()
    }

    fn config(&self) -> Config {
        self.config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn hand_off(&self, job: HandoffJob<'_>) -> Result<Written, String> {
        let c = self.config();
        let needs_mount = job
            .kinds
            .iter()
            .any(|k| matches!(k, media::Kind::Audio | media::Kind::Book));
        let linked = format!(
            "{}/completed-symlinks/{}/{}",
            c.mount_dir, job.category, job.folder
        );
        if c.strategy == ImportStrategy::Symlinks || needs_mount {
            return Ok(Written {
                storage: linked,
                ..Written::default()
            });
        }
        if c.strategy == ImportStrategy::Both {
            // The symlink half is the mount's `/completed-symlinks` folder, which needs no
            // writing and is what the Arr is handed. The STRM half is best effort: one
            // that fails leaves the job completed with the symlinks and names itself.
            return Ok(match self.write_strm(c, &job).await {
                Ok(written) => Written {
                    storage: linked,
                    ..written
                },
                Err(reason) => {
                    warn!(job = %job.job, %reason, "STRM files left out of the handoff; the symlink folder is still handed off");
                    Written {
                        storage: linked,
                        ..Written::default()
                    }
                }
            });
        }
        self.write_strm(c, &job).await
    }

    /// Writes the STRM files and subtitles of `job` below the STRM directory.
    async fn write_strm(&self, c: Config, job: &HandoffJob<'_>) -> Result<Written, String> {
        let storage = format!("{}/{}/{}", c.strm_dir, job.category, job.folder);
        let paths: Vec<&[String]> = job.files.iter().map(|f| f.path).collect();
        let layout = if c.season_pack_split {
            episode::season_pack_layout(&paths)
        } else {
            vec![None; paths.len()]
        };
        let mut writes: Vec<(PathBuf, Vec<u8>, Handoff)> = Vec::new();
        for ((file, strm), placement) in job
            .files
            .iter()
            .zip(strm_names(&paths, &layout))
            .zip(&layout)
        {
            let Some((name, dirs)) = file.path.split_last() else {
                continue;
            };
            let dir = match placement {
                Some(p) => p
                    .dirs
                    .iter()
                    .fold(PathBuf::from(&storage), |d, part| d.join(part)),
                None => dirs.iter().fold(PathBuf::from(&storage), |p, d| p.join(d)),
            };
            let (target, bytes, size) = if let Some(strm) = strm {
                let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
                let url = c.strm_url(file.item, ext);
                (dir.join(strm), url.into_bytes(), None)
            } else if is_subtitle(name) {
                let sub = match placement {
                    Some(p) => format!(
                        "{}.{}",
                        p.stem,
                        name.rsplit_once('.').map_or("", |(_, e)| e)
                    ),
                    None => name.clone(),
                };
                match self.read(file.meta, job.repair_source).await {
                    Ok(bytes) => {
                        let size = bytes.len() as u64;
                        (dir.join(sub), bytes, Some(size))
                    }
                    Err(reason) => {
                        warn!(job = %job.job, file = %name, %reason, "subtitle left out of the handoff");
                        continue;
                    }
                }
            } else {
                continue;
            };
            let handoff = Handoff {
                path: target.to_string_lossy().into_owned(),
                item: file.item,
                job: Some(job.job),
                size,
            };
            writes.push((target, bytes, handoff));
        }
        let (owner, root) = (self.owner, strm_root(&c));
        let (undo_root, written_root) = (root.clone(), root.display().to_string());
        bounded(
            &self.busy,
            FS_TIMEOUT,
            move |progress| {
                let modes = c.modes;
                let root = make_dir(&root, owner, modes.dir())
                    .and_then(|()| Root::open(&root))
                    .map_err(|e| format!("{}: {e}", root.display()))?;
                let mut done: Vec<Handoff> = Vec::with_capacity(writes.len());
                for (target, bytes, handoff) in writes {
                    if let Err(error) = root.write(&target, &bytes, owner, modes) {
                        for f in &done {
                            remove(&root, Path::new(&f.path));
                        }
                        return Err(format!("{}: {error}", target.display()));
                    }
                    done.push(handoff);
                    progress.fetch_add(1, Ordering::Relaxed);
                }
                Ok(Written {
                    storage,
                    root: written_root,
                    files: done,
                })
            },
            // The job went back to the queue while these were written.
            move |late: Written| {
                if let Ok(root) = Root::open(&undo_root) {
                    for f in &late.files {
                        remove(&root, Path::new(&f.path));
                    }
                }
            },
        )
        .await
    }

    pub const fn owner(&self) -> (u32, u32) {
        self.owner
    }

    /// Writes the media server's `.nfo` beside each STRM of `item` once an analysis found
    /// what it plays, and records it so [`Self::sweep`] removes it with the STRM.
    pub async fn write_info(&self, db: &Db, item: &Item, info: &MediaInfo) {
        let c = self.config();
        if !c.strategy.writes_strm() || !c.strm_probe || !media::is_video(&item.name) {
            return;
        }
        let bytes = crate::nfo::document(&item.name, info).into_bytes();
        let handoffs = match db.handoffs_of_item(item.id).await {
            Ok(handoffs) => handoffs,
            Err(error) => {
                warn!(item = %item.id, reason = %error, "could not read the handed-off files");
                return;
            }
        };
        let size = bytes.len() as u64;
        let targets: Vec<Handoff> = handoffs
            .iter()
            .filter(|h| h.size.is_none())
            .filter_map(|h| {
                Some(Handoff {
                    path: format!("{}.nfo", h.path.strip_suffix(".strm")?),
                    item: item.id,
                    job: h.job,
                    size: Some(size),
                })
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let (owner, root) = (self.owner, strm_root(&c));
        let paths: Vec<String> = targets.iter().map(|t| t.path.clone()).collect();
        let written = bounded(
            &self.busy,
            FS_TIMEOUT,
            move |_| {
                let modes = c.modes;
                let root = Root::open(&root).map_err(|e| format!("{}: {e}", root.display()))?;
                for path in &paths {
                    let path = Path::new(path);
                    root.write(path, &bytes, owner, modes)
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                }
                Ok(())
            },
            |()| {},
        )
        .await;
        match written {
            Ok(()) => {
                if let Err(error) = db.record_handoffs_rewritten(&targets).await {
                    warn!(item = %item.id, reason = %error, "could not record the media info sidecar");
                }
            }
            Err(reason) => {
                warn!(item = %item.id, %reason, "could not write the media info sidecar");
            }
        }
    }

    /// A subtitle's bytes, up to [`MAX_SUBTITLE_BYTES`].
    async fn read(
        &self,
        meta: &FileMeta,
        source: Option<(BlobId, i64)>,
    ) -> Result<Vec<u8>, String> {
        let size = meta.size();
        if size > MAX_SUBTITLE_BYTES {
            return Err(format!("larger than {MAX_SUBTITLE_BYTES} bytes"));
        }
        let mut reader = self
            .vfs
            .open_meta_with_source(meta, source)
            .map_err(|e| e.to_string())?;
        reader.set_end(size);
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
        reader
            .read_to_end(&mut bytes)
            .await
            .map_err(|e| e.to_string())?;
        Ok(bytes)
    }

    /// Removes handoff files no Arr took: those whose job's history or item is gone, if
    /// they still hold what we wrote.
    pub async fn sweep(&self, db: &Db) {
        let stale = match db.stale_handoffs().await {
            Ok(stale) if stale.is_empty() => return,
            Ok(stale) => stale,
            Err(error) => {
                warn!(reason = %error, "could not read the handed-off files");
                return;
            }
        };
        let root = strm_root(&self.config());
        // Records of files that could not be checked stay for a later sweep.
        let swept = tokio::task::spawn_blocking(move || {
            let mut removed = 0;
            let mut checked = Vec::with_capacity(stale.len());
            let Ok(root) = Root::open(&root) else {
                return (checked, removed);
            };
            for h in stale {
                match ours(&root, &h) {
                    Ok(true) => {
                        remove(&root, Path::new(&h.path));
                        removed += 1;
                    }
                    Ok(false) => {}
                    Err(_) => continue,
                }
                checked.push(h.path);
            }
            (checked, removed)
        })
        .await;
        let Ok((paths, removed)) = swept else {
            return;
        };
        if removed > 0 {
            info!(
                files = removed,
                "removed handed-off files not imported by an Arr"
            );
        }
        if let Err(error) = db.forget_handoffs(&paths).await {
            warn!(reason = %error, "could not forget the removed handoff files");
        }
    }
}

impl HandoffWriter for Writer {
    fn taken<'a>(
        &'a self,
        category: &'a str,
        folder: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
        let c = self.config();
        if !c.strategy.writes_strm() {
            return Box::pin(std::future::ready(Ok(false)));
        }
        let root = strm_root(&c);
        let path = root.join(category).join(folder);
        Box::pin(bounded(
            &self.busy,
            FS_TIMEOUT,
            move |_| {
                Ok(Root::open(&root)
                    .and_then(|root| root.entry(&path))
                    .is_ok_and(|e| e.is_some()))
            },
            |_| {},
        ))
    }

    fn write<'a>(
        &'a self,
        job: HandoffJob<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Written, String>> + Send + 'a>> {
        Box::pin(self.hand_off(job))
    }

    fn discard(&self, written: &Written) {
        if written.files.is_empty() {
            return;
        }
        if let Ok(root) = Root::open(Path::new(&written.root)) {
            for f in &written.files {
                remove(&root, Path::new(&f.path));
            }
        }
    }
}

pub fn is_subtitle(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| SUBTITLES.iter().any(|s| e.eq_ignore_ascii_case(s)))
}

/// The STRM name of each video among `paths` (components below the job folder):
/// `<stem>.strm`, or `<name>.strm` where videos in one folder share a stem; a video the
/// season pack layout places is named by its episode tag instead.
fn strm_names(paths: &[&[String]], layout: &[Option<episode::Placement>]) -> Vec<Option<String>> {
    let key = |path: &[String]| {
        let (name, dirs) = path.split_last()?;
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
        media::is_video(name).then(|| (dirs.join("/").to_lowercase(), stem.to_lowercase()))
    };
    let mut stems: HashMap<(String, String), usize> = HashMap::new();
    for (path, placement) in paths.iter().zip(layout) {
        if placement.is_none()
            && let Some(k) = key(path)
        {
            *stems.entry(k).or_default() += 1;
        }
    }
    paths
        .iter()
        .zip(layout)
        .map(|(path, placement)| {
            let name = path.last()?;
            if !media::is_video(name) {
                return None;
            }
            if let Some(placement) = placement {
                return Some(format!("{}.strm", placement.stem));
            }
            let k = key(path)?;
            Some(if stems[&k] > 1 {
                format!("{name}.strm")
            } else {
                let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
                format!("{stem}.strm")
            })
        })
        .collect()
}

/// The item a STRM file's URL plays, whatever its host, prefix or key.
fn strm_item(text: &str) -> Option<ItemId> {
    let path = text.trim().split(['?', '#']).next()?;
    let (_, ids) = path.rsplit_once("/view/")?;
    ItemId::from_ids_path(ids)
}

/// Whether the file at a handoff path still holds what we wrote there. A path outside
/// `root` is not ours; an error means it could not be checked.
fn ours(root: &Root, h: &Handoff) -> io::Result<bool> {
    let path = Path::new(&h.path);
    let checked: io::Result<bool> = (|| {
        Ok(match (root.entry(path)?, h.size) {
            (Some(Entry::File(len)), Some(size)) => len == size,
            (Some(Entry::File(len)), None) => {
                len <= MAX_STRM_BYTES
                    && strm_item(&root.read_to_string(path, MAX_STRM_BYTES)?) == Some(h.item)
            }
            _ => false,
        })
    })();
    match checked {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData
            ) =>
        {
            Ok(false)
        }
        other => other,
    }
}

/// The STRM folder as a path; settings trim `/` to nothing.
fn strm_root(c: &Config) -> PathBuf {
    PathBuf::from(if c.strm_dir.is_empty() {
        "/"
    } else {
        &c.strm_dir
    })
}

/// Creates `dir` and its missing parents, `0777` so the umask decides (as 1.x did);
/// `dir_mode` chmods only `dir` itself (the configured folder) to that mode — its
/// parents keep the umask mode. Folders below it are made by [`Root::write`].
fn make_dir(dir: &Path, owner: (u32, u32), dir_mode: Option<Mode>) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        make_dir(parent, owner, None)?;
    }
    match DirBuilder::new().create(dir) {
        Ok(()) => {
            if let Some(mode) = dir_mode {
                fchmod(fs::File::open(dir)?.as_fd(), mode)?;
            }
            own(dir, owner)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Gives what root created to `PUID`/`PGID`; otherwise it is ours already.
fn own(path: &Path, (uid, gid): (u32, u32)) -> io::Result<()> {
    if fs::symlink_metadata(path)?.uid() == 0 && uid != 0 {
        std::os::unix::fs::chown(path, Some(uid), Some(gid))?;
    }
    Ok(())
}

/// Removes a handoff file, then the folders this empties below its category folder.
fn remove(root: &Root, path: &Path) {
    if let Err(error) = root.remove(path, 1)
        && error.kind() != io::ErrorKind::NotFound
    {
        warn!(path = %path.display(), reason = %error, "could not remove a handed-off file");
    }
}

/// Samples blocking filesystem progress every `timeout`; an unchanged count ends the wait.
/// Late successful results go to `undo` under the same gate.
async fn bounded<T: Send + 'static>(
    busy: &Arc<tokio::sync::Mutex<()>>,
    timeout: Duration,
    work: impl FnOnce(&AtomicUsize) -> Result<T, String> + Send + 'static,
    undo: impl FnOnce(T) + Send + 'static,
) -> Result<T, String> {
    let Ok(held) = Arc::clone(busy).try_lock_owned() else {
        return Err(
            "the completed STRM directory has not answered an earlier request yet".to_owned(),
        );
    };
    let progress = Arc::new(AtomicUsize::new(0));
    let (tx, mut rx) = oneshot::channel();
    tokio::task::spawn_blocking({
        let progress = Arc::clone(&progress);
        move || {
            let result = work(&progress);
            if let Err((result, held)) = tx.send((result, held)) {
                if let Ok(late) = result {
                    undo(late);
                }
                drop(held);
            }
        }
    });
    let mut seen = 0;
    loop {
        match tokio::time::timeout(timeout, &mut rx).await {
            Ok(Ok((result, held))) => {
                drop(held);
                return result;
            }
            Ok(Err(_)) => return Err("the filesystem call crashed".to_owned()),
            Err(_) => {
                let now = progress.load(Ordering::Relaxed);
                if now == seen {
                    break;
                }
                seen = now;
            }
        }
    }
    // A result sent before `close` is still ours; any later one goes to `undo`.
    rx.close();
    match rx.try_recv() {
        Ok((result, held)) => {
            drop(held);
            result
        }
        Err(_) => Err(format!(
            "the completed STRM directory did not answer within {} s",
            timeout.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use infinidysk_core::{ItemKind, JobId, NzbFile, Segment, Segments};
    use infinidysk_db::HealthState;
    use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_queue::HandoffFile;
    use infinidysk_stream::Budget;
    use infinidysk_testkit::{LoopbackServer, post};

    use super::*;

    #[tokio::test]
    async fn writes_strms_and_subtitles_then_removes_what_no_arr_took() {
        use infinidysk_core::Par2Proof;
        use infinidysk_nntp::{RepairKey, Workload};

        let subtitle = b"1\n00:00:01,000 --> 00:00:02,000\nhello\n".repeat(500);
        let articles = post("s", "a.en.srt", &subtitle, 4096);
        let server = LoopbackServer::start(articles.clone()).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let client = Arc::new(Client::new([Provider {
            pool: Pool::new(endpoint, config, Downloads::new(8)).unwrap(),
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        let db = Db::connect(&format!(
            "sqlite:{}",
            dir.with_extension("sqlite").display()
        ))
        .await
        .unwrap();
        let vfs = Arc::new(Vfs::new(
            db.clone(),
            Arc::clone(&client),
            Budget::new(1 << 20),
            0,
            "/mnt",
        ));
        let mut settings = Settings::default();
        settings.mount.dir = "/mnt".into();
        settings.imports.strategy = ImportStrategy::Strm;
        settings.imports.strm_dir = dir.display().to_string();
        settings.imports.strm_key.0 = "key".into();
        settings.network.public_url = "https://media.example".into();
        let writer = Writer::new(vfs, (1000, 1000), &settings);

        let sub_meta = FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: articles
                    .iter()
                    .enumerate()
                    .map(|(i, a)| Segment {
                        id: a.message_id.clone(),
                        size: u32::try_from(4096.min(subtitle.len() - i * 4096)).unwrap(),
                        fallbacks: Vec::new(),
                    })
                    .collect(),
                ..Segments::default()
            },
            proof: None,
        });
        let other = FileMeta::Nzb(NzbFile {
            segments: Segments::default(),
            proof: None,
        });
        let path = |p: &str| p.split('/').map(str::to_owned).collect::<Vec<_>>();
        let (video, srt, nfo) = (path("s1/a.mkv"), path("s1/a.en.srt"), path("a.nfo"));
        let ids = [ItemId::new(), ItemId::new(), ItemId::new()];
        let job = || HandoffJob {
            job: JobId::new(),
            repair_source: None,
            category: "tv",
            folder: "job",
            kinds: &[media::Kind::Video],
            files: [(&video, &other), (&srt, &sub_meta), (&nfo, &other)]
                .iter()
                .zip(ids)
                .map(|((path, meta), item)| HandoffFile {
                    item,
                    path: path.as_slice(),
                    meta,
                })
                .collect(),
        };

        assert!(!writer.taken("tv", "job").await.unwrap());
        let written = writer.hand_off(job()).await.unwrap();
        let root = dir.join("tv/job");
        assert_eq!(written.storage, root.display().to_string());
        assert!(writer.taken("tv", "job").await.unwrap());
        let strm = fs::read_to_string(root.join("s1/a.strm")).unwrap();
        assert_eq!(strm, Config::new(&settings).strm_url(ids[0], "mkv"));
        assert_eq!(fs::read(root.join("s1/a.en.srt")).unwrap(), subtitle);
        assert!(!root.join("a.nfo").exists(), "only video and subtitles");
        let sizes: Vec<_> = written.files.iter().map(|f| f.size).collect();
        assert_eq!(sizes, [None, Some(subtitle.len() as u64)]);

        writer.discard(&written);
        assert!(!root.exists(), "the emptied job folder goes");
        assert!(dir.join("tv").is_dir(), "the category folder stays");

        // A repaired first article has no ID. Only the queued NZB and its
        // generation can supply it before the new item has been published.
        let source = (BlobId::new(), 7);
        let first = client
            .body(&articles[0].message_id, Workload::Queue, None)
            .await
            .unwrap();
        client.set_repairs(Box::new(move |key| {
            let RepairKey::Omitted(k) = key else {
                return None;
            };
            if (k.nzb, k.generation) != source || k.range.start != 0 {
                return None;
            }
            let body = first.clone();
            Some(Box::pin(async move { Ok(Some(body)) }))
        }));
        let mut repaired = sub_meta.clone();
        let FileMeta::Nzb(file) = &mut repaired else {
            unreachable!()
        };
        file.segments.items[0].id.clear();
        file.segments.sizes_trusted = true;
        file.proof = Some(Par2Proof {
            set_id: Some([1; 16]),
            file_id: [2; 16],
            file_length: subtitle.len() as u64,
            slice_size: 4096,
            slice_md5: vec![],
            slice_crc32: vec![],
            file_md5: [3; 16],
            md5_16k: [4; 16],
        });
        let stale = (source.0, source.1 - 1);
        assert!(writer.read(&repaired, Some(stale)).await.is_err());
        let mut retry = job();
        retry.repair_source = Some(source);
        retry.files[1].meta = &repaired;
        let written = writer.hand_off(retry).await.unwrap();
        assert_eq!(fs::read(root.join("s1/a.en.srt")).unwrap(), subtitle);
        writer.discard(&written);

        // Only what still holds what we wrote goes; the job behind these rows is gone.
        let written = writer.hand_off(job()).await.unwrap();
        fs::write(root.join("s1/a.en.srt"), "edited").unwrap();
        db.record_handoffs(&written.files).await.unwrap();
        writer.sweep(&db).await;
        assert!(!root.join("s1/a.strm").exists());
        assert!(root.join("s1/a.en.srt").exists());
        assert_eq!(db.stale_handoffs().await.unwrap(), []);

        let audio = HandoffJob {
            kinds: &[media::Kind::Audio],
            ..job()
        };
        let written = writer.hand_off(audio).await.unwrap();
        assert_eq!(written.storage, "/mnt/completed-symlinks/tv/job");
        assert!(written.files.is_empty(), "audio Arrs need the mount");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A file item, as an import would have stored it.
    fn item(id: ItemId, name: &str) -> Item {
        Item {
            id,
            parent: None,
            name: name.to_owned(),
            path: format!("/content/tv/job/{name}"),
            kind: ItemKind::NzbFile,
            size: Some(4000),
            meta_blob: None,
            nzb_blob: None,
            created_at: 0,
            release_date: None,
            health_state: HealthState::Unchecked,
            encrypted: false,
            pinned: false,
        }
    }

    /// What ffprobe reports for a video with one audio track.
    fn analyzed() -> MediaInfo {
        MediaInfo::parse(
            r#"{"v":1,"container":"matroska,webm","duration_ms":5700000,"bps":4000000,
                "streams":[
                  {"kind":"video","codec":"h264","profile":"High","width":1920,"height":1080,
                   "frame_rate":23.976,"hdr":null,"channels":null,"channel_layout":null,
                   "sample_rate":null,"bps":null,"language":null,"title":null,
                   "default":true,"forced":false},
                  {"kind":"audio","codec":"aac","profile":null,"width":null,"height":null,
                   "frame_rate":null,"hdr":null,"channels":2,"channel_layout":"stereo",
                   "sample_rate":48000,"bps":null,"language":"eng","title":null,
                   "default":true,"forced":false}]}"#,
        )
        .unwrap()
    }

    /// A handoff writer over a fresh database in `dir`, as `settings` set it up.
    async fn handoff_writer(
        dir: &std::path::Path,
        probe: bool,
        strategy: ImportStrategy,
    ) -> (Writer, Db) {
        let db = Db::connect(&format!("sqlite:{}", dir.join("db.sqlite").display()))
            .await
            .unwrap();
        let vfs = Arc::new(Vfs::new(
            db.clone(),
            Arc::new(Client::new([])),
            Budget::new(1 << 20),
            0,
            "/mnt",
        ));
        let mut settings = Settings::default();
        settings.mount.dir = "/mnt".into();
        settings.imports.strategy = strategy;
        settings.imports.strm_dir = dir.display().to_string();
        settings.imports.strm_key.0 = "key".into();
        settings.network.public_url = "https://media.example".into();
        settings.imports.strm_probe = probe;
        (Writer::new(vfs, (1000, 1000), &settings), db)
    }

    /// Hands one video off and records what that wrote, as a finished import does.
    async fn handed_off(writer: &Writer, db: &Db) -> (ItemId, JobId) {
        let video = FileMeta::Nzb(NzbFile {
            segments: Segments::default(),
            proof: None,
        });
        let id = ItemId::new();
        let job = JobId::new();
        let written = writer
            .hand_off(HandoffJob {
                job,
                category: "tv",
                folder: "job",
                kinds: &[media::Kind::Video],
                files: vec![HandoffFile {
                    item: id,
                    path: &["Clip.mkv".to_owned()],
                    meta: &video,
                }],
                repair_source: None,
            })
            .await
            .unwrap();
        db.record_handoffs(&written.files).await.unwrap();
        (id, job)
    }

    /// The video of [`handed_off`] again, as a retry hands it off.
    async fn handed_off_again(writer: &Writer) -> Written {
        let video = FileMeta::Nzb(NzbFile {
            segments: Segments::default(),
            proof: None,
        });
        writer
            .hand_off(HandoffJob {
                job: JobId::new(),
                repair_source: None,
                category: "tv",
                folder: "job",
                kinds: &[media::Kind::Video],
                files: vec![HandoffFile {
                    item: ItemId::new(),
                    path: &["Clip.mkv".to_owned()],
                    meta: &video,
                }],
            })
            .await
            .unwrap()
    }

    #[test]
    fn strm_urls_name_the_url_base_once() {
        let mut settings = Settings::default();
        settings.imports.strm_key.0 = "key".into();
        settings.network.public_url = "https://media.example".into();
        let item = ItemId::new();
        let root = Config::new(&settings).strm_url(item, "mkv");
        assert!(root.starts_with("https://media.example/view/"), "{root}");
        settings.network.url_base = "/neodysk/".into();
        let under = Config::new(&settings).strm_url(item, "mkv");
        assert_eq!(
            under,
            root.replace("media.example/", "media.example/neodysk/")
        );
        // A public URL that names the folder already does not get it twice.
        settings.network.public_url = "https://media.example/neodysk".into();
        assert_eq!(Config::new(&settings).strm_url(item, "mkv"), under);
    }

    #[tokio::test]
    async fn both_hands_the_arr_the_symlink_folder_and_writes_the_strm_files_too() {
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        fs::create_dir_all(&dir).unwrap();
        let (writer, _db) = handoff_writer(&dir, false, ImportStrategy::Both).await;
        let written = handed_off_again(&writer).await;
        assert_eq!(written.storage, "/mnt/completed-symlinks/tv/job");
        assert!(dir.join("tv/job/Clip.strm").is_file());
        assert_eq!(written.files.len(), 1);
        assert_eq!(written.root, dir.display().to_string());

        // A retry writes the same file again and does not fail on the existing one.
        let again = handed_off_again(&writer).await;
        assert_eq!(again.storage, written.storage);
        assert_eq!(again.files.len(), 1);
        assert!(dir.join("tv/job/Clip.strm").is_file());

        // The single strategies keep their own storage.
        let (strm, _db) = handoff_writer(&dir, false, ImportStrategy::Strm).await;
        let only = handed_off_again(&strm).await;
        assert_eq!(only.storage, dir.join("tv/job").display().to_string());
        let (links, _db) = handoff_writer(&dir, false, ImportStrategy::Symlinks).await;
        let none = handed_off_again(&links).await;
        assert_eq!(none.storage, "/mnt/completed-symlinks/tv/job");
        assert_eq!(none.files.len(), 0);
    }

    #[tokio::test]
    async fn a_failed_strm_half_leaves_the_symlink_half_handed_off() {
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        fs::create_dir_all(&dir).unwrap();
        // The STRM directory lies below a file, so it cannot be made.
        let blocker = dir.join("file");
        fs::write(&blocker, b"x").unwrap();
        let (writer, _db) = handoff_writer(&dir, false, ImportStrategy::Both).await;
        let mut settings = Settings::default();
        settings.mount.dir = "/mnt".into();
        settings.imports.strategy = ImportStrategy::Both;
        settings.imports.strm_dir = blocker.join("strm").display().to_string();
        settings.network.public_url = "https://media.example".into();
        writer.configure(&settings);
        let written = handed_off_again(&writer).await;
        assert_eq!(written.storage, "/mnt/completed-symlinks/tv/job");
        assert_eq!(written.files.len(), 0);

        // `strm` alone still fails the job.
        settings.imports.strategy = ImportStrategy::Strm;
        writer.configure(&settings);
        let video = FileMeta::Nzb(NzbFile {
            segments: Segments::default(),
            proof: None,
        });
        let failed = writer
            .hand_off(HandoffJob {
                job: JobId::new(),
                repair_source: None,
                category: "tv",
                folder: "job",
                kinds: &[media::Kind::Video],
                files: vec![HandoffFile {
                    item: ItemId::new(),
                    path: &["Clip.mkv".to_owned()],
                    meta: &video,
                }],
            })
            .await;
        assert!(failed.is_err());
    }

    #[tokio::test]
    async fn an_analyzed_strm_gets_its_media_info_beside_it() {
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        fs::create_dir_all(&dir).unwrap();
        let (writer, db) = handoff_writer(&dir, true, ImportStrategy::Strm).await;
        let (id, _) = handed_off(&writer, &db).await;
        let strm = dir.join("tv/job/Clip.strm");
        assert!(strm.exists());

        writer
            .write_info(&db, &item(id, "Clip.mkv"), &analyzed())
            .await;
        let nfo = fs::read_to_string(dir.join("tv/job/Clip.nfo")).unwrap();
        assert!(nfo.contains("<codec>h264</codec>"), "{nfo}");
        assert!(nfo.contains("<language>eng</language>"), "{nfo}");
        assert!(nfo.contains("<runtime>95</runtime>"), "{nfo}");
        let recorded = db.handoffs_of_item(id).await.unwrap();
        let sidecar = recorded
            .iter()
            .find(|h| h.path.ends_with("Clip.nfo"))
            .expect("the sidecar is recorded");
        assert_eq!(sidecar.size, Some(nfo.len() as u64));
        assert!(sidecar.job.is_some(), "it goes with the job");

        // The item is gone, so the daily sweep takes the STRM and its sidecar.
        writer.sweep(&db).await;
        assert!(!strm.exists());
        assert!(!dir.join("tv/job/Clip.nfo").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_configured_umask_makes_the_handoff_group_writable() {
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        let strm_dir = dir.join("strm");
        fs::create_dir_all(&dir).unwrap();
        let db = Db::connect(&format!("sqlite:{}", dir.join("db.sqlite").display()))
            .await
            .unwrap();
        let vfs = Arc::new(Vfs::new(
            db.clone(),
            Arc::new(Client::new([])),
            Budget::new(1 << 20),
            0,
            "/mnt",
        ));
        let mut settings = Settings::default();
        settings.mount.dir = "/mnt".into();
        settings.imports.strategy = ImportStrategy::Strm;
        settings.imports.strm_dir = strm_dir.display().to_string();
        settings.imports.strm_key.0 = "key".into();
        settings.network.public_url = "https://media.example".into();
        settings.imports.umask = Some("002".to_owned());
        let writer = Writer::new(vfs, (1000, 1000), &settings);

        handed_off(&writer, &db).await;

        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(&strm_dir), 0o775, "the configured STRM folder");
        assert_eq!(
            mode(&strm_dir.join("tv/job")),
            0o775,
            "a folder made below it"
        );
        assert_eq!(mode(&strm_dir.join("tv/job/Clip.strm")), 0o664);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_season_pack_is_handed_off_episode_by_episode() {
        let subtitle = b"1\n00:00:01,000 --> 00:00:02,000\nhello\n".repeat(500);
        let articles = post("s", "a.en.srt", &subtitle, 4096);
        let server = LoopbackServer::start(articles.clone()).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let client = Arc::new(Client::new([Provider {
            pool: Pool::new(endpoint, config, Downloads::new(8)).unwrap(),
            key: String::new(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]));
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        let db = Db::connect(&format!(
            "sqlite:{}",
            dir.with_extension("sqlite").display()
        ))
        .await
        .unwrap();
        let vfs = Arc::new(Vfs::new(
            db.clone(),
            client,
            Budget::new(1 << 20),
            0,
            "/mnt",
        ));
        let mut settings = Settings::default();
        settings.mount.dir = "/mnt".into();
        settings.imports.strategy = ImportStrategy::Strm;
        settings.imports.strm_dir = dir.display().to_string();
        settings.imports.strm_key.0 = "key".into();
        settings.network.public_url = "https://media.example".into();
        let writer = Writer::new(Arc::clone(&vfs), (1000, 1000), &settings);

        let sub_meta = FileMeta::Nzb(NzbFile {
            segments: Segments {
                items: articles
                    .iter()
                    .enumerate()
                    .map(|(i, a)| Segment {
                        id: a.message_id.clone(),
                        size: u32::try_from(4096.min(subtitle.len() - i * 4096)).unwrap(),
                        fallbacks: Vec::new(),
                    })
                    .collect(),
                ..Segments::default()
            },
            proof: None,
        });
        let video = FileMeta::Nzb(NzbFile {
            segments: Segments::default(),
            proof: None,
        });
        let path = |p: &str| p.split('/').map(str::to_owned).collect::<Vec<_>>();
        let names = [
            "Show.Name.S01E01.1080p.WEB-DL-GRP.mkv",
            "Show.Name.S01E02.1080p.WEB-DL-GRP.mkv",
            "Show.Name.S01E01.en.srt",
        ];
        let (first, second, srt) = (path(names[0]), path(names[1]), path(names[2]));
        let ids = [ItemId::new(), ItemId::new(), ItemId::new()];
        let job = |folder: &'static str| HandoffJob {
            job: JobId::new(),
            repair_source: None,
            category: "tv",
            folder,
            kinds: &[media::Kind::Video],
            files: [(&first, &video), (&second, &video), (&srt, &sub_meta)]
                .iter()
                .zip(ids)
                .map(|((path, meta), item)| HandoffFile {
                    item,
                    path: path.as_slice(),
                    meta,
                })
                .collect(),
        };

        let written = writer.hand_off(job("job")).await.unwrap();
        let season = dir.join("tv/job/Show Name/Season 01");
        assert_eq!(written.storage, dir.join("tv/job").display().to_string());
        let strm = fs::read_to_string(season.join("Show Name S01E01.strm")).unwrap();
        assert_eq!(strm, Config::new(&settings).strm_url(ids[0], "mkv"));
        assert!(season.join("Show Name S01E02.strm").exists());
        assert_eq!(
            fs::read(season.join("Show Name S01E01.en.srt")).unwrap(),
            subtitle
        );
        assert!(
            !dir.join("tv/job/Show.Name.S01E01.1080p.WEB-DL-GRP.strm")
                .exists(),
            "a pack's episodes leave the release layout"
        );
        let mut recorded: Vec<&str> = written.files.iter().map(|f| f.path.as_str()).collect();
        recorded.sort_unstable();
        assert_eq!(
            recorded,
            [
                season.join("Show Name S01E01.en.srt"),
                season.join("Show Name S01E01.strm"),
                season.join("Show Name S01E02.strm"),
            ]
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
        );

        // The setting off keeps the release layout, as does a release of one episode.
        let mut off = settings.clone();
        off.imports.season_pack_split = false;
        let plain = Writer::new(Arc::clone(&vfs), (1000, 1000), &off);
        let written = plain.hand_off(job("off")).await.unwrap();
        assert!(
            dir.join("tv/off/Show.Name.S01E01.1080p.WEB-DL-GRP.strm")
                .exists()
        );
        assert_eq!(written.files.len(), 3);
        let one = path("Show.Name.S03E07.1080p.mkv");
        let single = HandoffJob {
            folder: "single",
            files: vec![HandoffFile {
                item: ItemId::new(),
                path: one.as_slice(),
                meta: &video,
            }],
            ..job("single")
        };
        let written = writer.hand_off(single).await.unwrap();
        assert_eq!(
            written.files,
            [Handoff {
                path: dir
                    .join("tv/single/Show.Name.S03E07.1080p.strm")
                    .display()
                    .to_string(),
                item: written.files[0].item,
                job: written.files[0].job,
                size: None,
            }]
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn nothing_is_written_beside_a_strm_without_the_setting_or_the_strategy() {
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        fs::create_dir_all(&dir).unwrap();
        let (off, db) = handoff_writer(&dir, false, ImportStrategy::Strm).await;
        let (id, _) = handed_off(&off, &db).await;
        off.write_info(&db, &item(id, "Clip.mkv"), &analyzed())
            .await;
        assert!(!dir.join("tv/job/Clip.nfo").exists());

        let (symlinks, db) = handoff_writer(&dir, true, ImportStrategy::Symlinks).await;
        let (id, _) = handed_off(&symlinks, &db).await;
        symlinks
            .write_info(&db, &item(id, "Clip.mkv"), &analyzed())
            .await;
        assert!(!dir.join("tv/job/Clip.nfo").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn sweep_ignores_paths_that_climb_out_of_the_folder() {
        let tmp = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        let strm_dir = tmp.join("strm");
        fs::create_dir_all(strm_dir.join("sub")).unwrap();
        fs::create_dir_all(tmp.join("x")).unwrap();
        let db = Db::connect(&format!("sqlite:{}", tmp.join("db.sqlite").display()))
            .await
            .unwrap();
        let vfs = Arc::new(Vfs::new(
            db.clone(),
            Arc::new(Client::new([])),
            Budget::new(1 << 20),
            0,
            "/mnt",
        ));
        let mut settings = Settings::default();
        settings.imports.strategy = ImportStrategy::Strm;
        settings.imports.strm_dir = strm_dir.display().to_string();
        settings.imports.strm_key.0 = "key".into();
        settings.network.public_url = "https://media.example".into();
        let writer = Writer::new(vfs, (1000, 1000), &settings);

        let item = ItemId::new();
        let outside = tmp.join("outside.strm");
        fs::write(&outside, Config::new(&settings).strm_url(item, "mkv")).unwrap();
        let climbing = Handoff {
            path: strm_dir.join("../outside.strm").display().to_string(),
            item,
            job: Some(JobId::new()),
            size: None,
        };
        db.record_handoffs(std::slice::from_ref(&climbing))
            .await
            .unwrap();
        writer.sweep(&db).await;
        assert!(outside.exists(), "a path with \"..\" is never swept");

        let inside = strm_dir.join("a.strm");
        fs::write(&inside, Config::new(&settings).strm_url(item, "mkv")).unwrap();
        let in_root = Handoff {
            path: strm_dir.join("sub/../a.strm").display().to_string(),
            ..climbing.clone()
        };
        db.record_handoffs(&[in_root]).await.unwrap();
        writer.sweep(&db).await;
        assert!(inside.exists(), "nor one that stays inside");

        // A configured root may itself hold "..".
        settings.imports.strm_dir = tmp.join("x/../strm").display().to_string();
        writer.configure(&settings);
        let below = Handoff {
            path: tmp.join("x/../strm/a.strm").display().to_string(),
            ..climbing
        };
        db.record_handoffs(&[below]).await.unwrap();
        writer.sweep(&db).await;
        assert!(!inside.exists(), "a clean path below such a root is swept");
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn discards_under_the_written_root_and_keeps_rows_it_cannot_check() {
        let tmp = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        let strm_dir = tmp.join("strm");
        fs::create_dir_all(&strm_dir).unwrap();
        fs::create_dir_all(tmp.join("elsewhere")).unwrap();
        let db = Db::connect(&format!("sqlite:{}", tmp.join("db.sqlite").display()))
            .await
            .unwrap();
        let vfs = Arc::new(Vfs::new(
            db.clone(),
            Arc::new(Client::new([])),
            Budget::new(1 << 20),
            0,
            "/mnt",
        ));
        let mut settings = Settings::default();
        settings.imports.strategy = ImportStrategy::Strm;
        settings.imports.strm_dir = strm_dir.display().to_string();
        settings.imports.strm_key.0 = "key".into();
        settings.network.public_url = "https://media.example".into();
        let writer = Writer::new(vfs, (1000, 1000), &settings);

        let video = vec!["a.mkv".to_owned()];
        let meta = FileMeta::Nzb(NzbFile {
            segments: Segments::default(),
            proof: None,
        });
        let item = ItemId::new();
        let written = writer
            .hand_off(HandoffJob {
                job: JobId::new(),
                repair_source: None,
                category: "tv",
                folder: "job",
                kinds: &[media::Kind::Video],
                files: vec![HandoffFile {
                    item,
                    path: &video,
                    meta: &meta,
                }],
            })
            .await
            .unwrap();
        let strm = strm_dir.join("tv/job/a.strm");
        assert!(strm.exists());
        let mut moved = settings.clone();
        moved.imports.strm_dir = tmp.join("other").display().to_string();
        writer.configure(&moved);
        writer.discard(&written);
        assert!(!strm.exists(), "removed below the folder it was written in");
        writer.configure(&settings);

        let planted = tmp.join("elsewhere/a.strm");
        fs::write(&planted, Config::new(&settings).strm_url(item, "mkv")).unwrap();
        std::os::unix::fs::symlink(tmp.join("elsewhere"), strm_dir.join("s")).unwrap();
        let h = Handoff {
            path: strm_dir.join("s/a.strm").display().to_string(),
            item,
            job: Some(JobId::new()),
            size: None,
        };
        db.record_handoffs(std::slice::from_ref(&h)).await.unwrap();
        writer.sweep(&db).await;
        assert!(planted.exists());
        assert_eq!(
            db.stale_handoffs().await.unwrap().len(),
            1,
            "a row below a symlinked folder stays for a later sweep"
        );
        fs::remove_file(strm_dir.join("s")).unwrap();
        writer.sweep(&db).await;
        assert_eq!(db.stale_handoffs().await.unwrap(), []);
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn a_hung_strm_directory_call_gives_up_and_undoes_its_late_result() {
        let busy = Arc::new(tokio::sync::Mutex::new(()));
        let (release, hang) = std::sync::mpsc::channel::<()>();
        let (undone, late) = tokio::sync::oneshot::channel();
        let (finish_cleanup, cleanup) = std::sync::mpsc::channel::<()>();
        let hung = bounded(
            &busy,
            Duration::from_millis(50),
            move |progress| {
                progress.fetch_add(1, Ordering::Relaxed);
                let _ = hang.recv();
                Ok(1)
            },
            move |result| {
                let _ = undone.send(result);
                let _ = cleanup.recv();
            },
        )
        .await;
        assert!(hung.unwrap_err().contains("did not answer"));

        let second = bounded(&busy, Duration::from_secs(5), |_| Ok(2), |_| {}).await;
        assert!(
            second.unwrap_err().contains("not answered"),
            "no second call while the first hangs"
        );

        release.send(()).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), late)
                .await
                .unwrap(),
            Ok(1),
            "the late result reaches cleanup"
        );
        let during_cleanup = bounded(&busy, Duration::from_secs(5), |_| Ok(2), |_| {}).await;
        assert!(
            during_cleanup.unwrap_err().contains("not answered"),
            "cleanup keeps the gate"
        );

        finish_cleanup.send(()).unwrap();
        drop(
            tokio::time::timeout(Duration::from_secs(5), busy.lock())
                .await
                .unwrap(),
        );
        let third = bounded(&busy, Duration::from_secs(5), |_| Ok(3), |_| {}).await;
        assert_eq!(third, Ok(3));
    }

    #[tokio::test]
    async fn a_hung_folder_refuses_only_probes_of_itself() {
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        let db = Db::connect(&format!(
            "sqlite:{}",
            dir.with_extension("sqlite").display()
        ))
        .await
        .unwrap();
        let vfs = Arc::new(Vfs::new(
            db,
            Arc::new(Client::new([])),
            Budget::new(1 << 20),
            0,
            "/mnt",
        ));
        let mut settings = Settings::default();
        settings.imports.strategy = ImportStrategy::Strm;
        settings.imports.strm_dir = dir.join("strm").display().to_string();
        let writer = Writer::new(vfs, (1000, 1000), &settings);
        let current = settings.imports.strm_dir.clone();
        let candidate = dir.join("other").display().to_string();
        let refused = |r: Result<(), String>| {
            r.unwrap_err()
                .contains("has not answered an earlier request yet")
        };

        // A call into the current folder still running.
        let held = writer.busy.try_lock().unwrap();
        assert!(refused(writer.probe(&current, &settings.imports).await));
        assert_eq!(writer.probe(&candidate, &settings.imports).await, Ok(()));
        drop(held);

        // A candidate probe that has not returned.
        let held = writer.probing.try_lock().unwrap();
        assert!(refused(writer.probe(&candidate, &settings.imports).await));
        assert_eq!(writer.probe(&current, &settings.imports).await, Ok(()));
        assert_eq!(writer.taken("tv", "job").await, Ok(false));
        drop(held);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_probe_makes_the_folder_with_the_modes_it_is_given() {
        let dir = std::env::temp_dir().join(format!("infinidysk-handoff-{}", ItemId::new()));
        fs::create_dir_all(&dir).unwrap();
        // The writer still holds the settings before the save, without a umask.
        let (writer, _db) = handoff_writer(&dir, false, ImportStrategy::Strm).await;
        let mut imports = Settings::default().imports;
        imports.umask = Some("002".to_owned());
        let candidate = dir.join("strm");

        writer
            .probe(&candidate.display().to_string(), &imports)
            .await
            .unwrap();

        assert_eq!(
            fs::metadata(&candidate).unwrap().mode() & 0o777,
            0o775,
            "the folder the probe made follows the settings being saved"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn videos_sharing_a_stem_keep_their_extension() {
        let path = |p: &str| p.split('/').map(str::to_owned).collect::<Vec<_>>();
        let paths = [
            path("a.mkv"),
            path("a.en.srt"),
            path("b.mkv"),
            path("B.mp4"),
            path("s1/a.mkv"),
        ];
        let paths: Vec<&[String]> = paths.iter().map(Vec::as_slice).collect();
        assert_eq!(
            strm_names(&paths, &[None, None, None, None, None]),
            [
                Some("a.strm".to_owned()),
                None,
                Some("b.mkv.strm".to_owned()),
                Some("B.mp4.strm".to_owned()),
                Some("a.strm".to_owned()),
            ]
        );
    }

    #[test]
    fn reads_the_item_back_from_any_strm_url() {
        let id = ItemId::new();
        let c = Config {
            strategy: ImportStrategy::Strm,
            strm_dir: String::new(),
            public_url: "https://media.example/dysk".to_owned(),
            strm_key: "k".to_owned(),
            strm_probe: false,
            season_pack_split: true,
            mount_dir: String::new(),
            modes: Modes::default(),
        };
        assert_eq!(strm_item(&c.strm_url(id, "mkv")), Some(id));
        let other_host = format!("http://old:3000/view/{}?downloadKey=x\n", id.ids_path());
        assert_eq!(strm_item(&other_host), Some(id));
        assert_eq!(strm_item("https://example/content/a.mkv"), None);
    }
}
