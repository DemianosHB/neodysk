//! Imported (altmount and Decypharr) legacy pointers: matching them against `legacy_paths`,
//! the library sweep that rewrites them to native pointers, and the retirement of the
//! compatibility flags once the sweep is clean and nothing uses them.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::mem::DropGuard;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use infinidysk_core::ItemId;
use infinidysk_db::{Db, now_ms};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::gate::{Gated, Gates, folder_of};
use super::{
    Confirmed, FORM_KEY, GRACE_MS, HOUR_MS, LegacyView, Library, Pointer, SWEEP_PACE, Sweep,
    Target, dir_exists, folders, holds, link_item, mount_dirs, mount_dirs_of, mount_up, parse_strm,
    pointer_modes, put, resolve_link, try_stored,
};
use crate::config::{ConfigStore, LibraryDir, Settings};
use crate::confined::{Publish, Root};
use crate::handoff::MAX_STRM_BYTES;
use crate::upgrade::{
    ALTMOUNT_PATHS_KEY, ALTMOUNT_USES, AltmountPaths, AltmountStrm, DECYPHARR_PATHS_KEY,
    PathSource, flush_altmount_strm, flush_imported_paths,
};

/// Config key: the [`Sweep`] of altmount's path-based symlinks.
#[cfg(test)]
pub(super) const ALTMOUNT_PATHS_SWEEP_KEY: &str = PathSource::Altmount.sweep_key();
/// Config key: the [`Sweep`] of altmount's `/api/files/stream` STRM files.
#[cfg(test)]
pub(super) const ALTMOUNT_STRM_SWEEP_KEY: &str = PathSource::Altmount.strm_sweep_key();

/// Sweep retirement guard: no complete clean sweep has been persisted since boot.
const SWEEP_UNVERIFIED: u8 = 0;
/// Sweep retirement guard: a complete clean sweep was persisted in this process.
const SWEEP_VERIFIED: u8 = 1;
/// Sweep retirement guard: clearing `clean_ms` failed to persist in this process.
const SWEEP_UNCLEAN: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SweepSave {
    Partial,
    Completed,
}

/// Characters kept literal in an altmount STRM `path=` query value on rollback.
const ALTMOUNT_QUERY_PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'/');

/// Matcher for imported symlinks and altmount `/api/files/stream` STRM files against
/// persisted `legacy_paths`.
#[derive(Clone, Debug, Default)]
pub(crate) struct AltmountMatcher {
    mount_dirs: Vec<String>,
    decypharr_mount: Option<String>,
    decypharr_streams: Option<std::sync::Arc<infinidysk_webdav::DecypharrStreams>>,
    strm_key_hashes: Vec<String>,
    legacy_paths: HashMap<String, ItemId>,
    paths_enabled: bool,
    strm_enabled: bool,
}

/// Classification of one filesystem entry as an altmount legacy pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AltmountMatch {
    /// Symlink pointing to `<mount_dir>/<virtual_path>` matching `legacy_paths`.
    Symlink { item: ItemId, text: String },
    /// `.strm` file pointing to `/api/files/stream` with a matching `download_key` and
    /// unambiguous `legacy_paths` target.
    Strm { item: ItemId, text: String },
    /// `.strm` file with a matching `download_key` whose query decoding candidates resolve
    /// to more than one distinct item in `legacy_paths`.
    AmbiguousStrm,
}

impl AltmountMatcher {
    pub(crate) fn new(
        mut mount_dirs: Vec<String>,
        strm_key_hashes: Vec<String>,
        legacy_paths: HashMap<String, ItemId>,
        paths_enabled: bool,
        strm_enabled: bool,
    ) -> Self {
        for dir in &mut mount_dirs {
            let trimmed = dir.trim_end_matches('/');
            if trimmed.len() != dir.len() {
                *dir = trimmed.to_owned();
            }
        }
        mount_dirs.retain(|d| !d.is_empty());
        mount_dirs.sort();
        mount_dirs.dedup();
        Self {
            mount_dirs,
            decypharr_mount: None,
            decypharr_streams: None,
            strm_key_hashes,
            legacy_paths,
            paths_enabled,
            strm_enabled,
        }
    }

    fn with_source(mut self, source: PathSource, paths: Option<&AltmountPaths>) -> Self {
        if source == PathSource::Decypharr {
            self.decypharr_mount = paths.map(|p| p.mount_dir.trim_end_matches('/').to_owned());
        }
        self
    }

    /// Match a resolved target against `legacy_paths`, ignoring native `/.ids/` links.
    fn match_symlink(&self, resolved: &Path) -> Option<ItemId> {
        if !self.paths_enabled || self.legacy_paths.is_empty() {
            return None;
        }
        for mount in &self.mount_dirs {
            let Ok(rest) = resolved.strip_prefix(mount) else {
                continue;
            };
            let Some(vpath) = rest.to_str() else {
                continue;
            };
            let vpath = vpath.trim_matches('/');
            if vpath.is_empty() || vpath.starts_with(".ids/") || vpath == ".ids" {
                return None;
            }
            // /nzbs is native on the new mount. Only old Decypharr symlinks
            // get this alias, never VFS lookups or unrelated debrid targets.
            if self.decypharr_mount.as_ref() == Some(mount)
                && let Some(rest) = vpath.strip_prefix("nzbs/")
                && let Some(&item) = self.legacy_paths.get(&format!("__all__/{rest}"))
            {
                return Some(item);
            }
            if let Some(&item) = self.legacy_paths.get(vpath) {
                return Some(item);
            }
        }
        None
    }

    /// Resolves an altmount `/api/files/stream` STRM body. Returns `None` for unknown URLs
    /// or non-matching keys, `Some(Ok(item))` for an unambiguous `legacy_paths` match, and
    /// `Some(Err(()))` when multiple decoding candidates match different items.
    pub(crate) fn match_strm(&self, text: &str) -> Option<Result<ItemId, ()>> {
        match self.match_strm_items(text).as_slice() {
            [] => None,
            [item] => Some(Ok(*item)),
            _ => Some(Err(())),
        }
    }

    /// Every distinct `legacy_paths` item the decoding candidates of an altmount
    /// `/api/files/stream` STRM body name, in candidate order; empty for unknown URLs or
    /// non-matching keys.
    pub(crate) fn match_strm_items(&self, text: &str) -> Vec<ItemId> {
        let mut matched = Vec::new();
        if let Some(streams) = &self.decypharr_streams {
            return streams.match_url(text).into_iter().collect();
        }
        if !self.strm_enabled || self.strm_key_hashes.is_empty() || self.legacy_paths.is_empty() {
            return matched;
        }
        let Some(query) = altmount_stream_query(text) else {
            return matched;
        };
        let params = infinidysk_webdav::parse_altmount_stream(query);
        let key_ok = params.download_key.as_deref().is_some_and(|got| {
            infinidysk_webdav::verify_altmount_download_key(&self.strm_key_hashes, got)
        });
        if !key_ok {
            return matched;
        }
        for candidate in &params.paths {
            let Some(vpath) = normalize_virtual_path(candidate) else {
                continue;
            };
            if let Some(&item) = self.legacy_paths.get(&vpath)
                && !matched.contains(&item)
            {
                matched.push(item);
            }
        }
        matched
    }

    pub(crate) fn classify_entry(
        &self,
        path: &Path,
        meta: &fs::Metadata,
    ) -> io::Result<Option<AltmountMatch>> {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy()) else {
            return Ok(None);
        };
        if name.starts_with('.') && name.ends_with(".partial") {
            return Ok(None);
        }
        if meta.file_type().is_symlink() {
            if !self.paths_enabled {
                return Ok(None);
            }
            let text = fs::read_link(path)?.to_string_lossy().into_owned();
            return Ok(self
                .match_symlink(&resolve_link(path, &text, &self.mount_dirs)?)
                .map(|item| AltmountMatch::Symlink { item, text }));
        }
        let is_strm = name
            .rsplit_once('.')
            .is_some_and(|(_, e)| e.eq_ignore_ascii_case("strm"));
        if !meta.is_file() || !is_strm || meta.len() > MAX_STRM_BYTES || !self.strm_enabled {
            return Ok(None);
        }
        let text = match read_strm(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(match self.match_strm(&text) {
            Some(Ok(item)) => Some(AltmountMatch::Strm { item, text }),
            Some(Err(())) => Some(AltmountMatch::AmbiguousStrm),
            None => None,
        })
    }
}

/// Admit hits again if saving the retirement fails or the request is cancelled.
fn clear_retired_bit(counter: &AtomicU64) {
    counter.fetch_and(!infinidysk_webdav::ALTMOUNT_RETIRED_BIT, Ordering::Release);
}

/// Extracts the query string from an HTTP(S) URL whose path ends with `/api/files/stream`.
/// Leaves non-HTTP URLs, empty authorities, and other endpoints untouched.
fn altmount_stream_query(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if trimmed.contains(['\n', '\r']) {
        return None;
    }
    let after_scheme = ["http://", "https://"].iter().find_map(|scheme| {
        let head = trimmed.get(..scheme.len())?;
        let rest = trimmed.get(scheme.len()..)?;
        (head.eq_ignore_ascii_case(scheme) && !rest.is_empty()).then_some(rest)
    })?;
    // A raw `#` starts the fragment, which a client never sends; `%23` stays in the value.
    let without_fragment = after_scheme
        .split_once('#')
        .map_or(after_scheme, |(url, _)| url);
    let (before_query, query) = without_fragment.split_once('?')?;
    let (authority, path) = before_query.split_once('/')?;
    if authority.is_empty() {
        return None;
    }
    let path_clean = format!("/{}", path.trim_end_matches('/'));
    if path_clean.ends_with("/api/files/stream") {
        Some(query)
    } else {
        None
    }
}

/// Normalizes a decoded altmount virtual path identically to `Vfs::lookup_legacy_stream`.
fn normalize_virtual_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|p| *p == "." || *p == ".." || p.contains('\0'))
    {
        return None;
    }
    Some(parts.join("/"))
}

/// Resolves active altmount legacy pointers for the library walk of maintenance: which item
/// an altmount symlink or STRM file still plays, so unlinked cleanup keeps it.
#[derive(Clone, Debug, Default)]
pub(crate) struct PointerResolver {
    mount_dirs: Vec<String>,
    altmount: Option<AltmountMatcher>,
}

impl PointerResolver {
    pub(crate) async fn load(db: &Db, settings: &Settings) -> Result<Self, String> {
        let confirmed: Option<Confirmed> = try_stored(db, FORM_KEY).await?;
        let mut dirs = mount_dirs_of(confirmed.unwrap_or_default(), settings);
        let source = PathSource::from_config(&db.config().await.map_err(|e| e.to_string())?);
        let paths_state: Option<AltmountPaths> = try_stored(db, source.key()).await?;
        let strm_state: Option<AltmountStrm> = try_stored(db, source.strm_key()).await?;
        let paths_enabled = paths_state.is_some();
        let strm_enabled = strm_state
            .as_ref()
            .is_some_and(|s| source == PathSource::Decypharr || !s.key_hashes.is_empty());
        if let Some(p) = &paths_state
            && !p.mount_dir.trim_end_matches('/').is_empty()
        {
            dirs.push(p.mount_dir.trim_end_matches('/').to_owned());
            dirs.sort();
            dirs.dedup();
        }
        let altmount = if paths_enabled || strm_enabled {
            let legacy_paths = if paths_enabled || source == PathSource::Altmount {
                db.legacy_path_entries()
                    .await
                    .map_err(|e| format!("could not load imported legacy_paths: {e}"))?
                    .into_iter()
                    .collect()
            } else {
                HashMap::new()
            };
            let mut matcher = AltmountMatcher::new(
                dirs.clone(),
                strm_state
                    .as_ref()
                    .map_or_else(Vec::new, |s| s.key_hashes.clone()),
                legacy_paths,
                paths_enabled,
                strm_enabled,
            )
            .with_source(source, paths_state.as_ref());
            if source == PathSource::Decypharr
                && let Some(cfg) = strm_state
            {
                matcher.decypharr_streams = Some(std::sync::Arc::new(
                    infinidysk_webdav::DecypharrStreams::load(
                        db,
                        &cfg.origin,
                        cfg.decypharr_export.as_ref().map(|e| e.route.as_str()),
                    )
                    .await
                    .map_err(|e| e.to_string())?,
                ));
            }
            Some(matcher)
        } else {
            None
        };
        Ok(Self {
            mount_dirs: dirs,
            altmount,
        })
    }

    /// `HolyArrs` places absolute symlinks directly into the permanent mount.
    pub(crate) fn permanent(&self, roots: &[PathBuf], path: &Path) -> io::Result<Option<ItemId>> {
        let root = crate::confined::Root::below(roots, path)?;
        if root.entry(path)? != Some(crate::confined::Entry::Link) {
            return Ok(None);
        }
        let link = PathBuf::from(root.read_link(path)?);
        if !link.is_absolute()
            || link
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Ok(None);
        }
        Ok(self
            .mount_dirs
            .iter()
            .find_map(|m| ItemId::from_ids_path(link.strip_prefix(m).ok()?.to_str()?)))
    }

    /// The item pointed to by `path`, checking native pointers first and then active
    /// altmount symlinks and STRM files. A missing `path` is an error too.
    pub(crate) fn pointed(&self, path: &Path) -> io::Result<Option<ItemId>> {
        let meta = fs::symlink_metadata(path)?;
        if let Some(item) = super::pointed(path, &meta, &self.mount_dirs)? {
            return Ok(Some(item));
        }
        let Some(matcher) = &self.altmount else {
            return Ok(None);
        };
        Ok(match matcher.classify_entry(path, &meta)? {
            Some(AltmountMatch::Symlink { item, .. } | AltmountMatch::Strm { item, .. }) => {
                Some(item)
            }
            Some(AltmountMatch::AmbiguousStrm) | None => None,
        })
    }

    /// Resolves a link at `path` reading `text` as the library sweep does, so a relative
    /// link keeps the configured spelling of a mount reached through an alias.
    pub(crate) fn resolve_link(&self, path: &Path, text: &str) -> io::Result<PathBuf> {
        resolve_link(path, text, &self.mount_dirs)
    }

    /// The imported item a link resolved by [`Self::resolve_link`] points to.
    pub(crate) fn imported_link(&self, resolved: &Path) -> Option<ItemId> {
        self.altmount.as_ref()?.match_symlink(resolved)
    }

    /// Resolves an altmount STRM body (for a walk that already read the `.strm` file). An
    /// ambiguous URL names every item it may play, so maintenance keeps them all even though
    /// the sweep leaves that STRM unrewritten.
    pub(crate) fn altmount_strm(&self, text: &str) -> Vec<ItemId> {
        self.altmount
            .as_ref()
            .map_or_else(Vec::new, |m| m.match_strm_items(text))
    }
}

#[derive(Debug, Default)]
struct AltmountWalk {
    found: Vec<(PathBuf, AltmountMatch)>,
    unread: usize,
    reason: Option<String>,
}

