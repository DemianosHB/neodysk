//! Altmount legacy pointers: matching them against `legacy_paths`, the library sweep that
//! rewrites them to native pointers, and the retirement of the compatibility flags once the
//! sweep is clean and nothing uses them.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use infinidysk_core::ItemId;
use infinidysk_db::{Db, now_ms};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::gate::{Gated, Gates, folder_of};
use super::{
    GRACE_MS, HOUR_MS, LegacyView, Library, Pointer, SWEEP_PACE, Sweep, Target, dir_exists,
    folders, holds, mount_dirs, mount_up, normalize, pointer_modes, put, try_stored,
};
use crate::config::Settings;
use crate::confined::Root;
use crate::handoff::MAX_STRM_BYTES;
use crate::upgrade::{
    ALTMOUNT_PATHS_KEY, ALTMOUNT_STRM_KEY, ALTMOUNT_USES, AltmountPaths, AltmountStrm,
    flush_altmount_paths, flush_altmount_strm,
};

/// Config key: the [`Sweep`] of altmount's path-based symlinks.
pub(super) const ALTMOUNT_PATHS_SWEEP_KEY: &str = "library.altmount_paths_sweep";
/// Config key: the [`Sweep`] of altmount's `/api/files/stream` STRM files.
pub(super) const ALTMOUNT_STRM_SWEEP_KEY: &str = "library.altmount_strm_sweep";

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

/// Matcher for altmount path-based symlinks and `/api/files/stream` STRM files against
/// persisted `legacy_paths`.
#[derive(Clone, Debug, Default)]
pub(crate) struct AltmountMatcher {
    mount_dirs: Vec<String>,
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
            strm_key_hashes,
            legacy_paths,
            paths_enabled,
            strm_enabled,
        }
    }

    /// Resolves a symlink at `path` with target `text` against `legacy_paths`, ignoring
    /// symlinks that already point into `/.ids/`.
    pub(crate) fn match_symlink(&self, path: &Path, target_text: &str) -> Option<ItemId> {
        if !self.paths_enabled || self.legacy_paths.is_empty() {
            return None;
        }
        let resolved = normalize(&path.parent()?.join(target_text));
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
                .match_symlink(path, &text)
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

/// Clears [`infinidysk_webdav::ALTMOUNT_RETIRED_BIT`] on drop unless [`Self::keep`] ran,
/// so a failed save or a dropped request future restores hit admission.
struct RetiredBit<'a> {
    counter: &'a std::sync::atomic::AtomicU64,
    keep: bool,
}

impl<'a> RetiredBit<'a> {
    const fn new(counter: &'a std::sync::atomic::AtomicU64) -> Self {
        Self {
            counter,
            keep: false,
        }
    }

    /// The retirement is saved; the bit stays set.
    fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for RetiredBit<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.counter
                .fetch_and(!infinidysk_webdav::ALTMOUNT_RETIRED_BIT, Ordering::Release);
        }
    }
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
    altmount: Option<AltmountMatcher>,
}

impl PointerResolver {
    pub(crate) async fn load(db: &Db, settings: &Settings) -> Result<Self, String> {
        let mut dirs = mount_dirs(db, settings).await;
        let paths_state: Option<AltmountPaths> = try_stored(db, ALTMOUNT_PATHS_KEY).await?;
        let strm_state: Option<AltmountStrm> = try_stored(db, ALTMOUNT_STRM_KEY).await?;
        let paths_enabled = paths_state.is_some();
        let strm_enabled = strm_state
            .as_ref()
            .is_some_and(|s| !s.key_hashes.is_empty());
        if let Some(p) = &paths_state
            && !p.mount_dir.trim_end_matches('/').is_empty()
        {
            dirs.push(p.mount_dir.trim_end_matches('/').to_owned());
            dirs.sort();
            dirs.dedup();
        }
        let altmount = if paths_enabled || strm_enabled {
            let legacy_paths: HashMap<String, ItemId> = db
                .legacy_path_entries()
                .await
                .map_err(|e| format!("could not load altmount legacy_paths: {e}"))?
                .into_iter()
                .collect();
            Some(AltmountMatcher::new(
                dirs,
                strm_state.map_or_else(Vec::new, |s| s.key_hashes),
                legacy_paths,
                paths_enabled,
                strm_enabled,
            ))
        } else {
            None
        };
        Ok(Self { altmount })
    }