async fn walk_altmount(
    gates: &Gates,
    root: &str,
    matcher: &AltmountMatcher,
    skip: &[PathBuf],
) -> Result<AltmountWalk, Gated> {
    let (dir, matcher, skip) = (PathBuf::from(root), matcher.clone(), skip.to_vec());
    gates
        .run(Path::new(root), move |progress| {
            if (matcher.decypharr_mount.is_some() || matcher.decypharr_streams.is_some())
                && !fs::metadata(&dir)?.is_dir()
            {
                return Err(io::Error::other("library root is not a directory"));
            }
            let mut out = AltmountWalk::default();
            let populated = walk_dir(&dir, &matcher, &skip, &mut out, progress)?;
            // An offline volume can leave an empty directory at its mount point.
            if (matcher.decypharr_mount.is_some() || matcher.decypharr_streams.is_some())
                && !populated
            {
                return Err(io::Error::other("library root is empty"));
            }
            Ok(out)
        })
        .await
}

fn walk_dir(
    dir: &Path,
    matcher: &AltmountMatcher,
    skip: &[PathBuf],
    out: &mut AltmountWalk,
    progress: &AtomicUsize,
) -> io::Result<bool> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        paths.push(entry?.path());
        progress.fetch_add(1, Ordering::Relaxed);
    }
    let populated = !paths.is_empty();
    paths.sort();
    for path in paths {
        if skip.contains(&path) {
            continue;
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        progress.fetch_add(1, Ordering::Relaxed);
        // Never follow a directory symlink.
        if meta.is_dir() {
            match walk_dir(&path, matcher, skip, out, progress) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        } else {
            match matcher.classify_entry(&path, &meta) {
                Ok(Some(m)) => out.found.push((path, m)),
                Ok(None) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    out.unread += 1;
                    out.reason
                        .get_or_insert_with(|| format!("{}: {error}", path.display()));
                }
            }
        }
    }
    Ok(populated)
}

// Decypharr reconciles its own export. Never rewrite that tree in place.
async fn separate_export(gates: &Gates, original: &Path, root: &Path) -> Result<bool, Gated> {
    if infinidysk_config::paths_overlap(original, root) {
        return Ok(false);
    }
    // Each worker holds its own folder's gate even if the caller times out.
    let source = original.to_owned();
    let export = gates
        .run(original, move |_| {
            // A missing export may be visible only inside Decypharr's container.
            // Its nearest existing parent cannot identify the backing filesystem.
            let path = fs::canonicalize(&source)?;
            if !fs::metadata(&path)?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            Ok(path)
        })
        .await
        .map_err(|error| match error {
            Gated::Failed(reason) => Gated::Failed(format!(
                "Mount the original Decypharr export read-only at its configured path ({reason})"
            )),
            stalled @ Gated::Stalled(_) => stalled,
        })?;
    #[cfg(target_os = "linux")]
    let container = infinidysk_mount::in_container().await;
    let path = root.to_owned();
    gates
        .run(root, move |_| {
            let library = infinidysk_config::resolve_mount_blocking(&path)?;
            let overlap = infinidysk_config::paths_overlap(&export, &library);
            #[cfg(target_os = "linux")]
            let overlap =
                overlap || infinidysk_mount::export_overlaps_library(&export, &library, container)?;
            Ok(!overlap)
        })
        .await
}

async fn strm_root_for(
    gates: &Gates,
    settings: &Settings,
    cfg: &AltmountStrm,
) -> Result<Option<String>, Gated> {
    if let Some(export) = &cfg.decypharr_export {
        for dir in &settings.imports.library_dirs {
            if !separate_export(gates, Path::new(&export.path), Path::new(&dir.path)).await? {
                return Err(Gated::Failed(
                    "Choose a separate writable copy of the Decypharr export as a library folder"
                        .into(),
                ));
            }
        }
    } else if !settings.imports.strm_dir.is_empty()
        && dir_exists(gates, &settings.imports.strm_dir).await?
    {
        return Ok(Some(settings.imports.strm_dir.clone()));
    }
    Ok(None)
}

struct CompletedScan<'a> {
    wake_gen: u64,
    dirs: &'a [LibraryDir],
    config: &'a ConfigStore,
    paths: bool,
    strm: bool,
}

impl Library {
    pub(super) fn altmount_paths_accepted(&self) -> bool {
        self.parts.vfs.legacy_paths_enabled()
    }

    pub(super) fn altmount_strm_accepted(&self) -> bool {
        self.parts
            .dav
            .access
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .altmount_strm
            .is_some()
    }

    /// Flushes pending imported compatibility hits and retires either flag once its
    /// library sweep has been clean and unused for 7 days (`GRACE_MS`). Read errors keep
    /// the flag active so an unknown state never triggers premature retirement. Holds
    /// [`ALTMOUNT_USES`] and `self.altmount` and claims [`infinidysk_webdav::ALTMOUNT_RETIRED_BIT`]
    /// via CAS before writing to the database, so no concurrent or in-flight hit can slip
    /// past automatic retirement.
    pub(super) async fn tick_altmount(&self, now: i64) {
        self.tick_compatibility(now, None).await;
    }

    /// `completed_scan` is the wake generation and the library folders of the pass that
    /// just finished, plus the settings the caller read before its write permit, in the
    /// order a settings save takes them. The caller keeps that guard through retirement.
    async fn tick_compatibility(&self, now: i64, completed_scan: Option<CompletedScan<'_>>) {
        let _uses = ALTMOUNT_USES.lock().await;
        let _guard = self.altmount.lock().await;
        if let Some(uses) = self.parts.vfs.legacy_paths_uses() {
            flush_imported_paths(&self.parts.db, &uses, self.parts.path_source).await;
        }
        let verified = completed_scan.filter(|scan| {
            scan.wake_gen == self.altmount_wake_gen.load(Ordering::Acquire)
                && scan.config.settings().imports.library_dirs == scan.dirs
        });
        if self.altmount_paths_accepted()
            && self.altmount_paths_sweep.load(Ordering::Acquire) == SWEEP_VERIFIED
            && let Ok(Some(state)) =
                try_stored::<AltmountPaths>(&self.parts.db, self.parts.path_source.key()).await
            && let Ok(Some(sweep)) =
                try_stored::<Sweep>(&self.parts.db, self.parts.path_source.sweep_key()).await
            && retirement_ms(sweep.clean_ms, state.last_used_ms, SWEEP_VERIFIED)
                .is_some_and(|retires| retires <= now)
            && let Some(counter) = self.parts.vfs.legacy_paths_uses()
        {
            // The regular tick precedes the scan. At expiry, force a fresh pass
            // and retire only from that pass, unless another scan was requested.
            // The caller's settings guard keeps saves out until retirement commits.
            // The sweep lock serializes wake requests, but a settings writer does not take it.
            let scanned = verified.as_ref().is_some_and(|scan| scan.paths);
            if self.parts.path_source == PathSource::Decypharr && !scanned {
                self.altmount_paths_sweep
                    .store(SWEEP_UNVERIFIED, Ordering::Release);
            } else if counter
                .compare_exchange(
                    0,
                    infinidysk_webdav::ALTMOUNT_RETIRED_BIT,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                if self.finish_retire_altmount_paths(&counter).await.is_ok() {
                    info!(
                        "retired imported symlink paths: no library symlink and no playback used them for 7 days"
                    );
                }
            } else {
                // A hit was admitted concurrently; flush it so last_used_ms resets the clock.
                flush_imported_paths(&self.parts.db, &counter, self.parts.path_source).await;
            }
        }
        if let Some(uses) = self.altmount_strm_uses() {
            flush_altmount_strm(&self.parts.db, &uses, self.parts.path_source).await;
        }
        if self.altmount_strm_accepted()
            && self.altmount_strm_sweep.load(Ordering::Acquire) == SWEEP_VERIFIED
            && let Ok(Some(state)) =
                try_stored::<AltmountStrm>(&self.parts.db, self.parts.path_source.strm_key()).await
            && let Ok(Some(sweep)) =
                try_stored::<Sweep>(&self.parts.db, self.parts.path_source.strm_sweep_key()).await
            && retirement_ms(sweep.clean_ms, state.last_used_ms, SWEEP_VERIFIED)
                .is_some_and(|retires| retires <= now)
            && let Some(counter) = self.altmount_strm_uses()
        {
            if self.parts.path_source == PathSource::Decypharr
                && !verified.as_ref().is_some_and(|scan| scan.strm)
            {
                self.altmount_strm_sweep
                    .store(SWEEP_UNVERIFIED, Ordering::Release);
            } else if counter
                .compare_exchange(
                    0,
                    infinidysk_webdav::ALTMOUNT_RETIRED_BIT,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                if self.finish_retire_altmount_strm(&counter).await.is_ok() {
                    info!(
                        "retired imported STRM support: no library STRM and no player used it for 7 days"
                    );
                }
            } else {
                flush_altmount_strm(&self.parts.db, &counter, self.parts.path_source).await;
            }
        }
        if self.altmount_cleanup.load(Ordering::Relaxed) {
            self.maybe_clear_legacy_paths().await;
        }
    }

    /// The live hit counter of imported STRM compatibility, while it is accepted.
    fn altmount_strm_uses(&self) -> Option<std::sync::Arc<AtomicU64>> {
        self.parts
            .dav
            .access
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .altmount_strm
            .as_ref()
            .map(|s| std::sync::Arc::clone(&s.uses))
    }

    /// Removes the imported symlink flag, then stops accepting path-based symlinks, and
    /// clears `legacy_paths` if imported STRM compatibility is already retired. A failed
    /// save restores hit admission so a restart does not bring back a stop reported done.
    pub(super) async fn retire_altmount_paths(&self) -> Result<(), infinidysk_db::Error> {
        let _uses = ALTMOUNT_USES.lock().await;
        let _guard = self.altmount.lock().await;
        let counter = self.parts.vfs.legacy_paths_uses();
        if let Some(c) = &counter {
            c.fetch_or(infinidysk_webdav::ALTMOUNT_RETIRED_BIT, Ordering::AcqRel);
        }
        if let Some(c) = counter {
            self.finish_retire_altmount_paths(&c).await
        } else {
            self.parts
                .db
                .write_config(
                    &[],
                    &[
                        self.parts.path_source.key(),
                        self.parts.path_source.sweep_key(),
                    ],
                )
                .await?;
            self.maybe_clear_legacy_paths().await;
            Ok(())
        }
    }

    async fn finish_retire_altmount_paths(
        &self,
        counter: &AtomicU64,
    ) -> Result<(), infinidysk_db::Error> {
        let retired = DropGuard::new(counter, clear_retired_bit);
        if let Err(error) = self
            .parts
            .db
            .write_config(
                &[],
                &[
                    self.parts.path_source.key(),
                    self.parts.path_source.sweep_key(),
                ],
            )
            .await
        {
            warn!(reason = %error, "could not save retired imported symlink state");
            return Err(error);
        }
        DropGuard::dismiss(retired);
        self.altmount_paths_sweep
            .store(SWEEP_UNVERIFIED, Ordering::Release);
        self.parts.vfs.set_legacy_paths(None);
        self.maybe_clear_legacy_paths().await;
        Ok(())
    }

    /// Removes the imported STRM flag, then stops accepting `/api/files/stream` STRM URLs,
    /// and clears `legacy_paths` if imported symlink compatibility is already retired. A
    /// failed save restores hit admission so a restart does not bring back a stop reported done.
    pub(super) async fn retire_altmount_strm(&self) -> Result<(), infinidysk_db::Error> {
        let _uses = ALTMOUNT_USES.lock().await;
        let _guard = self.altmount.lock().await;
        let counter = self.altmount_strm_uses();
        if let Some(c) = &counter {
            c.fetch_or(infinidysk_webdav::ALTMOUNT_RETIRED_BIT, Ordering::AcqRel);
        }
        if let Some(c) = counter {
            self.finish_retire_altmount_strm(&c).await
        } else {
            self.parts
                .db
                .write_config(
                    &[],
                    &[
                        self.parts.path_source.strm_key(),
                        self.parts.path_source.strm_sweep_key(),
                    ],
                )
                .await?;
            self.maybe_clear_legacy_paths().await;
            Ok(())
        }
    }

    async fn finish_retire_altmount_strm(
        &self,
        counter: &AtomicU64,
    ) -> Result<(), infinidysk_db::Error> {
        let retired = DropGuard::new(counter, clear_retired_bit);
        if let Err(error) = self
            .parts
            .db
            .write_config(
                &[],
                &[
                    self.parts.path_source.strm_key(),
                    self.parts.path_source.strm_sweep_key(),
                ],
            )
            .await
        {
            warn!(reason = %error, "could not save retired imported STRM state");
            return Err(error);
        }
        DropGuard::dismiss(retired);
        self.altmount_strm_sweep
            .store(SWEEP_UNVERIFIED, Ordering::Release);
        self.parts
            .dav
            .access
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .altmount_strm = None;
        self.maybe_clear_legacy_paths().await;
        Ok(())
    }

    /// Deletes `legacy_paths` once neither flag is saved. A failed check or delete sets
    /// `altmount_cleanup`, so the next tick tries again.
    async fn maybe_clear_legacy_paths(&self) {
        if self.altmount_paths_accepted() || self.altmount_strm_accepted() {
            return;
        }
        // Double-check DB flags so we never delete `legacy_paths` while either flag exists.
        match self.parts.db.config().await {
            Ok(cfg)
                if cfg.iter().any(|(k, _)| {
                    k == ALTMOUNT_PATHS_KEY
                        || k == DECYPHARR_PATHS_KEY
                        || k == PathSource::Altmount.strm_key()
                        || k == PathSource::Decypharr.strm_key()
                }) =>
            {
                self.altmount_cleanup.store(false, Ordering::Relaxed);
                return;
            }
            Ok(_) => {}
            Err(error) => {
                self.altmount_cleanup.store(true, Ordering::Relaxed);
                warn!(reason = %error, "could not verify import flags before clearing legacy_paths");
                return;
            }
        }
        match self.parts.db.clear_legacy_paths().await {
            Ok(rows) => {
                self.altmount_cleanup.store(false, Ordering::Relaxed);
                if rows > 0 {
                    info!(
                        rows,
                        "cleared legacy_paths after both compatibility flags retired"
                    );
                }
            }
            Err(error) => {
                self.altmount_cleanup.store(true, Ordering::Relaxed);
                warn!(reason = %error, "could not clear legacy_paths");
            }
        }
    }

    pub(super) async fn altmount_paths_view(&self) -> Option<LegacyView> {
        // One snapshot covering acceptance, flush, and retirement so a view never returns
        // defaults for a mode that just retired or stopped.
        let uses_lock = ALTMOUNT_USES.lock().await;
        let guard = self.altmount.lock().await;
        if !self.altmount_paths_accepted() {
            return None;
        }
        let state: AltmountPaths = self
            .stored(self.parts.path_source.key())
            .await
            .unwrap_or_default();
        let sweep: Sweep = self
            .stored(self.parts.path_source.sweep_key())
            .await
            .unwrap_or_default();
        let guard_state = self.altmount_paths_sweep.load(Ordering::Acquire);
        let pending = self.parts.vfs.legacy_paths_uses().map_or(0, |u| {
            u.load(Ordering::Acquire) & !infinidysk_webdav::ALTMOUNT_RETIRED_BIT
        });
        drop(guard);
        drop(uses_lock);
        Some(legacy_view(
            (state.uses, state.last_used_ms),
            pending,
            &sweep,
            guard_state,
        ))
    }

    pub(super) async fn altmount_strm_view(&self) -> Option<LegacyView> {
        // One snapshot covering acceptance, flush, and retirement so a view never returns
        // defaults for a mode that just retired or stopped.
        let uses_lock = ALTMOUNT_USES.lock().await;
        let guard = self.altmount.lock().await;
        if !self.altmount_strm_accepted() {
            return None;
        }
        let state: AltmountStrm = self
            .stored(self.parts.path_source.strm_key())
            .await
            .unwrap_or_default();
        let sweep: Sweep = self
            .stored(self.parts.path_source.strm_sweep_key())
            .await
            .unwrap_or_default();
        let guard_state = self.altmount_strm_sweep.load(Ordering::Acquire);
        let pending = self.altmount_strm_uses().map_or(0, |u| {
            u.load(Ordering::Acquire) & !infinidysk_webdav::ALTMOUNT_RETIRED_BIT
        });
        drop(guard);
        drop(uses_lock);
        Some(legacy_view(
            (state.uses, state.last_used_ms),
            pending,
            &sweep,
            guard_state,
        ))
    }

    /// Resets `next_ms` on active imported pointer sweeps so a manual library check runs them right
    /// away without waiting 24 hours. Uses atomic `update_config_entry` so retired sweep
    /// keys are never resurrected, and bumps `altmount_wake_gen` so an in-flight sweep
    /// preserves this request when it finishes.
    pub(super) async fn wake_altmount_sweeps(&self) {
        let _writing = self.parts.db.write_permit().await;
        let _guard = self.altmount.lock().await;
        self.altmount_wake_gen.fetch_add(1, Ordering::AcqRel);
        for (active, key) in [
            (
                self.altmount_paths_accepted(),
                self.parts.path_source.sweep_key(),
            ),
            (
                self.altmount_strm_accepted(),
                self.parts.path_source.strm_sweep_key(),
            ),
        ] {
            if !active {
                continue;
            }
            if let Err(error) = self
                .parts
                .db
                .update_config_entry(key, |current| {
                    let mut s: Sweep = serde_json::from_str(current).ok()?;
                    s.next_ms = 0;
                    serde_json::to_string(&s).ok()
                })
                .await
            {
                warn!(reason = %error, key, "could not reset imported pointer sweep schedule");
            }
        }
    }

    /// Rewrites imported symlinks to `/.ids` and altmount `.strm` files to native signed
    /// URLs in place while nothing streams or imports, sharing one walk per folder when
    /// both sweeps are due.
    pub(super) async fn sweep_altmount(&self, cancel: &CancellationToken) {
        self.sweep_altmount_at(cancel, now_ms()).await;
    }

    async fn sweep_altmount_at(&self, cancel: &CancellationToken, now: i64) {
        let paths_on = self.altmount_paths_accepted();
        let strm_on = self.altmount_strm_accepted();
        if (!paths_on && !strm_on) || (self.parts.busy)() {
            return;
        }
        let wake_gen = self.altmount_wake_gen.load(Ordering::Acquire);
        let paths_guard = self.altmount_paths_sweep.load(Ordering::Acquire);
        let strm_guard = self.altmount_strm_sweep.load(Ordering::Acquire);
        let mut paths_state: Sweep = if paths_on {
            self.stored(self.parts.path_source.sweep_key())
                .await
                .unwrap_or_default()
        } else {
            Sweep::default()
        };
        if paths_guard == SWEEP_UNCLEAN {
            paths_state.clean_ms = None;
        }
        let mut strm_state: Sweep = if strm_on {
            self.stored(self.parts.path_source.strm_sweep_key())
                .await
                .unwrap_or_default()
        } else {
            Sweep::default()
        };
        if strm_guard == SWEEP_UNCLEAN {
            strm_state.clean_ms = None;
        }
        let mut paths_due = paths_on
            && (now >= paths_state.next_ms
                || paths_guard == SWEEP_UNCLEAN
                || (paths_guard == SWEEP_UNVERIFIED
                    && paths_state.clean_ms.is_some_and(|c| c + GRACE_MS <= now)));
        let mut strm_due = strm_on
            && (now >= strm_state.next_ms
                || strm_guard == SWEEP_UNCLEAN
                || (strm_guard == SWEEP_UNVERIFIED
                    && strm_state.clean_ms.is_some_and(|c| c + GRACE_MS <= now)));
        if !paths_due && !strm_due {
            return;
        }

        let settings = self.settings().await;
        let target = Target::of(&settings);
        let paths_cfg: Option<AltmountPaths> = if paths_due {
            match try_stored::<AltmountPaths>(&self.parts.db, self.parts.path_source.key()).await {
                Ok(Some(cfg)) => Some(cfg),
                Ok(None) => {
                    // Retired concurrently or missing while runtime is active: do not mark clean.
                    paths_due = false;
                    None
                }
                Err(reason) => {
                    warn!(%reason, "could not read imported symlink config; deferring symlink sweep");
                    paths_due = false;
                    self.defer_altmount_sweeps(
                        true,
                        &mut paths_state,
                        false,
                        &mut strm_state,
                        now + HOUR_MS,
                        wake_gen,
                    )
                    .await;
                    None
                }
            }
        } else {
            None
        };
        let strm_cfg: Option<AltmountStrm> = if strm_due {
            match try_stored::<AltmountStrm>(&self.parts.db, self.parts.path_source.strm_key())
                .await
            {
                Ok(Some(cfg))
                    if self.parts.path_source == PathSource::Decypharr
                        || !cfg.key_hashes.is_empty() =>
                {
                    Some(cfg)
                }
                Ok(_) => {
                    strm_due = false;
                    None
                }
                Err(reason) => {
                    warn!(%reason, "could not read imported STRM config; deferring STRM sweep");
                    strm_due = false;
                    self.defer_altmount_sweeps(
                        false,
                        &mut paths_state,
                        true,
                        &mut strm_state,
                        now + HOUR_MS,
                        wake_gen,
                    )
                    .await;
                    None
                }
            }
        } else {
            None
        };
        if !paths_due && !strm_due {
            return;
        }

        let legacy_map: HashMap<String, ItemId> = match self.parts.db.legacy_path_entries().await {
            Ok(entries) => entries.into_iter().collect(),
            Err(error) => {
                warn!(reason = %error, "could not read legacy_paths for imported pointer sweep");
                return;
            }
        };

        let mut known_mounts = mount_dirs(&self.parts.db, &settings).await;
        known_mounts.push(self.parts.mount_dir.trim_end_matches('/').to_owned());
        if let Some(p) = &paths_cfg
            && !p.mount_dir.trim_end_matches('/').is_empty()
        {
            known_mounts.push(p.mount_dir.trim_end_matches('/').to_owned());
        }
        known_mounts.retain(|d| !d.is_empty());
        known_mounts.sort();
        known_mounts.dedup();

        let mut skip: Vec<PathBuf> = known_mounts
            .iter()
            .chain(std::iter::once(&settings.imports.strm_dir))
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        for raw in skip.clone() {
            let path = raw.clone();
            if let Ok(resolved) = self.gates.run(&raw, move |_| fs::canonicalize(path)).await {
                skip.push(resolved);
            }
        }

        // A stalled export delays only STRM migration. Symlinks use the library roots.
        let mut strm_root = None;
        if let Some(cfg) = &strm_cfg {
            let checked = tokio::select! {
                () = cancel.cancelled() => return,
                result = strm_root_for(&self.gates, &settings, cfg) => result,
            };
            match checked {
                Ok(root) => strm_root = root,
                Err(error) => {
                    if let Gated::Failed(reason) = error {
                        warn!(reason, "deferring STRM migration");
                    }
                    strm_due = false;
                    self.defer_altmount_sweeps(
                        false,
                        &mut paths_state,
                        true,
                        &mut strm_state,
                        now + HOUR_MS,
                        wake_gen,
                    )
                    .await;
                    if !paths_due {
                        return;
                    }
                }
            }
        }

        // Signed streams retired since the settings were read: sweep the symlinks only.
        let streams = if strm_due && self.parts.path_source == PathSource::Decypharr {
            let streams = self
                .parts
                .dav
                .access
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .altmount_strm
                .as_ref()
                .and_then(|s| s.decypharr.clone());
            if streams.is_none() {
                warn!("signed Decypharr streams are not loaded; skipping the STRM sweep");
                strm_due = false;
                if !paths_due {
                    return;
                }
            }
            streams
        } else {
            None
        };
        let mut matcher = AltmountMatcher::new(
            known_mounts,
            strm_cfg
                .as_ref()
                .map_or_else(Vec::new, |s| s.key_hashes.clone()),
            legacy_map,
            paths_due,
            strm_due,
        )
        .with_source(self.parts.path_source, paths_cfg.as_ref());
        matcher.decypharr_streams = streams;

        let paths_resumed = !paths_state.positions.is_empty();
        let strm_resumed = !strm_state.positions.is_empty();

        let mut roots: Vec<(String, bool)> = Vec::new(); // (path, is_strm_dir)
        let mut absent = false;
        for dir in &settings.imports.library_dirs {
            let inspected = tokio::select! {
                () = cancel.cancelled() => return,
                result = dir_exists(&self.gates, &dir.path) => result,
            };
            match inspected {
                Ok(true) => roots.push((dir.path.clone(), false)),
                Ok(false) => absent = true,
                Err(error) => {
                    if let Gated::Failed(reason) = error {
                        warn!(reason, folder = %dir.path, "could not inspect library folder for pointer migration");
                    }
                    self.defer_altmount_sweeps(
                        paths_due,
                        &mut paths_state,
                        strm_due,
                        &mut strm_state,
                        now + HOUR_MS,
                        wake_gen,
                    )
                    .await;
                    return;
                }
            }
        }
        if let Some(dir) = strm_root {
            roots.push((dir, true));
        }

        let can_rewrite_links = !target.mount_dir.is_empty()
            && target.mount_dir == self.parts.mount_dir.trim_end_matches('/')
            && matches!(mount_up(&self.gates, &target.mount_dir).await, Ok(true));
        let can_rewrite_strms =
            !target.public_url.trim().is_empty() && !target.key.trim().is_empty();
        let mut warned_missing_public_url = false;
        let mut warned_mount_pending = false;

        let (mut unread, mut unread_reason) = (0usize, None::<String>);
        // Pointers found and left as they are, per sweep: they keep it from being clean.
        let (mut paths_left, mut strm_left) = (0usize, 0usize);
        let allowed_folders = folders(&settings);
        let owner = self.parts.handoff.owner();

        for (root, is_strm_dir) in &roots {
            let Ok(walked) = walk_altmount(&self.gates, root, &matcher, &skip).await else {
                self.defer_altmount_sweeps(
                    paths_due,
                    &mut paths_state,
                    strm_due,
                    &mut strm_state,
                    now + HOUR_MS,
                    wake_gen,
                )
                .await;
                return;
            };
            let checked = walked.unread == 0;
            if !checked {
                if paths_due && !is_strm_dir {
                    paths_state.positions.remove(root);
                }
                if strm_due {
                    strm_state.positions.remove(root);
                }
            }
            unread += walked.unread;
            unread_reason = unread_reason.or(walked.reason);

            let paths_after = paths_state.positions.get(root).cloned().unwrap_or_default();
            let strm_after = strm_state.positions.get(root).cloned().unwrap_or_default();

            for (path, matched) in walked.found {
                let path_str = path.to_string_lossy().into_owned();
                match matched {
                    AltmountMatch::Symlink { item, text } => {
                        if !paths_due || *is_strm_dir || path_str.as_str() <= paths_after.as_str() {
                            continue;
                        }
                        if cancel.is_cancelled() || (self.parts.busy)() {
                            paths_state.clean_ms = None;
                            self.save_altmount_sweeps(
                                paths_due,
                                &paths_state,
                                strm_due,
                                &strm_state,
                                wake_gen,
                                SweepSave::Partial,
                            )
                            .await;
                            return;
                        }
                        paths_state.found += 1;
                        if !can_rewrite_links {
                            paths_left += 1;
                            if !warned_mount_pending {
                                warn!(
                                    reason = "destination mount is not ready",
                                    "deferring imported symlink rewrites until the mount is up"
                                );
                                warned_mount_pending = true;
                            }
                            continue;
                        }
                        if paths_state.clean_ms.is_some() {
                            paths_state.clean_ms = None;
                            if !self
                                .save_altmount_paths_sweep(
                                    &paths_state,
                                    wake_gen,
                                    SweepSave::Partial,
                                )
                                .await
                            {
                                return;
                            }
                        }
                        match self.parts.db.item(item).await {
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                paths_left += 1;
                                continue;
                            }
                            Err(error) => {
                                warn!(reason = %error, "could not read item during imported symlink sweep");
                                paths_left += 1;
                                continue;
                            }
                        }
                        let want = target.link(item);
                        let from = Pointer::Link(text);
                        let (at, folders_vec) = (path.clone(), allowed_folders.clone());
                        let folder = folder_of(&folders_vec, &at);
                        let modes = pointer_modes(&settings, &at);
                        let done = self
                            .gates
                            .run(&folder, move |_| {
                                let root_fd = Root::below(&folders_vec, &at)?;
                                if holds(&root_fd, &at, &from)? != Some(true) {
                                    return Ok(false);
                                }
                                put(&root_fd, &at, &want, owner, modes, Publish::Replace)?;
                                Ok(true)
                            })
                            .await;
                        match done {
                            Ok(true) => paths_state.rewritten += 1,
                            Ok(false) => paths_left += 1,
                            Err(Gated::Stalled(_)) => {
                                self.defer_altmount_sweeps(
                                    paths_due,
                                    &mut paths_state,
                                    strm_due,
                                    &mut strm_state,
                                    now + HOUR_MS,
                                    wake_gen,
                                )
                                .await;
                                return;
                            }
                            Err(Gated::Failed(reason)) => {
                                warn!(path = %path.display(), %reason, "could not rewrite imported symlink");
                                paths_left += 1;
                            }
                        }
                        if checked {
                            paths_state.positions.insert(root.clone(), path_str);
                        }
                        tokio::time::sleep(SWEEP_PACE).await;
                    }
                    AltmountMatch::AmbiguousStrm => {
                        if !strm_due || path_str.as_str() <= strm_after.as_str() {
                            continue;
                        }
                        strm_state.found += 1;
                        strm_left += 1;
                        warn!(
                            path = %path.display(),
                            reason = "ambiguous imported STRM path matches multiple items",
                            "leaving ambiguous imported STRM file untouched"
                        );
                    }
                    AltmountMatch::Strm { item, text } => {
                        if !strm_due || path_str.as_str() <= strm_after.as_str() {
                            continue;
                        }
                        if cancel.is_cancelled() || (self.parts.busy)() {
                            strm_state.clean_ms = None;
                            self.save_altmount_sweeps(
                                paths_due,
                                &paths_state,
                                strm_due,
                                &strm_state,
                                wake_gen,
                                SweepSave::Partial,
                            )
                            .await;
                            return;
                        }
                        strm_state.found += 1;
                        if !can_rewrite_strms {
                            strm_left += 1;
                            if !warned_missing_public_url {
                                warn!(
                                    reason = "Settings -> Network -> Public URL is empty",
                                    "cannot rewrite imported STRM files until a public URL is configured"
                                );
                                warned_missing_public_url = true;
                            }
                            continue;
                        }
                        if strm_state.clean_ms.is_some() {
                            strm_state.clean_ms = None;
                            if !self
                                .save_altmount_strm_sweep(&strm_state, wake_gen, SweepSave::Partial)
                                .await
                            {
                                return;
                            }
                        }
                        let db_item = match self.parts.db.item(item).await {
                            Ok(Some(it)) => it,
                            Ok(None) => {
                                strm_left += 1;
                                continue;
                            }
                            Err(error) => {
                                warn!(reason = %error, "could not read item during imported STRM sweep");
                                strm_left += 1;
                                continue;
                            }
                        };
                        let want = target.strm(db_item.id, &db_item.name);
                        let from = Pointer::Strm(text);
                        let (at, folders_vec) = (path.clone(), allowed_folders.clone());
                        let folder = folder_of(&folders_vec, &at);
                        let modes = pointer_modes(&settings, &at);
                        let done = self
                            .gates
                            .run(&folder, move |_| {
                                let root_fd = Root::below(&folders_vec, &at)?;
                                let old_mtime = fs::symlink_metadata(&at)
                                    .ok()
                                    .and_then(|m| m.modified().ok());
                                if holds(&root_fd, &at, &from)? != Some(true) {
                                    return Ok(false);
                                }
                                root_fd.write_fresher(
                                    &at,
                                    want.text().as_bytes(),
                                    owner,
                                    modes,
                                    old_mtime,
                                )?;
                                Ok(true)
                            })
                            .await;
                        match done {
                            Ok(true) => strm_state.rewritten += 1,
                            Ok(false) => strm_left += 1,
                            Err(Gated::Stalled(_)) => {
                                self.defer_altmount_sweeps(
                                    paths_due,
                                    &mut paths_state,
                                    strm_due,
                                    &mut strm_state,
                                    now + HOUR_MS,
                                    wake_gen,
                                )
                                .await;
                                return;
                            }
                            Err(Gated::Failed(reason)) => {
                                warn!(path = %path.display(), %reason, "could not rewrite imported STRM file");
                                strm_left += 1;
                            }
                        }
                        if checked {
                            strm_state.positions.insert(root.clone(), path_str);
                        }
                        tokio::time::sleep(SWEEP_PACE).await;
                    }
                }
            }
            if checked {
                if paths_due && !is_strm_dir {
                    paths_state
                        .positions
                        .insert(root.clone(), char::MAX.to_string());
                }
                if strm_due {
                    strm_state
                        .positions
                        .insert(root.clone(), char::MAX.to_string());
                }
            }
        }