    /// Resolves an altmount symlink target (for a walk that already called `read_link`).
    pub(crate) fn altmount_link(&self, path: &Path, target: &str) -> Option<ItemId> {
        self.altmount.as_ref()?.match_symlink(path, target)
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
            let mut out = AltmountWalk::default();
            walk_dir(&dir, &matcher, &skip, &mut out, progress).map(|()| out)
        })
        .await
}

fn walk_dir(
    dir: &Path,
    matcher: &AltmountMatcher,
    skip: &[PathBuf],
    out: &mut AltmountWalk,
    progress: &AtomicUsize,
) -> io::Result<()> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        paths.push(entry?.path());
        progress.fetch_add(1, Ordering::Relaxed);
    }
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
                other => other?,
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
    Ok(())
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

    /// Flushes pending altmount compatibility hits and retires either flag once its
    /// library sweep has been clean and unused for 7 days (`GRACE_MS`). Read errors keep
    /// the flag active so an unknown state never triggers premature retirement. Holds
    /// [`ALTMOUNT_USES`] and `self.altmount` and claims [`infinidysk_webdav::ALTMOUNT_RETIRED_BIT`]
    /// via CAS before writing to the database, so no concurrent or in-flight hit can slip
    /// past automatic retirement.
    pub(super) async fn tick_altmount(&self, now: i64) {
        let _uses = ALTMOUNT_USES.lock().await;
        let _guard = self.altmount.lock().await;
        if let Some(uses) = self.parts.vfs.legacy_paths_uses() {
            flush_altmount_paths(&self.parts.db, &uses).await;
        }
        if self.altmount_paths_accepted()
            && self.altmount_paths_sweep.load(Ordering::Acquire) == SWEEP_VERIFIED
            && let Ok(Some(state)) =
                try_stored::<AltmountPaths>(&self.parts.db, ALTMOUNT_PATHS_KEY).await
            && let Ok(Some(sweep)) =
                try_stored::<Sweep>(&self.parts.db, ALTMOUNT_PATHS_SWEEP_KEY).await
            && retirement_ms(sweep.clean_ms, state.last_used_ms, SWEEP_VERIFIED)
                .is_some_and(|retires| retires <= now)
            && let Some(counter) = self.parts.vfs.legacy_paths_uses()
        {
            if counter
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
                        "retired altmount legacy symlink paths: no library symlink and no playback used them for 7 days"
                    );
                }
            } else {
                // A hit was admitted concurrently; flush it so last_used_ms resets the clock.
                flush_altmount_paths(&self.parts.db, &counter).await;
            }
        }
        if let Some(uses) = self.altmount_strm_uses() {
            flush_altmount_strm(&self.parts.db, &uses).await;
        }
        if self.altmount_strm_accepted()
            && self.altmount_strm_sweep.load(Ordering::Acquire) == SWEEP_VERIFIED
            && let Ok(Some(state)) =
                try_stored::<AltmountStrm>(&self.parts.db, ALTMOUNT_STRM_KEY).await
            && let Ok(Some(sweep)) =
                try_stored::<Sweep>(&self.parts.db, ALTMOUNT_STRM_SWEEP_KEY).await
            && retirement_ms(sweep.clean_ms, state.last_used_ms, SWEEP_VERIFIED)
                .is_some_and(|retires| retires <= now)
            && let Some(counter) = self.altmount_strm_uses()
        {
            if counter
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
                        "retired altmount /api/files/stream STRM support: no library STRM and no player used it for 7 days"
                    );
                }
            } else {
                flush_altmount_strm(&self.parts.db, &counter).await;
            }
        }
        if self.altmount_cleanup.load(Ordering::Relaxed) {
            self.maybe_clear_legacy_paths().await;
        }
    }

    /// The live hit counter of altmount STRM compatibility, while it is accepted.
    fn altmount_strm_uses(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicU64>> {
        self.parts
            .dav
            .access
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .altmount_strm
            .as_ref()
            .map(|s| std::sync::Arc::clone(&s.uses))
    }

    /// Removes the altmount symlink flag, then stops accepting path-based symlinks, and
    /// clears `legacy_paths` if altmount STRM compatibility is already retired. A failed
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
                .write_config(&[], &[ALTMOUNT_PATHS_KEY, ALTMOUNT_PATHS_SWEEP_KEY])
                .await?;
            self.maybe_clear_legacy_paths().await;
            Ok(())
        }
    }

    async fn finish_retire_altmount_paths(
        &self,
        counter: &std::sync::atomic::AtomicU64,
    ) -> Result<(), infinidysk_db::Error> {
        let retired = RetiredBit::new(counter);
        if let Err(error) = self
            .parts
            .db
            .write_config(&[], &[ALTMOUNT_PATHS_KEY, ALTMOUNT_PATHS_SWEEP_KEY])
            .await
        {
            warn!(reason = %error, "could not save retired altmount symlink state");
            return Err(error);
        }
        retired.keep();
        self.altmount_paths_sweep
            .store(SWEEP_UNVERIFIED, Ordering::Release);
        self.parts.vfs.set_legacy_paths(None);
        self.maybe_clear_legacy_paths().await;
        Ok(())
    }

    /// Removes the altmount STRM flag, then stops accepting `/api/files/stream` STRM URLs,
    /// and clears `legacy_paths` if altmount symlink compatibility is already retired. A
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
                .write_config(&[], &[ALTMOUNT_STRM_KEY, ALTMOUNT_STRM_SWEEP_KEY])
                .await?;
            self.maybe_clear_legacy_paths().await;
            Ok(())
        }
    }

    async fn finish_retire_altmount_strm(
        &self,
        counter: &std::sync::atomic::AtomicU64,
    ) -> Result<(), infinidysk_db::Error> {
        let retired = RetiredBit::new(counter);
        if let Err(error) = self
            .parts
            .db
            .write_config(&[], &[ALTMOUNT_STRM_KEY, ALTMOUNT_STRM_SWEEP_KEY])
            .await
        {
            warn!(reason = %error, "could not save retired altmount STRM state");
            return Err(error);
        }
        retired.keep();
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
                if cfg
                    .iter()
                    .any(|(k, _)| k == ALTMOUNT_PATHS_KEY || k == ALTMOUNT_STRM_KEY) =>
            {
                self.altmount_cleanup.store(false, Ordering::Relaxed);
                return;
            }
            Ok(_) => {}
            Err(error) => {
                self.altmount_cleanup.store(true, Ordering::Relaxed);
                warn!(reason = %error, "could not verify altmount flags before clearing legacy_paths");
                return;
            }
        }
        match self.parts.db.clear_legacy_paths().await {
            Ok(rows) => {
                self.altmount_cleanup.store(false, Ordering::Relaxed);
                if rows > 0 {
                    info!(
                        rows,
                        "cleared altmount legacy_paths after both compatibility flags retired"
                    );
                }
            }
            Err(error) => {
                self.altmount_cleanup.store(true, Ordering::Relaxed);
                warn!(reason = %error, "could not clear altmount legacy_paths");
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
        let state: AltmountPaths = self.stored(ALTMOUNT_PATHS_KEY).await.unwrap_or_default();
        let sweep: Sweep = self
            .stored(ALTMOUNT_PATHS_SWEEP_KEY)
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
        let state: AltmountStrm = self.stored(ALTMOUNT_STRM_KEY).await.unwrap_or_default();
        let sweep: Sweep = self
            .stored(ALTMOUNT_STRM_SWEEP_KEY)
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

    /// Resets `next_ms` on active altmount sweeps so a manual library check runs them right
    /// away without waiting 24 hours. Uses atomic `update_config_entry` so retired sweep
    /// keys are never resurrected, and bumps `altmount_wake_gen` so an in-flight sweep
    /// preserves this request when it finishes.
    pub(super) async fn wake_altmount_sweeps(&self) {
        let _writing = self.parts.db.write_permit().await;
        let _guard = self.altmount.lock().await;
        self.altmount_wake_gen.fetch_add(1, Ordering::AcqRel);
        for (active, key) in [
            (self.altmount_paths_accepted(), ALTMOUNT_PATHS_SWEEP_KEY),
            (self.altmount_strm_accepted(), ALTMOUNT_STRM_SWEEP_KEY),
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
                warn!(reason = %error, key, "could not reset altmount sweep schedule");
            }
        }
    }

    /// Rewrites altmount symlinks to `/.ids` and altmount `.strm` files to native signed
    /// URLs in place while nothing streams or imports, sharing one walk per folder when
    /// both sweeps are due.
    pub(super) async fn sweep_altmount(&self, cancel: &CancellationToken) {
        let paths_on = self.altmount_paths_accepted();
        let strm_on = self.altmount_strm_accepted();
        if (!paths_on && !strm_on) || (self.parts.busy)() {
            return;
        }
        let wake_gen = self.altmount_wake_gen.load(Ordering::Acquire);
        let now = now_ms();
        let paths_guard = self.altmount_paths_sweep.load(Ordering::Acquire);
        let strm_guard = self.altmount_strm_sweep.load(Ordering::Acquire);
        let mut paths_state: Sweep = if paths_on {
            self.stored(ALTMOUNT_PATHS_SWEEP_KEY)
                .await
                .unwrap_or_default()
        } else {
            Sweep::default()
        };
        if paths_guard == SWEEP_UNCLEAN {
            paths_state.clean_ms = None;
        }
        let mut strm_state: Sweep = if strm_on {
            self.stored(ALTMOUNT_STRM_SWEEP_KEY)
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
            match try_stored::<AltmountPaths>(&self.parts.db, ALTMOUNT_PATHS_KEY).await {
                Ok(Some(cfg)) => Some(cfg),
                Ok(None) => {
                    // Retired concurrently or missing while runtime is active: do not mark clean.
                    paths_due = false;
                    None
                }
                Err(reason) => {
                    warn!(%reason, "could not read altmount symlink config; deferring symlink sweep");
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
            match try_stored::<AltmountStrm>(&self.parts.db, ALTMOUNT_STRM_KEY).await {
                Ok(Some(cfg)) if !cfg.key_hashes.is_empty() => Some(cfg),
                Ok(_) => {
                    strm_due = false;
                    None
                }
                Err(reason) => {
                    warn!(%reason, "could not read altmount STRM config; deferring STRM sweep");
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
                warn!(reason = %error, "could not read legacy_paths for altmount sweep");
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

        // Only the STRM pass needs the completed STRM folder: when it cannot be read, that
        // pass waits an hour and the symlink pass goes on without it.
        let mut strm_root = None;
        if strm_due && !settings.imports.strm_dir.is_empty() {
            match dir_exists(&self.gates, &settings.imports.strm_dir).await {
                Ok(true) => strm_root = Some(settings.imports.strm_dir.clone()),
                Ok(false) => {}
                Err(_) => {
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

        let matcher = AltmountMatcher::new(
            known_mounts,
            strm_cfg.map_or_else(Vec::new, |s| s.key_hashes),
            legacy_map,
            paths_due,
            strm_due,
        );

        let paths_resumed = !paths_state.positions.is_empty();
        let strm_resumed = !strm_state.positions.is_empty();

        let mut roots: Vec<(String, bool)> = Vec::new(); // (path, is_strm_dir)
        let mut absent = false;
        for dir in &settings.imports.library_dirs {
            match dir_exists(&self.gates, &dir.path).await {
                Ok(true) => roots.push((dir.path.clone(), false)),
                Ok(false) => absent = true,
                Err(_) => {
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
                                    "deferring altmount symlink rewrites until the mount is up"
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
                                warn!(reason = %error, "could not read item during altmount symlink sweep");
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
                                put(&root_fd, &at, &want, owner, modes)?;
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
                                warn!(path = %path.display(), %reason, "could not rewrite altmount symlink");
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
                            reason = "ambiguous altmount STRM path matches multiple items",
                            "leaving ambiguous altmount STRM file untouched"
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
                                    "cannot rewrite altmount STRM files until a public URL is configured"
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
                                warn!(reason = %error, "could not read item during altmount STRM sweep");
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
                                warn!(path = %path.display(), %reason, "could not rewrite altmount STRM file");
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
                    label: "altmount legacy symlinks",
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
                    label: "altmount STRM links",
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
            ALTMOUNT_PATHS_SWEEP_KEY,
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
            ALTMOUNT_STRM_SWEEP_KEY,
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
                ALTMOUNT_PATHS_SWEEP_KEY,
                paths_state,
                &self.altmount_paths_sweep,
                woken,
                kind,
            )
            .await;
        }
        if strm_due && self.altmount_strm_accepted() {
            self.persist_altmount_sweep(
                ALTMOUNT_STRM_SWEEP_KEY,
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
            "could not look at every library folder, so altmount compatibility stays active"
        );
    } else if outcome.no_library_dirs {
        state.clean_ms = None;
    } else if let Some(reason) = outcome.unread_reason {
        state.clean_ms = None;
        warn!(
            what = outcome.label,
            files = outcome.unread,
            %reason,
            "could not read some library files, so altmount compatibility stays active"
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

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
    use crate::upgrade::ALTMOUNT_STRM_VERSION;

    /// What altmount stores and puts in a STRM URL for an API key.
    fn download_key(api_key: &str) -> String {
        infinidysk_webdav::altmount_download_key_verifier(api_key)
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
        let at = Path::new("/lib/tv/a.mkv");
        assert_eq!(
            matcher.match_symlink(at, "/mnt/old/complete/a.mkv"),
            Some(item)
        );
        assert_eq!(
            matcher.match_symlink(at, "/mnt/new/complete/a.mkv"),
            Some(item)
        );
        assert_eq!(matcher.match_symlink(at, "/mnt/old/.ids/a/b.mkv"), None);
        assert_eq!(matcher.match_symlink(at, "/mnt/old/complete/b.mkv"), None);
        // Nothing matches while the mode is off.
        let off = AltmountMatcher::new(
            vec!["/mnt/old".to_owned()],
            Vec::new(),
            HashMap::from([("complete/a.mkv".to_owned(), item)]),
            false,
            false,
        );
        assert_eq!(off.match_symlink(at, "/mnt/old/complete/a.mkv"), None);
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
                db: db.clone(),
                vfs: Arc::clone(&vfs),
                handoff,
                dav,
                config,
                discovery,
                mount_dir: mount_text,
                busy: Box::new(|| false),
            })
            .await;
            Self {
                tmp,
                db,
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

    #[tokio::test]
    async fn sweep_rewrites_symlinks_and_strms_and_leaves_the_rest_alone() {
        let key = download_key("test-altmount-api-key");
        let stored = verifier(&key);
        let h = Harness::new(
            "http://infinidysk.local:3000",
            Some(Arc::new(AtomicU64::new(0))),
            Some(infinidysk_webdav::AltmountStrm {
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
        assert!(h.library.altmount_paths_view().await.is_none());
        assert!(h.library.altmount_strm_view().await.is_none());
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
}