        let no_library_dirs =
            settings.imports.library_dirs.is_empty() && !matcher.legacy_paths.is_empty();
        if paths_due {
            finish_altmount_sweep(
                &mut paths_state,
                SweepOutcome {
                    label: "imported symlinks",
                    absent,
                    no_library_dirs,
                    unread,
                    unread_reason: unread_reason.as_deref(),
                    left: paths_left,
                    resumed: paths_resumed,
                    now,
                },
            );
        }
        if strm_due {
            finish_altmount_sweep(
                &mut strm_state,
                SweepOutcome {
                    label: "imported STRM links",
                    absent,
                    no_library_dirs,
                    unread,
                    unread_reason: unread_reason.as_deref(),
                    left: strm_left,
                    resumed: strm_resumed,
                    now,
                },
            );
        }
        self.save_altmount_sweeps(
            paths_due,
            &paths_state,
            strm_due,
            &strm_state,
            wake_gen,
            SweepSave::Completed,
        )
        .await;
        let expired = |s: &Sweep| s.clean_ms.is_some_and(|clean| clean + GRACE_MS <= now);
        if self.parts.path_source == PathSource::Decypharr
            && ((paths_due && expired(&paths_state)) || (strm_due && expired(&strm_state)))
        {
            // Settings before the write permit, the order a settings save takes them.
            let config = self.parts.config.read().await;
            let writing = self.parts.db.write_permit().await;
            self.tick_compatibility(
                now,
                Some(CompletedScan {
                    wake_gen,
                    dirs: &settings.imports.library_dirs,
                    config: &config,
                    paths: paths_due,
                    strm: strm_due,
                }),
            )
            .await;
            drop(writing);
            drop(config);
        }
    }

    async fn defer_altmount_sweeps(
        &self,
        paths_due: bool,
        paths_state: &mut Sweep,
        strm_due: bool,
        strm_state: &mut Sweep,
        next_ms: i64,
        wake_gen: u64,
    ) {
        if paths_due {
            paths_state.clean_ms = None;
            paths_state.next_ms = next_ms;
        }
        if strm_due {
            strm_state.clean_ms = None;
            strm_state.next_ms = next_ms;
        }
        self.save_altmount_sweeps(
            paths_due,
            paths_state,
            strm_due,
            strm_state,
            wake_gen,
            SweepSave::Partial,
        )
        .await;
    }

    async fn save_altmount_paths_sweep(
        &self,
        paths_state: &Sweep,
        wake_gen: u64,
        kind: SweepSave,
    ) -> bool {
        let _writing = self.parts.db.write_permit().await;
        let _guard = self.altmount.lock().await;
        let woken = self.altmount_wake_gen.load(Ordering::Acquire) != wake_gen;
        if !self.altmount_paths_accepted() {
            return false;
        }
        self.persist_altmount_sweep(
            self.parts.path_source.sweep_key(),
            paths_state,
            &self.altmount_paths_sweep,
            woken,
            kind,
        )
        .await
    }

    async fn save_altmount_strm_sweep(
        &self,
        strm_state: &Sweep,
        wake_gen: u64,
        kind: SweepSave,
    ) -> bool {
        let _writing = self.parts.db.write_permit().await;
        let _guard = self.altmount.lock().await;
        let woken = self.altmount_wake_gen.load(Ordering::Acquire) != wake_gen;
        if !self.altmount_strm_accepted() {
            return false;
        }
        self.persist_altmount_sweep(
            self.parts.path_source.strm_sweep_key(),
            strm_state,
            &self.altmount_strm_sweep,
            woken,
            kind,
        )
        .await
    }

    async fn save_altmount_sweeps(
        &self,
        paths_due: bool,
        paths_state: &Sweep,
        strm_due: bool,
        strm_state: &Sweep,
        wake_gen: u64,
        kind: SweepSave,
    ) {
        let _writing = self.parts.db.write_permit().await;
        let _guard = self.altmount.lock().await;
        let woken = self.altmount_wake_gen.load(Ordering::Acquire) != wake_gen;
        if paths_due && self.altmount_paths_accepted() {
            self.persist_altmount_sweep(
                self.parts.path_source.sweep_key(),
                paths_state,
                &self.altmount_paths_sweep,
                woken,
                kind,
            )
            .await;
        }
        if strm_due && self.altmount_strm_accepted() {
            self.persist_altmount_sweep(
                self.parts.path_source.strm_sweep_key(),
                strm_state,
                &self.altmount_strm_sweep,
                woken,
                kind,
            )
            .await;
        }
    }

    async fn persist_altmount_sweep(
        &self,
        key: &str,
        sweep: &Sweep,
        guard: &std::sync::atomic::AtomicU8,
        woken: bool,
        kind: SweepSave,
    ) -> bool {
        let mut state = sweep.clone();
        if woken {
            state.next_ms = 0;
        }
        if self.try_store(key, &state).await {
            let next = if kind == SweepSave::Completed && state.clean_ms.is_some() {
                SWEEP_VERIFIED
            } else {
                SWEEP_UNVERIFIED
            };
            guard.store(next, Ordering::Release);
            true
        } else {
            if state.clean_ms.is_none() {
                guard.store(SWEEP_UNCLEAN, Ordering::Release);
            }
            false
        }
    }
}

/// What the library page shows for one altmount switch: its stored uses `(count, last)`, the
/// uses still pending in the live counter, its sweep and this process's sweep guard.
fn legacy_view(
    (stored_uses, stored_last_ms): (u64, Option<i64>),
    pending: u64,
    sweep: &Sweep,
    guard_state: u8,
) -> LegacyView {
    let clean_ms = (guard_state != SWEEP_UNCLEAN)
        .then_some(sweep.clean_ms)
        .flatten();
    let last_used_ms = if pending > 0 {
        Some(now_ms())
    } else {
        stored_last_ms
    };
    LegacyView {
        uses: stored_uses.saturating_add(pending),
        last_used_ms,
        rewritten: sweep.rewritten,
        clean_ms,
        // Like `tick_altmount`, no date before this process has verified a clean sweep.
        retires_ms: retirement_ms(clean_ms, last_used_ms, guard_state),
    }
}

/// When a switch retires: [`GRACE_MS`] after the later of its clean sweep and its last use,
/// and only once this process has verified a clean sweep.
fn retirement_ms(clean_ms: Option<i64>, last_used_ms: Option<i64>, guard_state: u8) -> Option<i64> {
    clean_ms
        .filter(|_| guard_state == SWEEP_VERIFIED)
        .map(|clean| clean.max(last_used_ms.unwrap_or(0)) + GRACE_MS)
}

#[derive(Clone, Copy)]
struct SweepOutcome<'a> {
    label: &'a str,
    absent: bool,
    no_library_dirs: bool,
    unread: usize,
    unread_reason: Option<&'a str>,
    /// Pointers found and left as they are: ambiguous, item gone, destination not ready,
    /// changed since the scan or not rewritable.
    left: usize,
    resumed: bool,
    now: i64,
}

fn finish_altmount_sweep(state: &mut Sweep, outcome: SweepOutcome<'_>) {
    if state.found > 0 {
        info!(
            files = state.found,
            what = outcome.label,
            "swept altmount library pointers"
        );
    }
    if outcome.left > 0 {
        warn!(
            files = outcome.left,
            what = outcome.label,
            reason = "ambiguous, item gone, destination not ready or changed since the scan",
            "left some altmount library pointers as they are, so altmount compatibility stays active; stop it on the library page once nothing needs it"
        );
    }
    if outcome.absent {
        state.clean_ms = None;
        warn!(
            what = outcome.label,
            reason = "a library folder is missing",
            "could not look at every library folder, so imported compatibility stays active"
        );
    } else if outcome.no_library_dirs {
        state.clean_ms = None;
    } else if let Some(reason) = outcome.unread_reason {
        state.clean_ms = None;
        warn!(
            what = outcome.label,
            files = outcome.unread,
            %reason,
            "could not read some library files, so imported compatibility stays active"
        );
    } else if state.found > 0 || outcome.resumed {
        state.clean_ms = None;
    } else {
        state.clean_ms.get_or_insert(outcome.now);
    }
    state.found = 0;
    state.positions.clear();
    state.next_ms = outcome.now + 24 * HOUR_MS;
}

/// The text of the `.strm` file at `path`, read with the [`MAX_STRM_BYTES`] limit applied
/// before the bytes are buffered. Longer or non-UTF-8 files fail as `InvalidData`, and so
/// does anything that is no longer a regular file when it is opened: the open neither
/// follows a symlink nor waits for a FIFO writer.
fn read_strm(path: &Path) -> io::Result<String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NONBLOCK | nix::fcntl::OFlag::O_NOFOLLOW).bits())
        .open(path)
        .map_err(|e| {
            // A symlink that replaced the file since its metadata was read.
            if e.raw_os_error() == Some(nix::libc::ELOOP) {
                io::Error::new(io::ErrorKind::InvalidData, e)
            } else {
                e
            }
        })?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let mut text = String::new();
    file.take(MAX_STRM_BYTES + 1).read_to_string(&mut text)?;
    if u64::try_from(text.len()).map_or(true, |len| len > MAX_STRM_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is longer than {MAX_STRM_BYTES} bytes", path.display()),
        ));
    }
    Ok(text)
}

/// Options for reversing swept pointers back to altmount's format (`import-rollback`).
#[derive(Clone, Debug, Default)]
pub struct RollbackOptions {
    pub(crate) source: PathSource,
    pub dry_run: bool,
    /// Optional raw altmount API key or pre-hashed `download_key` (`sha256(api_key)`).
    pub altmount_key: Option<String>,
    /// Optional path to the untouched altmount config folder (used to read `download_key`).
    pub altmount_dir: Option<PathBuf>,
    pub decypharr_dir: Option<PathBuf>,
    pub decypharr_url: Option<String>,
    /// What altmount called its config folder (default `/config`).
    pub seen_as: Option<PathBuf>,
    /// Explicit library directories to scan instead of the saved `imports.library_dirs`.
    pub library_dirs: Vec<PathBuf>,
    /// File owner `(uid, gid)` applied to rewritten files/symlinks.
    pub owner: (u32, u32),
}

/// Summary of a reverse-rewrite rollback run (contains no secrets or media titles).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RollbackReport {
    source: PathSource,
    pub dry_run: bool,
    pub symlinks_restored: u64,
    pub strms_restored: u64,
    pub skipped_ambiguous: u64,
    pub skipped_unmapped: u64,
    /// Planned pointers that changed or went away after the scan; left untouched.
    pub skipped_changed: u64,
    pub errors: u64,
    /// `<path>: <reason>` for each pointer that could not be restored, so the CLI can name
    /// them even when `RUST_LOG` hides the warnings. Not part of [`Display`](std::fmt::Display).
    pub failures: Vec<String>,
}

impl std::fmt::Display for RollbackReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let verb = if self.dry_run {
            "would restore"
        } else {
            "restored"
        };
        writeln!(
            f,
            "{} rollback ({}):",
            self.source.name(),
            if self.dry_run { "dry run" } else { "applied" }
        )?;
        writeln!(f, "  symlinks {verb}: {}", self.symlinks_restored)?;
        writeln!(f, "  STRM files {verb}: {}", self.strms_restored)?;
        if self.skipped_ambiguous > 0 {
            writeln!(
                f,
                "  skipped (ambiguous legacy path): {}",
                self.skipped_ambiguous
            )?;
        }
        if self.skipped_unmapped > 0 {
            writeln!(
                f,
                "  skipped (not imported from {}): {}",
                self.source.name(),
                self.skipped_unmapped
            )?;
        }
        if self.skipped_changed > 0 {
            writeln!(
                f,
                "  skipped (changed or removed since the scan): {}",
                self.skipped_changed
            )?;
        }
        if self.errors > 0 {
            writeln!(f, "  errors: {}", self.errors)?;
        }
        if !self.dry_run && self.strms_restored > 0 {
            writeln!(
                f,
                "Note: restored .strm files overwrite any manual edits made after the sweep."
            )?;
        }
        Ok(())
    }
}

/// Rebuilds `<old mount dir>/<virtual_path>` symlinks and old altmount `/api/files/stream`
/// `.strm` files from `legacy_paths` and the saved altmount compatibility flags.
pub async fn rollback_imported(
    db: &Db,
    settings: &Settings,
    opts: &RollbackOptions,
) -> anyhow::Result<RollbackReport> {
    let decypharr = opts.source == PathSource::Decypharr;
    let config = db.config().await?;
    anyhow::ensure!(
        opts.source == PathSource::from_config(&config),
        "no active symlink mappings for this rollback target"
    );
    let entries = db.legacy_path_entries().await?;
    anyhow::ensure!(
        !entries.is_empty(),
        "no {} legacy_paths remain in the database. Rollback requires active compatibility mappings",
        opts.source.name()
    );
    let mut by_item: HashMap<ItemId, Vec<String>> = HashMap::new();
    for (vpath, item) in entries {
        by_item.entry(item).or_default().push(vpath);
    }
    for paths in by_item.values_mut() {
        paths.sort();
        paths.dedup();
    }

    let paths_cfg: Option<AltmountPaths> = try_stored(db, opts.source.key())
        .await
        .map_err(anyhow::Error::msg)?;
    let strm_cfg: Option<AltmountStrm> = try_stored(db, opts.source.strm_key())
        .await
        .map_err(anyhow::Error::msg)?;

    let old_mount_dir: Option<String> = paths_cfg
        .as_ref()
        .map(|p| p.mount_dir.trim_end_matches('/').to_owned())
        .filter(|m| !m.is_empty());

    let streams = if decypharr && strm_cfg.is_some() {
        db.decypharr_streams()
            .await?
            .into_iter()
            .map(|(id, hash, item)| (item, (id, hash)))
            .collect()
    } else {
        HashMap::new()
    };
    let signing = if let (Some(dir), Some(origin)) = (&opts.decypharr_dir, &opts.decypharr_url) {
        let url =
            reqwest::Url::parse(origin).map_err(|_| anyhow::anyhow!("invalid Decypharr origin"))?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "pass only the Decypharr HTTP or HTTPS origin without a path or credentials"
        );
        let config = infinidysk_import::decypharr::rollback_config(dir)?;
        let prefix = config
            .stream_prefix()
            .ok_or_else(|| anyhow::anyhow!("invalid Decypharr URL base"))?;
        anyhow::ensure!(
            strm_cfg
                .as_ref()
                .is_some_and(|state| state.origin == prefix),
            "Decypharr STRM support has retired or the URL base changed"
        );
        Some((
            config,
            format!("{}{prefix}", url.origin().ascii_serialization()),
        ))
    } else {
        None
    };
    let mut known_mounts = mount_dirs(db, settings).await;
    if let Some(m) = &old_mount_dir {
        known_mounts.push(m.clone());
    }
    known_mounts.retain(|d| !d.is_empty());
    known_mounts.sort();
    known_mounts.dedup();

    let mut roots: Vec<PathBuf> = if opts.library_dirs.is_empty() {
        settings
            .imports
            .library_dirs
            .iter()
            .map(|d| PathBuf::from(&d.path))
            .collect()
    } else {
        opts.library_dirs.clone()
    };

    // Resolve and validate the altmount STRM download_key if provided up front.
    let download_key = resolve_rollback_download_key(strm_cfg.as_ref(), opts).await?;

    let mut skip: HashSet<PathBuf> = known_mounts
        .iter()
        .chain(std::iter::once(&settings.imports.strm_dir))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    for raw in skip.clone() {
        if let Ok(resolved) = fs::canonicalize(&raw) {
            skip.insert(resolved);
        }
    }

    let mut keys = Vec::new();
    if decypharr && strm_cfg.is_some() {
        let previous: Vec<super::PreviousKey> = try_stored(db, super::KEYS_KEY)
            .await
            .map_err(anyhow::Error::msg)?
            .unwrap_or_default();
        keys = std::iter::once(settings.imports.strm_key.0.clone())
            .chain(previous.into_iter().map(|key| key.key))
            .filter(|key| !key.is_empty())
            .collect();
    }
    let known = super::Known {
        mount_dirs: known_mounts,
        keys,
        skip: skip.into_iter().collect(),
        ..super::Known::default()
    };

    // Pass 1: discover every native pointer under the library roots (confined, no dir symlinks).
    let mut plan: Vec<RollbackOp> = Vec::new();
    let mut report = RollbackReport {
        source: opts.source,
        dry_run: opts.dry_run,
        ..RollbackReport::default()
    };
    let mut needs_old_mount = false;
    let mut needs_strm_key = false;

    let gates = Gates::new(super::gate::STALL);
    for root in &roots {
        if let Some(original) = strm_cfg
            .as_ref()
            .and_then(|cfg| cfg.decypharr_export.as_ref().map(|e| e.path.as_str()))
        {
            anyhow::ensure!(
                separate_export(&gates, Path::new(original), root)
                    .await
                    .map_err(|e| anyhow::anyhow!(
                        "could not verify the Decypharr export and library paths: {e}"
                    ))?,
                "rollback requires a separate copy of the Decypharr export"
            );
        }
        match fs::metadata(root) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => anyhow::bail!("library folder {} is not a directory", root.display()),
            Err(e) => anyhow::bail!("library folder {}: {e}", root.display()),
        }
    }
    // The forward sweep rewrote STRM files in the completed STRM directory too. It is a
    // walk root of its own; a nested one is skipped by the library walk, so it is read once.
    let mut walks: Vec<(PathBuf, bool)> = roots.iter().map(|r| (r.clone(), false)).collect();
    if !decypharr && opts.library_dirs.is_empty() && !settings.imports.strm_dir.is_empty() {
        let strm_dir = PathBuf::from(&settings.imports.strm_dir);
        match fs::metadata(&strm_dir) {
            Ok(meta) if meta.is_dir() => {
                roots.push(strm_dir.clone());
                walks.push((strm_dir, true));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                anyhow::bail!("completed STRM directory {}: {e}", strm_dir.display());
            }
        }
    }
    anyhow::ensure!(
        !walks.is_empty(),
        "no library folders or completed STRM directory are configured; pass --library-dir <folder>"
    );

    for (root, strm_only) in &walks {
        let mut files = Vec::new();
        collect_native_pointers(
            root,
            &known,
            *strm_only || (decypharr && paths_cfg.is_none()),
            !decypharr || strm_cfg.is_some(),
            &mut files,
        )?;
        for (path, pointer, item) in files {
            let Some(vpaths) = by_item.get(&item) else {
                report.skipped_unmapped += 1;
                continue;
            };
            let Some(vpath) = pick_virtual_path(vpaths, &path) else {
                report.skipped_ambiguous += 1;
                warn!(
                    path = %path.display(),
                    reason = "multiple legacy_paths entries map to the same item",
                    "skipping ambiguous pointer during altmount rollback"
                );
                continue;
            };
            match pointer {
                Pointer::Link(old_text) => {
                    needs_old_mount = true;
                    let Some(old_mount) = &old_mount_dir else {
                        continue;
                    };
                    let target = format!("{old_mount}/{vpath}");
                    if old_text == target {
                        continue;
                    }
                    plan.push(RollbackOp {
                        path,
                        from: Pointer::Link(old_text),
                        to: Pointer::Link(target),
                    });
                }
                Pointer::Strm(old_text) if decypharr => {
                    if known.keys.is_empty() || super::strm_item(&old_text, &known).is_none() {
                        report.skipped_unmapped += 1;
                        continue;
                    }
                    let Some((identity, verifier)) = streams.get(&item) else {
                        report.skipped_unmapped += 1;
                        continue;
                    };
                    let Some((config, base)) = &signing else {
                        anyhow::bail!(
                            "restoring signed STRM files requires --decypharr-dir and --decypharr-url"
                        );
                    };
                    let signature = config
                        .stream_signature(identity)
                        .filter(|sig| sha256_hex(sig) == *verifier)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "the Decypharr signing secret does not match the imported library"
                            )
                        })?;
                    let name = vpath.rsplit('/').next().unwrap_or_default();
                    let encoded = utf8_percent_encode(name, NON_ALPHANUMERIC);
                    let url = format!("{base}/stream/{identity}/{encoded}?s={signature}");
                    anyhow::ensure!(
                        url.len() as u64 <= MAX_STRM_BYTES,
                        "restored Decypharr STRM URL is too long"
                    );
                    plan.push(RollbackOp {
                        path,
                        from: Pointer::Strm(old_text),
                        to: Pointer::Strm(url),
                    });
                }
                Pointer::Strm(old_text) => {
                    needs_strm_key = true;
                    let Some(strm) = &strm_cfg else {
                        continue;
                    };
                    let origin = strm.origin.trim_end_matches('/');
                    if origin.is_empty() {
                        continue;
                    }
                    if let Some(dk) = &download_key {
                        let url = format_altmount_strm_url(origin, vpath, dk);
                        if old_text.trim() == url {
                            continue;
                        }
                        plan.push(RollbackOp {
                            path,
                            from: Pointer::Strm(old_text),
                            to: Pointer::Strm(url),
                        });
                    }
                }
            }
        }
    }

    if needs_old_mount {
        anyhow::ensure!(
            old_mount_dir.is_some(),
            "library contains symlinks to restore, but {} is already retired or the original mount directory is unknown",
            opts.source.key()
        );
    }
    if needs_strm_key {
        let Some(strm) = &strm_cfg else {
            anyhow::bail!(
                "library contains STRM files to restore, but upgrade.altmount_strm is already retired"
            );
        };
        anyhow::ensure!(
            !strm.origin.trim_end_matches('/').is_empty(),
            "cannot restore STRM files: altmount STRM origin is empty"
        );
        anyhow::ensure!(
            download_key.is_some(),
            "library contains STRM files to restore; pass --altmount-key <api-key-or-download-key> or --altmount-dir <folder>"
        );
    }

    for op in plan {
        let is_link = op.to.is_link();
        if opts.dry_run {
            if is_link {
                report.symlinks_restored += 1;
            } else {
                report.strms_restored += 1;
            }
            continue;
        }
        let applied = (|| -> io::Result<bool> {
            let root = Root::below(&roots, &op.path)?;
            let old_mtime = if is_link {
                None
            } else {
                fs::symlink_metadata(&op.path)
                    .ok()
                    .and_then(|m| m.modified().ok())
            };
            if holds(&root, &op.path, &op.from)? != Some(true) {
                return Ok(false);
            }
            match &op.to {
                Pointer::Link(target) => {
                    root.link(&op.path, target, opts.owner, Publish::Replace)?;
                }
                Pointer::Strm(url) => {
                    let modes = pointer_modes(settings, &op.path);
                    root.write_fresher(&op.path, url.as_bytes(), opts.owner, modes, old_mtime)?;
                }
            }
            Ok(true)
        })();
        match applied {
            Ok(true) => {
                if is_link {
                    report.symlinks_restored += 1;
                } else {
                    report.strms_restored += 1;
                }
            }
            Ok(false) => {
                report.skipped_changed += 1;
                warn!(
                    path = %op.path.display(),
                    reason = "the pointer changed or was removed after the scan",
                    "leaving pointer untouched during altmount rollback"
                );
            }
            Err(error) => {
                report.errors += 1;
                warn!(path = %op.path.display(), reason = %error, "could not restore pointer during altmount rollback");
                report
                    .failures
                    .push(format!("{}: {error}", op.path.display()));
            }
        }
    }
    Ok(report)
}

struct RollbackOp {
    path: PathBuf,
    from: Pointer,
    to: Pointer,
}

/// Validates `--altmount-key` or reads a matching `download_key` from `--altmount-dir`.
async fn resolve_rollback_download_key(
    strm_cfg: Option<&AltmountStrm>,
    opts: &RollbackOptions,
) -> anyhow::Result<Option<String>> {
    let hashes = rollback_key_verifiers(strm_cfg);
    let hashes = hashes.as_slice();
    if let Some(raw) = opts
        .altmount_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        anyhow::ensure!(
            !hashes.is_empty(),
            "no altmount STRM key hashes are stored in the database"
        );
        if infinidysk_webdav::verify_altmount_download_key(hashes, raw) {
            return Ok(Some(raw.to_owned()));
        }
        let hashed_api = sha256_hex(raw);
        if infinidysk_webdav::verify_altmount_download_key(hashes, &hashed_api) {
            return Ok(Some(hashed_api));
        }
        anyhow::bail!("the supplied --altmount-key does not match any stored altmount STRM key");
    }
    if let Some(dir) = &opts.altmount_dir {
        let seen_as = opts
            .seen_as
            .as_deref()
            .unwrap_or_else(|| Path::new(infinidysk_import::altmount::DEFAULT_SEEN_AS));
        let found =
            infinidysk_import::altmount::read_matching_strm_download_key(dir, seen_as, |dk| {
                hashes.is_empty() || infinidysk_webdav::verify_altmount_download_key(hashes, dk)
            })
            .await?;
        if let Some(found) = found {
            return Ok(Some(found));
        }
        anyhow::bail!(
            "no admin API key in {} matches the stored altmount STRM key hashes",
            dir.display()
        );
    }
    Ok(None)
}

/// The saved STRM key verifiers in the current form. Startup upgrades a versionless record,
/// which holds `sha256(api_key)` instead of its verifier, but the offline rollback reads it
/// directly, so it converts it in memory the same way.
fn rollback_key_verifiers(strm_cfg: Option<&AltmountStrm>) -> Vec<String> {
    let Some(cfg) = strm_cfg else {
        return Vec::new();
    };
    if cfg.version >= crate::upgrade::ALTMOUNT_STRM_VERSION {
        return cfg.key_hashes.clone();
    }
    let mut verifiers = Vec::with_capacity(cfg.key_hashes.len());
    for verifier in cfg
        .key_hashes
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .map(infinidysk_webdav::altmount_download_key_verifier)
    {
        if !verifiers.contains(&verifier) {
            verifiers.push(verifier);
        }
    }
    verifiers
}

/// Formats an altmount `/api/files/stream` URL for `virtual_path` (no leading slash).
pub(crate) fn format_altmount_strm_url(
    origin: &str,
    virtual_path: &str,
    download_key: &str,
) -> String {
    let origin = origin.trim_end_matches('/');
    let prefixed = format!("/{}", virtual_path.trim_start_matches('/'));
    let encoded = utf8_percent_encode(&prefixed, ALTMOUNT_QUERY_PATH);
    format!("{origin}/api/files/stream?path={encoded}&download_key={download_key}")
}

fn pick_virtual_path<'a>(vpaths: &'a [String], pointer_path: &Path) -> Option<&'a str> {
    if let [single] = vpaths {
        return Some(single.as_str());
    }
    let name = pointer_path.file_name()?.to_str()?;
    let stem = name
        .rsplit_once('.')
        .filter(|(_, e)| e.eq_ignore_ascii_case("strm"))
        .map_or(name, |(b, _)| b);
    let mut matching = vpaths.iter().filter(|v| {
        let base = v.rsplit('/').next().unwrap_or(v);
        base == name || base == stem || base.rsplit_once('.').is_some_and(|(s, _)| s == stem)
    });
    let first = matching.next()?;
    matching.next().is_none().then_some(first.as_str())
}

/// Collects native pointers below `dir`; STRM files only when `strm_only` (the completed
/// STRM directory, whose symlinks the forward sweep never rewrote). A STRM that cannot be
/// read fails the walk, so a plan never silently leaves it out.
fn collect_native_pointers(
    dir: &Path,
    known: &super::Known,
    strm_only: bool,
    include_strm: bool,
    out: &mut Vec<(PathBuf, Pointer, ItemId)>,
) -> io::Result<()> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        paths.push(entry?.path());
    }
    paths.sort();
    for path in paths {
        if known.skip.contains(&path) {
            continue;
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if meta.is_dir() {
            collect_native_pointers(&path, known, strm_only, include_strm, out)?;
        } else if meta.file_type().is_symlink() {
            if strm_only {
                continue;
            }
            let text = fs::read_link(&path)?.to_string_lossy().into_owned();
            if let Some(item) = link_item(&resolve_link(&path, &text, &known.mount_dirs)?, known) {
                out.push((path, Pointer::Link(text), item));
            }
        } else if include_strm
            && meta.is_file()
            && meta.len() <= MAX_STRM_BYTES
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("strm"))
        {
            let text = match read_strm(&path) {
                Ok(text) => text,
                // Too long or not UTF-8: not one of our pointers.
                Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("could not read {}: {e}", path.display()),
                    ));
                }
            };
            if let Some(super::StrmUrl { item, .. }) = parse_strm(&text) {
                out.push((path, Pointer::Strm(text), item));
            }
        }
    }
    Ok(())
}

fn sha256_hex(s: &str) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(s.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;

    use infinidysk_core::ItemKind;
    use infinidysk_db::{HealthStatus, Item};
    use infinidysk_nntp::Client;
    use infinidysk_queue::Queue;
    use infinidysk_stream::Budget;
    use infinidysk_vfs::Vfs;
    use infinidysk_webdav::WebDav;
    use tokio::sync::RwLock;

    use super::*;

    #[test]
    fn retirement_waits_for_a_verified_clean_sweep_and_a_quiet_week() {
        assert_eq!(
            retirement_ms(Some(10), Some(5), SWEEP_VERIFIED),
            Some(10 + GRACE_MS)
        );
        // A later use pushes the date out.
        assert_eq!(
            retirement_ms(Some(10), Some(50), SWEEP_VERIFIED),
            Some(50 + GRACE_MS)
        );
        // Not verified in this process, unclean, or never clean: no date.
        assert_eq!(retirement_ms(Some(10), None, SWEEP_UNVERIFIED), None);
        assert_eq!(retirement_ms(Some(10), None, SWEEP_UNCLEAN), None);
        assert_eq!(retirement_ms(None, None, SWEEP_VERIFIED), None);
    }

    #[test]
    fn the_view_adds_pending_uses_and_hides_a_clean_date_that_failed_to_save() {
        let sweep = Sweep {
            clean_ms: Some(1_000),
            rewritten: 7,
            ..Sweep::default()
        };
        let quiet = legacy_view((3, Some(500)), 0, &sweep, SWEEP_VERIFIED);
        assert_eq!(
            (quiet.uses, quiet.last_used_ms, quiet.rewritten),
            (3, Some(500), 7)
        );
        assert_eq!(quiet.clean_ms, Some(1_000));
        assert_eq!(quiet.retires_ms, Some(1_000 + GRACE_MS));
        let busy = legacy_view((3, Some(500)), 2, &sweep, SWEEP_VERIFIED);
        assert_eq!(busy.uses, 5);
        assert!(busy.last_used_ms.is_some_and(|last| last > 500));
        let unclean = legacy_view((3, None), 0, &sweep, SWEEP_UNCLEAN);
        assert_eq!((unclean.clean_ms, unclean.retires_ms), (None, None));
    }
    use crate::arr::{Discovery, Probes};
    use crate::config::{ConfigStore, LibraryDir, Secret};
    use crate::library::Parts;
    use crate::upgrade::{ALTMOUNT_STRM_KEY, ALTMOUNT_STRM_VERSION};

    /// What altmount puts in a STRM URL for an API key.
    fn download_key(api_key: &str) -> String {
        sha256_hex(api_key)
    }

    /// What this install stores for a `download_key`.
    fn verifier(download_key: &str) -> String {
        infinidysk_webdav::altmount_download_key_verifier(download_key)
    }

    fn strm_url(origin: &str, virtual_path: &str, download_key: &str) -> String {
        format!("{origin}/api/files/stream?path=/{virtual_path}&download_key={download_key}")
    }

    #[test]
    fn a_non_ascii_strm_body_is_not_an_altmount_url() {
        assert_eq!(altmount_stream_query("123456\u{e9}x"), None);
        assert_eq!(
            altmount_stream_query("https\u{e9}//h/api/files/stream?a"),
            None
        );
        assert_eq!(
            altmount_stream_query("HTTP://h/api/files/stream?path=a"),
            Some("path=a")
        );
    }

    #[test]
    fn a_fifo_named_strm_is_not_read() {
        let dir = std::env::temp_dir().join(format!("infinidysk-fifo-{}", ItemId::new()));
        fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("a.strm");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert_eq!(
            read_strm(&fifo).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_strm_url_fragment_is_not_part_of_the_query() {
        assert_eq!(
            altmount_stream_query("http://h/api/files/stream?path=a&download_key=k#t=10"),
            Some("path=a&download_key=k")
        );
        assert_eq!(
            altmount_stream_query("http://h/api/files/stream?path=a%23b&download_key=k"),
            Some("path=a%23b&download_key=k")
        );
        assert_eq!(
            altmount_stream_query("http://h/api/files/stream#?path=a"),
            None
        );
    }

    #[test]
    fn an_ambiguous_strm_names_every_item_it_may_play() {
        let (plus, space) = (ItemId::new(), ItemId::new());
        let matcher = AltmountMatcher::new(
            Vec::new(),
            vec![verifier("dk")],
            HashMap::from([("a+b.mkv".to_owned(), plus), ("a b.mkv".to_owned(), space)]),
            false,
            true,
        );
        let url = "http://h/api/files/stream?path=a+b.mkv&download_key=dk";
        assert_eq!(matcher.match_strm(url), Some(Err(())));
        let mut items = matcher.match_strm_items(url);
        items.sort();
        let mut want = vec![plus, space];
        want.sort();
        assert_eq!(items, want);
    }

    #[test]
    fn a_symlink_matches_through_every_known_mount_and_never_through_ids() {
        let item = ItemId::new();
        let matcher = AltmountMatcher::new(
            vec!["/mnt/old/".to_owned(), "/mnt/new".to_owned()],
            Vec::new(),
            HashMap::from([("complete/a.mkv".to_owned(), item)]),
            true,
            false,
        );
        assert_eq!(
            matcher.match_symlink(Path::new("/mnt/old/complete/a.mkv")),
            Some(item)
        );
        assert_eq!(
            matcher.match_symlink(Path::new("/mnt/new/complete/a.mkv")),
            Some(item)
        );
        assert_eq!(
            matcher.match_symlink(Path::new("/mnt/old/.ids/a/b.mkv")),
            None
        );
        assert_eq!(
            matcher.match_symlink(Path::new("/mnt/old/complete/b.mkv")),
            None
        );
        // Nothing matches while the mode is off.
        let off = AltmountMatcher::new(
            vec!["/mnt/old".to_owned()],
            Vec::new(),
            HashMap::from([("complete/a.mkv".to_owned(), item)]),
            false,
            false,
        );
        assert_eq!(
            off.match_symlink(Path::new("/mnt/old/complete/a.mkv")),
            None
        );
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("infinidysk-{prefix}-{}", ItemId::new()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Harness {
        tmp: TempDir,
        db: Db,
        config: Arc<RwLock<ConfigStore>>,
        vfs: Arc<Vfs>,
        library: Library,
        lib_dir: PathBuf,
        mount_dir: PathBuf,
        old_mount_dir: PathBuf,
    }

    impl Harness {
        async fn new(
            public_url: &str,
            paths_uses: Option<Arc<AtomicU64>>,
            strm_access: Option<infinidysk_webdav::AltmountStrm>,
        ) -> Self {
            let tmp = TempDir::new("altmount-sweep");
            let lib_dir = tmp.path().join("library");
            let mount_dir = tmp.path().join("mnt");
            let old_mount_dir = tmp.path().join("altmount-mnt");
            let strm_dir = tmp.path().join("strm");
            for dir in [
                lib_dir.clone(),
                mount_dir.join(".ids"),
                old_mount_dir.clone(),
                strm_dir.clone(),
            ] {
                fs::create_dir_all(dir).unwrap();
            }

            let db = Db::connect("sqlite::memory:").await.unwrap();
            let mount_text = mount_dir.display().to_string();
            let env = [
                ("INFINIDYSK__SAB__API_KEY".to_owned(), "key".to_owned()),
                ("INFINIDYSK__MOUNT__DIR".to_owned(), mount_text.clone()),
            ];
            let mut store = ConfigStore::load(db.clone(), env).await.unwrap();
            let mut settings = store.settings().clone();
            settings.network.public_url = public_url.to_owned();
            settings.imports.strm_key = Secret("native-strm-secret".to_owned());
            settings.imports.strm_dir = strm_dir.display().to_string();
            settings.imports.library_dirs = vec![LibraryDir {
                path: lib_dir.display().to_string(),
                arr_path: String::new(),
            }];
            store.save(settings.clone()).await.unwrap();
            let config = Arc::new(RwLock::new(store));

            let client = Arc::new(Client::new([]));
            let vfs = Arc::new(Vfs::new(
                db.clone(),
                Arc::clone(&client),
                Budget::new(1 << 20),
                1 << 20,
                &mount_text,
            ));
            if let Some(uses) = paths_uses {
                vfs.set_legacy_paths(Some(uses));
            }
            let queue = Arc::new(Queue::new(db.clone(), Arc::clone(&client)));
            let handoff = Arc::new(crate::handoff::Writer::new(
                Arc::clone(&vfs),
                (0, 0),
                &settings,
            ));
            let mut access = crate::app::access(&settings);
            access.altmount_strm = strm_access;
            let dav = Arc::new(WebDav {
                vfs: Arc::clone(&vfs),
                queue: Arc::clone(&queue),
                access: std::sync::RwLock::new(access),
                events: std::sync::RwLock::new(None),
                idle_timeout_secs: Arc::new(AtomicU64::new(0)),
                subtitle_grace_secs: AtomicU64::new(0),
                login_throttle: infinidysk_core::throttle::SharedThrottle::default(),
                ip_blocker: Arc::new(infinidysk_db::IpBlocker::new(db.clone())),
            });
            let discovery = Arc::new(
                Discovery::new(
                    Arc::clone(&config),
                    Arc::new(Probes::default()),
                    queue,
                    crate::arr::Timing::default(),
                )
                .unwrap(),
            );
            let library = Library::load(Parts {
                path_source: PathSource::Altmount,
                db: db.clone(),
                vfs: Arc::clone(&vfs),
                handoff,
                dav,
                config: Arc::clone(&config),
                discovery,
                mount_dir: mount_text,
                busy: Box::new(|| false),
            })
            .await;
            Self {
                tmp,
                db,
                config,
                vfs,
                library,
                lib_dir,
                mount_dir,
                old_mount_dir,
            }
        }

        /// An item that altmount knew under `legacy_vpath`.
        async fn add_item(&self, name: &str, legacy_vpath: &str) -> Item {
            let content = self.db.item(ItemId::CONTENT).await.unwrap().unwrap();
            let item = Item::child(&content, name, ItemKind::NzbFile).unwrap();
            self.db
                .import_items_with_legacy_paths(
                    &[(item.clone(), HealthStatus::default())],
                    &[],
                    &[(legacy_vpath.to_owned(), item.id)],
                )
                .await
                .unwrap();
            item
        }

        /// Saves the compatibility rows an altmount import writes.
        async fn flag(
            &self,
            paths_used_ms: Option<i64>,
            verifier: &str,
            strm_used_ms: Option<i64>,
        ) {
            let paths = serde_json::to_string(&AltmountPaths {
                mount_dir: self.old_mount_dir.display().to_string(),
                uses: u64::from(paths_used_ms.is_some()),
                last_used_ms: paths_used_ms,
            })
            .unwrap();
            let strm = serde_json::to_string(&AltmountStrm {
                version: ALTMOUNT_STRM_VERSION,
                origin: "http://altmount.local:8080".to_owned(),
                decypharr_export: None,
                key_hashes: vec![verifier.to_owned()],
                uses: u64::from(strm_used_ms.is_some()),
                last_used_ms: strm_used_ms,
            })
            .unwrap();
            self.db
                .write_config(
                    &[(ALTMOUNT_PATHS_KEY, &paths), (ALTMOUNT_STRM_KEY, &strm)],
                    &[],
                )
                .await
                .unwrap();
        }
    }

    async fn export_fixture(tmp: &Path) -> PathBuf {
        // In Docker use an existing read-only mount. The guard only reads its metadata.
        #[cfg(target_os = "linux")]
        if infinidysk_mount::in_container().await {
            return PathBuf::from("/sys");
        }
        let export = tmp.join("export");
        tokio::fs::create_dir(&export).await.unwrap();
        export
    }

    #[tokio::test]
    async fn decypharr_overlap_stalls_are_isolated_to_each_folder() {
        use std::time::Duration;

        let tmp = TempDir::new("decypharr-overlap");
        let original = export_fixture(tmp.path()).await;
        let root = tmp.path().join("library");
        fs::create_dir(&root).unwrap();
        let gates = Gates::new(Duration::from_millis(200));
        for folder in [&original, &root] {
            let hung = crate::library::stall::Hung::new(folder);
            let inspected = tokio::time::timeout(
                Duration::from_secs(3),
                separate_export(&gates, &original, &root),
            )
            .await
            .unwrap();
            assert!(matches!(inspected, Err(Gated::Stalled(_))));
            assert_eq!(
                dir_exists(&gates, tmp.path().to_str().unwrap()).await,
                Ok(true)
            );
            drop(hung);
            tokio::time::timeout(Duration::from_secs(3), gates.settled(folder))
                .await
                .unwrap();
            assert_eq!(separate_export(&gates, &original, &root).await, Ok(true));
        }
        let alias = tmp.path().join("alias");
        symlink(&original, &alias).unwrap();
        assert_eq!(
            separate_export(&gates, &original, &alias.join("missing")).await,
            Ok(false)
        );
    }

    #[tokio::test]
    async fn signed_decypharr_streams_rewrite_and_roll_back_after_symlinks_retire() {
        let h = Harness::new("http://new", Some(Arc::new(AtomicU64::new(0))), None).await;
        let item = h.add_item("1.mkv", "__all__/1/1.mkv").await;
        let id = "00112233-4455-6677-8899-aabbccddeeff/0123456789abcdef";
        let sig = "be08f3245ba31044e61bc1e843493f18d4eb64301a3c281493b06192f97dfa33";
        let hash = sha256_hex(sig);
        h.db.import_decypharr_streams(&[("__all__/1/1.mkv".into(), id.into(), hash)])
            .await
            .unwrap();
        let original = h.tmp.path().join("original");
        symlink(&h.lib_dir, &original).unwrap();
        let state = serde_json::to_string(&AltmountStrm {
            version: ALTMOUNT_STRM_VERSION,
            origin: "/media/dp".into(),
            decypharr_export: Some(crate::upgrade::DecypharrExport {
                path: original.display().to_string(),
                route: "/dp".into(),
            }),
            ..Default::default()
        })
        .unwrap();
        let source = PathSource::Decypharr;
        let paths = serde_json::to_string(&AltmountPaths {
            mount_dir: h.old_mount_dir.display().to_string(),
            ..Default::default()
        })
        .unwrap();
        h.db.write_config(&[(source.strm_key(), &state), (source.key(), &paths)], &[])
            .await
            .unwrap();
        let (access, saver) = crate::upgrade::altmount_strm(&h.db).await.unwrap();
        h.library.parts.dav.access.write().unwrap().altmount_strm = Some(access);
        let library = Library::load(Parts {
            path_source: source,
            ..h.library.parts
        })
        .await;
        let settings = h.config.read().await.settings().clone();
        let url = format!("http://old/media/dp/stream/{id}/1.mkv?s={sig}");
        let link = h.lib_dir.join("1.strm");
        let foreign = h.lib_dir.join("2.strm");
        let bad = url.replace("/dp/", "/other/");
        fs::write(&link, &url).unwrap();
        fs::write(&foreign, &bad).unwrap();
        let resolver = PointerResolver::load(&h.db, &settings).await.unwrap();
        assert_eq!(resolver.pointed(&link).unwrap(), Some(item.id));
        assert_eq!(resolver.altmount_strm(&url), vec![item.id]);
        let cancel = CancellationToken::new();
        library.sweep_altmount(&cancel).await;
        assert_eq!(fs::read_to_string(&link).unwrap(), url);
        assert!(
            library
                .altmount_paths_view()
                .await
                .unwrap()
                .retires_ms
                .is_some()
        );
        assert!(
            library
                .altmount_strm_view()
                .await
                .unwrap()
                .retires_ms
                .is_none()
        );
        library.retire_altmount_paths().await.unwrap();
        fs::remove_file(&original).unwrap();
        library.wake_altmount_sweeps().await;
        library.sweep_altmount(&cancel).await;
        assert_eq!(fs::read_to_string(&link).unwrap(), url);
        let export = export_fixture(h.tmp.path()).await;
        symlink(&export, &original).unwrap();
        library.wake_altmount_sweeps().await;
        library.sweep_altmount(&cancel).await;
        assert_eq!(fs::read_to_string(&foreign).unwrap(), bad);
        let native = fs::read_to_string(&link).unwrap();
        assert!(native.starts_with("http://new/view/.ids/"));
        let view = library.view().await.ok().unwrap();
        assert_eq!(view.decypharr_strm.unwrap().rewritten, 1);
        assert!(view.altmount_strm.is_none());
        let config = h.tmp.path().join("config.json");
        let mut opts = RollbackOptions {
            source,
            dry_run: true,
            decypharr_dir: Some(h.tmp.path().to_owned()),
            decypharr_url: Some("http://old".into()),
            ..Default::default()
        };
        fs::write(
            &config,
            r#"{"app_url":"http://old/media","url_base":"dp","strm":{"secret":"wrong"}}"#,
        )
        .unwrap();
        assert!(rollback_imported(&h.db, &settings, &opts).await.is_err());
        fs::write(
            &config,
            r#"{"app_url":"http://old/media","url_base":"dp","strm":{"secret":"fixture"}}"#,
        )
        .unwrap();
        assert_eq!(
            rollback_imported(&h.db, &settings, &opts)
                .await
                .unwrap()
                .strms_restored,
            1
        );
        assert_eq!(fs::read_to_string(&link).unwrap(), native);
        opts.dry_run = false;
        fs::remove_file(&original).unwrap();
        let err = rollback_imported(&h.db, &settings, &opts)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Decypharr export"));
        assert_eq!(fs::read_to_string(&link).unwrap(), native);
        symlink(&export, &original).unwrap();
        rollback_imported(&h.db, &settings, &opts).await.unwrap();
        let restored = fs::read_to_string(&link).unwrap();
        assert_eq!(resolver.altmount_strm(&restored), vec![item.id]);
        assert!(restored.starts_with("http://old/media/dp/stream/"));
        library.wake_altmount_sweeps().await;
        library.sweep_altmount(&cancel).await;
        library.wake_altmount_sweeps().await;
        library.sweep_altmount(&cancel).await;
        let deadline = library
            .altmount_strm_view()
            .await
            .unwrap()
            .retires_ms
            .unwrap();
        library.tick_altmount(deadline).await;
        assert!(h.db.has_legacy_paths().await.unwrap());
        library.sweep_altmount_at(&cancel, deadline).await;
        assert!(!library.altmount_strm_accepted());
        assert!(!h.db.has_legacy_paths().await.unwrap());
        saver.finish(std::time::Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn decypharr_sweep_rewrites_only_imported_links_and_rolls_back_to_all() {
        let h = Harness::new("", None, None).await;
        // The configured root may itself be a symlink. Don't follow links below it.
        let volume = h.lib_dir.with_extension("volume");
        fs::create_dir(&volume).unwrap();
        let real = volume.join("library");
        fs::rename(&h.lib_dir, &real).unwrap();
        symlink(&real, &h.lib_dir).unwrap();
        let outside = h.lib_dir.with_extension("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, h.lib_dir.join("nested")).unwrap();
        let item = h.add_item("1.mkv", "__all__/100/1.mkv").await;
        let state = serde_json::to_string(&AltmountPaths {
            mount_dir: h.old_mount_dir.display().to_string(),
            ..AltmountPaths::default()
        })
        .unwrap();
        h.db.write_config(&[(DECYPHARR_PATHS_KEY, &state)], &[])
            .await
            .unwrap();
        let (source, paths) = crate::upgrade::imported_paths(&h.db).await.unwrap();
        assert_eq!(source, PathSource::Decypharr);
        let (uses, saver) = paths.unwrap();
        h.vfs.set_legacy_paths(Some(uses));
        let library = Library::load(Parts {
            path_source: source,
            ..h.library.parts
        })
        .await;
        library.tick_altmount(now_ms()).await;
        assert!(h.db.has_legacy_paths().await.unwrap());
        assert!(h.vfs.lookup("/__all__/100/1.mkv").await.unwrap().is_some());
        assert!(h.vfs.lookup("/nzbs/100/1.mkv").await.unwrap().is_none());
        let settings = h.config.read().await.settings().clone();
        let resolver = PointerResolver::load(&h.db, &settings).await.unwrap();
        let canonical = h.old_mount_dir.join("__all__/100/1.mkv");
        let old = h.old_mount_dir.join("nzbs/100/1.mkv");
        let new = h.mount_dir.join("nzbs/100/1.mkv");
        let debrid = h.old_mount_dir.join("__all__/100/2.mkv");
        let link = h.lib_dir.join("1.mkv");
        let other = h.lib_dir.join("2.mkv");
        let native = h.lib_dir.join("3.mkv");
        // Resolve from the real parent, even though the old file is unavailable.
        let relative = "../../altmount-mnt/nzbs/100/1.mkv";
        symlink(relative, &link).unwrap();
        let untouched = outside.join("4.mkv");
        symlink(&old, &untouched).unwrap();
        symlink(&debrid, &other).unwrap();
        symlink(&new, &native).unwrap();
        assert_eq!(resolver.pointed(&link).unwrap(), Some(item.id));
        assert_eq!(resolver.imported_link(&old), Some(item.id));
        assert_eq!(resolver.pointed(&native).unwrap(), None);
        assert_eq!(resolver.pointed(&other).unwrap(), None);
        let cancel = CancellationToken::new();
        library.sweep_altmount(&cancel).await;
        let rewritten = fs::read_link(&link).unwrap();
        assert!(rewritten.starts_with(h.mount_dir.join(".ids")));
        assert_eq!(fs::read_link(&other).unwrap(), debrid);
        assert_eq!(fs::read_link(&native).unwrap(), new);
        assert_eq!(fs::read_link(&untouched).unwrap(), old);
        let view = library.view().await.ok().unwrap();
        assert!(view.altmount_paths.is_none());
        let paths = view.decypharr_paths.unwrap();
        assert_eq!((paths.uses, paths.rewritten), (1, 1));
        let mut opts = RollbackOptions {
            source: PathSource::Decypharr,
            dry_run: true,
            ..RollbackOptions::default()
        };
        assert_eq!(
            rollback_imported(&h.db, &settings, &opts)
                .await
                .unwrap()
                .symlinks_restored,
            1
        );
        assert_eq!(fs::read_link(&link).unwrap(), rewritten);
        opts.dry_run = false;
        rollback_imported(&h.db, &settings, &opts).await.unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), canonical);
        library.wake_altmount_sweeps().await;
        library.sweep_altmount(&cancel).await;
        library.wake_altmount_sweeps().await;
        library.sweep_altmount(&cancel).await;
        library.tick_altmount(now_ms()).await;
        let view = library.altmount_paths_view().await.unwrap();
        let deadline = view.retires_ms.unwrap();
        let offline = h.lib_dir.with_extension("offline");
        fs::rename(&h.lib_dir, &offline).unwrap();
        fs::create_dir(&h.lib_dir).unwrap();
        // Production ticks before sweeping, even when the last scan was clean.
        library.tick_altmount(deadline).await;
        assert!(h.db.has_legacy_paths().await.unwrap());
        library.sweep_altmount_at(&cancel, deadline).await;
        assert!(h.db.has_legacy_paths().await.unwrap());
        assert_eq!(
            library.altmount_paths_view().await.unwrap().retires_ms,
            None
        );
        fs::remove_dir(&h.lib_dir).unwrap();
        fs::rename(offline, &h.lib_dir).unwrap();
        library.wake_altmount_sweeps().await;
        library.sweep_altmount(&cancel).await;
        let view = library.altmount_paths_view().await.unwrap();
        let deadline = view.retires_ms.unwrap();
        // A folder saved during the pass is not covered by it.
        let wake_gen = library.altmount_wake_gen.load(Ordering::Acquire);
        let config = library.parts.config.read().await;
        library
            .tick_compatibility(
                deadline,
                Some(CompletedScan {
                    wake_gen,
                    dirs: &[],
                    config: &config,
                    paths: true,
                    strm: false,
                }),
            )
            .await;
        drop(config);
        assert!(h.db.has_legacy_paths().await.unwrap());
        library.tick_altmount(deadline).await;
        assert!(h.db.has_legacy_paths().await.unwrap());
        library.sweep_altmount_at(&cancel, deadline).await;
        assert!(!h.db.has_legacy_paths().await.unwrap());
        assert!(!h.vfs.legacy_paths_enabled());
        saver.finish(std::time::Duration::from_secs(5)).await;
    }

    #[tokio::test]
    async fn sweep_rewrites_symlinks_and_strms_and_leaves_the_rest_alone() {
        let api_key = "test-altmount-api-key";
        let key = download_key(api_key);
        let stored = verifier(&key);
        let h = Harness::new(
            "http://infinidysk.local:3000",
            Some(Arc::new(AtomicU64::new(0))),
            Some(infinidysk_webdav::AltmountStrm {
                decypharr: None,
                key_hashes: vec![stored.clone()],
                uses: Arc::new(AtomicU64::new(0)),
            }),
        )
        .await;
        h.flag(None, &stored, None).await;

        let item1 = h
            .add_item("1001.mkv", "complete/movies/1001/1001.mkv")
            .await;
        let item2 = h.add_item("1002.mkv", "complete/tv/1002/1002.mkv").await;
        // Two items whose paths collide between a literal `+` and a form-decoded space.
        let ambig_plus = h.add_item("1003.mkv", "complete/tv/1003/a+b.mkv").await;
        let ambig_space = h.add_item("1004.mkv", "complete/tv/1003/a b.mkv").await;
        assert_ne!(ambig_plus.id, ambig_space.id);

        // Two symlinks to the same legacy path.
        let dir_a = h.lib_dir.join("dir_a");
        let dir_b = h.lib_dir.join("dir_b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        let old_target = format!(
            "{}/complete/movies/1001/1001.mkv",
            h.old_mount_dir.display()
        );
        let (link1, link2) = (dir_a.join("1001.mkv"), dir_b.join("1001_copy.mkv"));
        symlink(&old_target, &link1).unwrap();
        symlink(&old_target, &link2).unwrap();

        // Real sidecar files stay as they are.
        let (srt, nfo) = (dir_a.join("1001.srt"), dir_a.join("1001.nfo"));
        fs::write(&srt, b"subtitle bytes").unwrap();
        fs::write(&nfo, b"<nfo/>").unwrap();

        // A directory symlink out of the library is never followed.
        let outside = h.tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let outside_link = outside.join("outside.mkv");
        symlink(&old_target, &outside_link).unwrap();
        symlink(&outside, h.lib_dir.join("linked_dir")).unwrap();

        // A valid altmount STRM is rewritten in place, with a fresher mtime.
        let origin = "http://altmount.local:8080";
        let valid_strm = dir_a.join("1002.strm");
        fs::write(
            &valid_strm,
            strm_url(origin, "complete/tv/1002/1002.mkv", &key),
        )
        .unwrap();
        let before = fs::symlink_metadata(&valid_strm)
            .unwrap()
            .modified()
            .unwrap();

        // A foreign URL, a wrong key and an ambiguous path stay as they are.
        let foreign_strm = dir_a.join("foreign.strm");
        fs::write(&foreign_strm, "https://other.example/video.mp4").unwrap();
        let wrong_key_strm = dir_a.join("wrong_key.strm");
        let wrong_url = strm_url(origin, "complete/tv/1002/1002.mkv", &"0".repeat(64));
        fs::write(&wrong_key_strm, &wrong_url).unwrap();
        let ambig_strm = dir_a.join("ambig.strm");
        let ambig_url = strm_url(origin, "complete/tv/1003/a+b.mkv", &key);
        fs::write(&ambig_strm, &ambig_url).unwrap();

        let cancel = CancellationToken::new();
        h.library.sweep_altmount(&cancel).await;

        let expected_link = format!("{}/{}", h.mount_dir.display(), item1.id.ids_path());
        for link in [&link1, &link2] {
            assert_eq!(
                fs::read_link(link).unwrap().to_string_lossy(),
                expected_link
            );
        }
        assert_eq!(fs::read(&srt).unwrap(), b"subtitle bytes");
        assert_eq!(fs::read(&nfo).unwrap(), b"<nfo/>");
        assert_eq!(
            fs::read_link(&outside_link).unwrap().to_string_lossy(),
            old_target,
            "a directory symlink out of the library is never followed"
        );

        let expected_strm = crate::handoff::strm_url(
            "http://infinidysk.local:3000",
            "native-strm-secret",
            item2.id,
            "mkv",
        );
        assert_eq!(fs::read_to_string(&valid_strm).unwrap(), expected_strm);
        let after = fs::symlink_metadata(&valid_strm)
            .unwrap()
            .modified()
            .unwrap();
        assert!(after > before, "a media server must re-read the STRM");
        assert_eq!(
            fs::read_to_string(&foreign_strm).unwrap(),
            "https://other.example/video.mp4"
        );
        assert_eq!(fs::read_to_string(&wrong_key_strm).unwrap(), wrong_url);
        assert_eq!(
            fs::read_to_string(&ambig_strm).unwrap(),
            ambig_url,
            "an ambiguous STRM stays unresolved and untouched"
        );

        let paths = h.library.altmount_paths_view().await.unwrap();
        assert_eq!(paths.rewritten, 2);
        assert_eq!(paths.clean_ms, None, "the pass found pointers: not clean");
        let strm = h.library.altmount_strm_view().await.unwrap();
        assert_eq!(strm.rewritten, 1);
        assert_eq!(strm.clean_ms, None);

        // The next pass finds the symlinks clean; the ambiguous STRM keeps the STRM pass
        // from being clean.
        h.library.wake_altmount_sweeps().await;
        h.library.sweep_altmount(&cancel).await;
        assert!(
            h.library
                .altmount_paths_view()
                .await
                .unwrap()
                .clean_ms
                .is_some()
        );
        assert_eq!(h.library.altmount_strm_view().await.unwrap().clean_ms, None);

        // Without the ambiguous file the STRM pass is clean too.
        fs::remove_file(&ambig_strm).unwrap();
        h.library.wake_altmount_sweeps().await;
        h.library.sweep_altmount(&cancel).await;
        assert!(
            h.library
                .altmount_strm_view()
                .await
                .unwrap()
                .clean_ms
                .is_some()
        );

        // Rollback: the swept pointers go back to altmount's form.
        let settings = h.config.read().await.settings().clone();
        // A native link that altmount never knew stays as it is.
        let native_only = ItemId::new();
        let native_link = dir_a.join("native_new.mkv");
        let native_target = format!("{}/{}", h.mount_dir.display(), native_only.ids_path());
        symlink(&native_target, &native_link).unwrap();

        // A wrong key fails before anything changes.
        let bad = rollback_imported(
            &h.db,
            &settings,
            &RollbackOptions {
                altmount_key: Some("wrong-key".to_owned()),
                ..RollbackOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(bad.to_string().contains("does not match"), "{bad}");

        // A dry run counts and changes nothing.
        let dry = rollback_imported(
            &h.db,
            &settings,
            &RollbackOptions {
                dry_run: true,
                altmount_key: Some(api_key.to_owned()),
                ..RollbackOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(dry.symlinks_restored, 2);
        assert_eq!(dry.strms_restored, 1);
        assert_eq!(dry.skipped_unmapped, 1);
        assert_eq!(
            fs::read_link(&link1).unwrap().to_string_lossy(),
            expected_link,
            "a dry run leaves symlinks alone"
        );
        assert_eq!(
            fs::read_to_string(&valid_strm).unwrap(),
            expected_strm,
            "a dry run leaves .strm files alone"
        );

        let applied = rollback_imported(
            &h.db,
            &settings,
            &RollbackOptions {
                altmount_key: Some(api_key.to_owned()),
                ..RollbackOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(applied.symlinks_restored, 2);
        assert_eq!(applied.strms_restored, 1);
        assert_eq!(applied.errors, 0);
        for link in [&link1, &link2] {
            assert_eq!(fs::read_link(link).unwrap().to_string_lossy(), old_target);
        }
        assert_eq!(
            fs::read_to_string(&valid_strm).unwrap(),
            strm_url(origin, "complete/tv/1002/1002.mkv", &key)
        );
        assert_eq!(
            fs::read_link(&native_link).unwrap().to_string_lossy(),
            native_target,
            "a native link altmount never knew stays"
        );
    }

    #[tokio::test]
    async fn failed_retirement_restores_hit_admission_and_preserves_the_count() {
        let uses = Arc::new(AtomicU64::new(3));
        let h = Harness::new(
            "http://infinidysk.local:3000",
            Some(Arc::clone(&uses)),
            None,
        )
        .await;
        h.db.close().await;

        std::assert_matches!(
            h.library.retire_altmount_paths().await,
            Err(infinidysk_db::Error::Sqlx(sqlx::Error::PoolClosed))
        );
        assert_eq!(uses.load(Ordering::Acquire), 3);
        assert!(h.vfs.legacy_paths_enabled());
    }

    #[tokio::test]
    async fn retirement_requires_seven_quiet_days_and_clears_legacy_paths_once_both_retire() {
        let paths_uses = Arc::new(AtomicU64::new(0));
        let strm_uses = Arc::new(AtomicU64::new(0));
        let stored = verifier(&download_key("key-1"));
        let h = Harness::new(
            "http://infinidysk.local:3000",
            Some(Arc::clone(&paths_uses)),
            Some(infinidysk_webdav::AltmountStrm {
                decypharr: None,
                key_hashes: vec![stored.clone()],
                uses: Arc::clone(&strm_uses),
            }),
        )
        .await;
        h.add_item("2001.mkv", "complete/movies/2001/2001.mkv")
            .await;

        let now = now_ms();
        let eight_days_ago = now - GRACE_MS - HOUR_MS;
        h.flag(Some(eight_days_ago), &stored, None).await;
        let clean_sweep = serde_json::to_string(&Sweep {
            clean_ms: Some(eight_days_ago),
            next_ms: now + HOUR_MS,
            ..Sweep::default()
        })
        .unwrap();
        h.db.write_config(
            &[
                (ALTMOUNT_PATHS_SWEEP_KEY, &clean_sweep),
                (ALTMOUNT_STRM_SWEEP_KEY, &clean_sweep),
            ],
            &[],
        )
        .await
        .unwrap();

        // The first tick after a start must not retire before a fresh complete sweep has
        // verified the library: an invalidation may not have been saved before a restart.
        paths_uses.fetch_add(1, Ordering::Relaxed);
        h.library.tick_altmount(now).await;
        assert!(
            h.library.altmount_strm_accepted(),
            "the first tick after a start waits for a fresh sweep"
        );

        // After a sweep verified the empty library, the recent symlink hit still keeps the
        // paths active, while the STRM flag (no hits, clean 8 days ago) retires.
        h.library.sweep_altmount(&CancellationToken::new()).await;
        h.library.tick_altmount(now).await;
        assert!(
            h.vfs.legacy_paths_enabled(),
            "a recent hit resets the 7-day quiet clock"
        );
        assert!(
            !h.library.altmount_strm_accepted(),
            "a clean sweep and 7 quiet days retire the STRM route"
        );
        assert!(
            h.db.has_legacy_paths().await.unwrap(),
            "legacy_paths stays until both flags retired"
        );
        assert_eq!(
            infinidysk_vfs::ALTMOUNT_RETIRED_BIT & strm_uses.load(Ordering::Relaxed),
            infinidysk_vfs::ALTMOUNT_RETIRED_BIT,
            "a retired route admits no further use"
        );

        // When the symlink flag retires too, `legacy_paths` goes.
        h.library.retire_altmount_paths().await.unwrap();
        assert!(!h.vfs.legacy_paths_enabled());
        assert!(!h.db.has_legacy_paths().await.unwrap());
        for uses in [paths_uses, strm_uses] {
            assert_ne!(
                uses.load(Ordering::Acquire) & infinidysk_vfs::ALTMOUNT_RETIRED_BIT,
                0
            );
        }
        assert!(h.library.altmount_paths_view().await.is_none());
        assert!(h.library.altmount_strm_view().await.is_none());

        // With the rows gone, a rollback refuses cleanly.
        let settings = h.config.read().await.settings().clone();
        let err = rollback_imported(&h.db, &settings, &RollbackOptions::default())
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no altmount legacy_paths"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn the_symlink_sweep_waits_for_the_destination_mount() {
        let h = Harness::new(
            "http://infinidysk.local:3000",
            Some(Arc::new(AtomicU64::new(0))),
            None,
        )
        .await;
        h.flag(None, "unused", None).await;
        let item = h
            .add_item("3001.mkv", "complete/movies/3001/3001.mkv")
            .await;
        let link = h.lib_dir.join("3001.mkv");
        let old_target = format!(
            "{}/complete/movies/3001/3001.mkv",
            h.old_mount_dir.display()
        );
        symlink(&old_target, &link).unwrap();
        // The mount is not up: its `.ids` folder is gone.
        fs::remove_dir_all(h.mount_dir.join(".ids")).unwrap();
        h.library.sweep_altmount(&CancellationToken::new()).await;
        assert_eq!(
            fs::read_link(&link).unwrap().to_string_lossy(),
            old_target,
            "no rewrite into a mount that is not up"
        );
        assert_eq!(
            h.library.altmount_paths_view().await.unwrap().clean_ms,
            None
        );

        fs::create_dir_all(h.mount_dir.join(".ids")).unwrap();
        h.library.wake_altmount_sweeps().await;
        h.library.sweep_altmount(&CancellationToken::new()).await;
        assert_eq!(
            fs::read_link(&link).unwrap().to_string_lossy(),
            format!("{}/{}", h.mount_dir.display(), item.id.ids_path())
        );
    }

    #[test]
    fn rollback_accepts_the_key_of_a_versionless_strm_record() {
        let download_key = sha256_hex("api-key");
        let v0 = AltmountStrm {
            version: 0,
            origin: "http://h".to_owned(),
            decypharr_export: None,
            key_hashes: vec![download_key.clone()],
            uses: 0,
            last_used_ms: None,
        };
        let verifiers = rollback_key_verifiers(Some(&v0));
        assert!(infinidysk_webdav::verify_altmount_download_key(
            &verifiers,
            &download_key
        ));
        let current = AltmountStrm {
            version: ALTMOUNT_STRM_VERSION,
            key_hashes: verifiers.clone(),
            ..v0
        };
        assert_eq!(rollback_key_verifiers(Some(&current)), verifiers);
    }

    #[tokio::test]
    async fn an_empty_public_url_defers_strm_rewrites_but_a_library_without_strms_is_clean() {
        let key = download_key("key-2");
        let stored = verifier(&key);
        let h = Harness::new(
            "",
            None,
            Some(infinidysk_webdav::AltmountStrm {
                decypharr: None,
                key_hashes: vec![stored.clone()],
                uses: Arc::new(AtomicU64::new(0)),
            }),
        )
        .await;
        h.flag(None, &stored, None).await;
        h.add_item("3002.mkv", "complete/movies/3002/3002.mkv")
            .await;

        // With an altmount STRM file and no public URL the file stays as it is and the
        // pass is not clean.
        let strm_path = h.lib_dir.join("3002.strm");
        let url = strm_url(
            "http://altmount.local:8080",
            "complete/movies/3002/3002.mkv",
            &key,
        );
        fs::write(&strm_path, &url).unwrap();
        let cancel = CancellationToken::new();
        h.library.sweep_altmount(&cancel).await;
        assert_eq!(fs::read_to_string(&strm_path).unwrap(), url);
        assert_eq!(h.library.altmount_strm_view().await.unwrap().clean_ms, None);

        // Without the STRM file the pass is clean even with no public URL.
        fs::remove_file(&strm_path).unwrap();
        h.library.wake_altmount_sweeps().await;
        h.library.sweep_altmount(&cancel).await;
        assert!(
            h.library
                .altmount_strm_view()
                .await
                .unwrap()
                .clean_ms
                .is_some()
        );
    }

    #[tokio::test]
    async fn rollback_skips_a_missing_strm_dir_and_fails_on_an_unreadable_one() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }

        let h = Harness::new("http://infinidysk.local:3000", None, None).await;
        h.flag(None, "unused", None).await;
        h.add_item("4001.mkv", "complete/movies/4001/4001.mkv")
            .await;

        let mut settings = h.config.read().await.settings().clone();
        // A completed STRM directory that does not exist has nothing to roll back.
        settings.imports.strm_dir = h.tmp.path().join("absent-strm").display().to_string();
        let report = rollback_imported(
            &h.db,
            &settings,
            &RollbackOptions {
                dry_run: true,
                ..RollbackOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(report.errors, 0);

        // An unreadable ancestor fails the rollback instead of silently leaving it out.
        let locked = h.tmp.path().join("locked");
        let nested_strm = locked.join("strm");
        fs::create_dir_all(&nested_strm).unwrap();
        let _restore = RestoreMode(locked.clone());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        // Root bypasses mode 000: assert only when the system really denies the access.
        if fs::metadata(&nested_strm).is_err() {
            settings.imports.strm_dir = nested_strm.display().to_string();
            let err = rollback_imported(
                &h.db,
                &settings,
                &RollbackOptions {
                    dry_run: true,
                    ..RollbackOptions::default()
                },
            )
            .await
            .unwrap_err();
            assert!(
                err.to_string().contains("completed STRM directory"),
                "{err}"
            );
        }
    }

    #[tokio::test]
    async fn rollback_refuses_symlinks_once_their_flag_retired_but_restores_the_strm_dir() {
        let api_key = "override-only-key";
        let key = download_key(api_key);
        let h = Harness::new("http://infinidysk.local:3000", None, None).await;
        let item = h
            .add_item("5001.mkv", "complete/movies/5001/5001.mkv")
            .await;

        // Only the STRM record is left; the symlink one has retired.
        let strm = serde_json::to_string(&AltmountStrm {
            version: ALTMOUNT_STRM_VERSION,
            origin: "http://altmount.local:8080".to_owned(),
            decypharr_export: None,
            key_hashes: vec![verifier(&key)],
            uses: 0,
            last_used_ms: None,
        })
        .unwrap();
        h.db.write_config(&[(ALTMOUNT_STRM_KEY, &strm)], &[])
            .await
            .unwrap();

        let mut settings = h.config.read().await.settings().clone();
        let link = h.lib_dir.join("5001.mkv");
        symlink(
            format!("{}/{}", h.mount_dir.display(), item.id.ids_path()),
            &link,
        )
        .unwrap();
        let err = rollback_imported(
            &h.db,
            &settings,
            &RollbackOptions {
                dry_run: true,
                altmount_key: Some(api_key.to_owned()),
                ..RollbackOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("upgrade.altmount_paths is already retired"),
            "{err}"
        );

        // With no library folder and a native STRM in the completed STRM directory, the
        // rollback restores that file.
        settings.imports.library_dirs.clear();
        let strm_file = PathBuf::from(&settings.imports.strm_dir).join("5001.strm");
        fs::write(
            &strm_file,
            crate::handoff::strm_url(
                "http://infinidysk.local:3000",
                "native-strm-secret",
                item.id,
                "mkv",
            ),
        )
        .unwrap();
        let applied = rollback_imported(
            &h.db,
            &settings,
            &RollbackOptions {
                altmount_key: Some(api_key.to_owned()),
                ..RollbackOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(applied.strms_restored, 1);
        assert_eq!(applied.symlinks_restored, 0);
        assert_eq!(
            fs::read_to_string(&strm_file).unwrap(),
            strm_url(
                "http://altmount.local:8080",
                "complete/movies/5001/5001.mkv",
                &key
            )
        );
    }
}
