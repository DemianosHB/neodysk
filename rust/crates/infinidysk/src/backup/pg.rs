//! PostgreSQL backups: a plain `pg_dump` file plus a copy of the `repairs/` folder as a
//! matched pair, and the boot-time restore that loads a dump back into the database.
//!
//! A dump alone cannot recover repair bytes, so every dump is published together with a
//! `<name>.repairs/` directory holding the config folder's `repairs/` tree; the manifest
//! records both checksums. Restore and undo are staged as `<config dir>/pg-restore.json`
//! and applied before the database opens: the current database is dumped to an undo copy
//! first, then the schema is dropped and the dump loaded with `psql --single-transaction`,
//! and the `repairs/` folder is swapped back.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use infinidysk_db::now_ms;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use super::boot::Unresolved;
use super::files::{self, Backend, Entry, Kind, Manifest, Part};
use super::{BackupReport, Backups, LastRestore, boot};
use crate::app::Boot;
use crate::maintenance::Stop;

pub(super) const PG_DUMP: &str = "pg_dump";
pub(super) const PSQL: &str = "psql";
/// Shown when the image has no `pg_dump`; the next step is in the text.
pub const MISSING_PG_DUMP: &str = "pg_dump is not on PATH in this image. The official image ships postgresql-client; install it, or set maintenance.backup.postgres to off and follow the manual pg_dump steps in the wiki's Updates and backups page.";
pub const MISSING_PSQL: &str = "psql is not on PATH in this image. The official image ships postgresql-client; install it to restore a backup. Nothing was changed.";
const DUMP_INCOMPLETE: &str =
    "The dump has no completion footer; it is cut off or not a pg_dump file.";
const REPAIRS_MISSING: &str = "The repairs folder beside this dump is missing. Copy the matching .repairs folder back next to the dump, or delete the pair.";
const REPAIRS_CHANGED: &str = "The repairs folder beside this dump changed since the backup (checksum differs). Copy the matching .repairs folder back, or delete the pair.";
pub(super) const NOT_A_PG_BACKUP: &str =
    "This backup holds a SQLite database file; on PostgreSQL only a dump backup can be restored.";
pub(super) const NOT_PG_LIVE: &str =
    "This backup is a PostgreSQL dump; it can only be restored while the database is PostgreSQL.";

const INTENT_FILE: &str = "pg-restore.json";
const UNDO_DUMP: &str = "pg-undo.sql";
const UNDO_REPAIRS: &str = "pg-undo.repairs";
/// The decrypted dump of an encrypted backup, staged for the restart and deleted after it.
const STAGED_DUMP: &str = "pg-restore.sql";
const FORMAT: u32 = 1;

/// The intent file `<config dir>/pg-restore.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PgIntent {
    format: u32,
    attempt: Uuid,
    action: boot::Action,
    phase: Phase,
    /// The backup name, for a restore.
    backup: Option<String>,
    backup_created_ms: Option<i64>,
    /// The resolved backup folder, read at request time: the live database may be gone by
    /// the time the restore runs.
    dir: String,
    /// Why the restore was refused or rolled back.
    failed: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Phase {
    Requested,
    UndoSaved,
    Restored,
    Refused,
    RolledBack,
}

/// A PostgreSQL restore or undo being applied; `finish` records it after the open.
pub(crate) struct PgPending {
    intent: PgIntent,
}

impl PgPending {
    /// A restored database that must roll back when it does not open.
    pub(crate) fn restored(&self) -> bool {
        self.intent.phase == Phase::Restored
    }
}

fn postgres_url(url: &str) -> bool {
    url.starts_with("postgres:") || url.starts_with("postgresql:")
}

fn intent_path(boot: &Boot) -> PathBuf {
    boot.config_dir.join(INTENT_FILE)
}

/// Whether a PostgreSQL restore or undo request is waiting in `config_dir`.
pub(super) fn intent_pending(config_dir: &Path) -> bool {
    config_dir.join(INTENT_FILE).exists()
}

fn undo_dump(boot: &Boot) -> PathBuf {
    boot.config_dir.join(UNDO_DUMP)
}

fn staged_dump(boot: &Boot) -> PathBuf {
    boot.config_dir.join(STAGED_DUMP)
}

fn undo_repairs(boot: &Boot) -> PathBuf {
    boot.config_dir.join(UNDO_REPAIRS)
}

fn repairs_dir(boot: &Boot) -> PathBuf {
    boot.config_dir.join("repairs")
}

/// Finds `tool` on `paths` (the `PATH` value); `None` when it is not there.
fn find_tool_in(paths: &std::ffi::OsStr, tool: &str) -> Option<PathBuf> {
    std::env::split_paths(paths).find_map(|dir| {
        let candidate = dir.join(tool);
        (candidate.is_file() && is_executable(&candidate)).then_some(candidate)
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    path.metadata()
        .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

/// Runs `work` on the blocking pool; the join error is already an `io::Error`.
async fn blk<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work).await?
}

fn find_tool(tool: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| find_tool_in(&paths, tool))
}

/// Removes the credentials a connection URL carries from a child process's stderr.
fn redact(url: &str, text: &str) -> String {
    let without_password = match url.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('@') {
            Some((authority, tail)) => match authority.rsplit_once(':') {
                Some((user, _)) => format!("{scheme}://{user}:***@{tail}"),
                None => url.to_owned(),
            },
            None => url.to_owned(),
        },
        None => url.to_owned(),
    };
    text.replace(url, &without_password)
}

/// Runs `pg_dump` into a new part file at `out`. On success the caller owns the `Part`.
async fn dump(
    tool: &Path,
    url: &str,
    out: &Path,
    cancel: &CancellationToken,
) -> Result<(Part, u64), Stop> {
    let (part, std_file) = Part::create(out.to_owned())
        .map_err(|e| Stop::Reason(format!("Could not create the backup file: {e}")))?;
    let mut file = tokio::fs::File::from_std(std_file);
    let mut child = Command::new(tool)
        .arg("--format=plain")
        .arg("--no-owner")
        .arg("--no-privileges")
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Stop::Reason(format!("Could not start pg_dump: {e}")))?;
    let mut stdout = child.stdout.take().expect("stdout was piped");
    let mut stderr = child.stderr.take().expect("stderr was piped");
    let copy = tokio::spawn(async move {
        let mut written = 0u64;
        let mut buf = vec![0u8; files::CHUNK];
        loop {
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).await?;
            written += n as u64;
        }
        file.sync_all().await?;
        Ok::<u64, io::Error>(written)
    });
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });
    let waited = tokio::select! {
        status = child.wait() => status,
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err(Stop::Cancelled);
        }
    };
    let written = copy
        .await
        .map_err(|e| Stop::Reason(format!("Could not write the dump: {e}")))?
        .map_err(|e| Stop::Reason(format!("Could not write the dump: {e}")))?;
    let stderr = errors.await.unwrap_or_default();
    match waited {
        Ok(status) if status.success() => Ok((part, written)),
        Ok(status) => Err(Stop::Reason(format!(
            "pg_dump failed ({status}): {}",
            redact(url, &stderr)
        ))),
        Err(e) => Err(Stop::Reason(format!("Could not wait for pg_dump: {e}"))),
    }
}

/// Runs one `psql` invocation; `Err` is for people and carries no credentials.
async fn psql(
    tool: &Path,
    args: &[&str],
    url: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let mut child = Command::new(tool)
        .args(args)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Could not start psql: {e}"))?;
    let mut stderr = child.stderr.take().expect("stderr was piped");
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });
    let waited = tokio::select! {
        status = child.wait() => status,
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err("Cancelled".to_owned());
        }
    };
    let stderr = errors.await.unwrap_or_default();
    let name = tool
        .file_name()
        .map_or_else(|| "psql".to_owned(), |n| n.to_string_lossy().into_owned());
    match waited {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "{name} failed ({status}): {}",
            redact(url, &stderr)
        )),
        Err(e) => Err(format!("Could not wait for {name}: {e}")),
    }
}

/// Terminates other connections to the database, drops the public schema and loads `dump`
/// in one transaction.
async fn load_dump(
    psql_tool: &Path,
    url: &str,
    dump_file: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    psql(
        psql_tool,
        &[
            "--quiet",
            "--set",
            "ON_ERROR_STOP=1",
            "--command",
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid(); \
             DROP SCHEMA public CASCADE; CREATE SCHEMA public;",
        ],
        url,
        cancel,
    )
    .await?;
    let file = dump_file.display().to_string();
    psql(
        psql_tool,
        &[
            "--quiet",
            "--single-transaction",
            "--set",
            "ON_ERROR_STOP=1",
            "--file",
            &file,
        ],
        url,
        cancel,
    )
    .await
}

/// Swaps `src` (the backup's or undo's repairs copy) in as the live `repairs/` folder.
fn swap_repairs(src: &Path, live: &Path) -> io::Result<()> {
    let aside = live.with_extension("repairs-aside");
    if live.exists() {
        fs::rename(live, &aside)?;
    }
    let result = (|| {
        if src.exists() {
            files::copy_dir(src, live)?;
        } else {
            fs::create_dir(live)?;
        }
        Ok(())
    })();
    if result.is_ok() {
        if aside.exists() {
            let _ = fs::remove_dir_all(&aside);
        }
    } else if aside.exists() && !live.exists() {
        let _ = fs::rename(&aside, live);
    }
    result
}

/// Writes, checks, hashes and keeps one PostgreSQL backup (dump plus repairs pair), then
/// prunes.
impl Backups {
    pub(super) async fn create_pg(
        &self,
        kind: Kind,
        cancel: &CancellationToken,
    ) -> Result<BackupReport, Stop> {
        let started = Instant::now();
        let tracker = &self.parts.tracker;
        tracker.step("Checking free space", None);
        let tool = find_tool(PG_DUMP).ok_or_else(|| Stop::Reason(MISSING_PG_DUMP.to_owned()))?;
        let dir = self.dir().await.map_err(Stop::Reason)?;
        let url = self.parts.db.url().to_owned();
        let database_bytes = self
            .parts
            .db
            .database_size_bytes()
            .await
            .map_err(Stop::from)?;
        let repairs = self.parts.config_dir.join("repairs");
        let repairs_bytes = blk(move || Ok::<u64, io::Error>(files::dir_bytes(&repairs)))
            .await
            .map_err(|e| Stop::Reason(format!("Could not read the repair folder: {e}")))?;
        let estimate = database_bytes.saturating_add(repairs_bytes);
        files::room(
            infinidysk_stream::free_space(&dir),
            estimate,
            "The backup folder",
            "Delete old backups or lower Copies to keep.",
        )
        .map_err(Stop::Reason)?;
        let name = files::new_name(&dir, kind, Backend::Postgres);
        let stem = name.strip_suffix(".sql").unwrap_or(&name);
        let (part, size) = {
            let out = dir.join(format!(".{name}.part"));
            tracker.step("Dumping the database", Some(estimate));
            dump(&tool, &url, &out, cancel).await?
        };
        let complete = blk({
            let path = part.path().to_owned();
            move || files::pg_dump_complete(&path)
        })
        .await
        .map_err(|e| Stop::Reason(format!("Could not read the new dump: {e}")))?;
        if !complete {
            return Err(Stop::Reason(format!(
                "{DUMP_INCOMPLETE} pg_dump reported success, so the dump is damaged; not kept."
            )));
        }
        tracker.step("Copying the repair files", Some(repairs_bytes));
        let repairs_part = dir.join(format!(".{stem}.repairs.part"));
        let (repairs_sha, repairs_size) = blk({
            let (src, dst) = (self.parts.config_dir.join("repairs"), repairs_part.clone());
            move || {
                if src.exists() {
                    files::copy_dir(&src, &dst)?;
                } else {
                    fs::create_dir(&dst)?;
                }
                files::dir_hash(&dst)
            }
        })
        .await
        .map_err(|e| Stop::Reason(format!("Could not copy the repair files: {e}")))?;
        // The dump holds provider logins and API keys. The repairs folder holds repair bytes
        // of media files, not secrets, so only the dump is encrypted.
        let passphrase = self.settings().await.maintenance.backup.passphrase.0;
        let encrypted = !passphrase.is_empty();
        let (part, name, size) = if encrypted {
            tracker.step("Encrypting the dump", Some(size));
            let encrypted_name = format!("{name}{}", super::crypt::SUFFIX);
            let encrypted_part = dir.join(format!(".{encrypted_name}.part"));
            let written = {
                let (src, dst, cancel) = (
                    part.path().to_owned(),
                    encrypted_part.clone(),
                    cancel.clone(),
                );
                blk(move || {
                    files::remove(&dst)?;
                    super::crypt::encrypt(&src, &dst, &passphrase, None, &cancel)
                        .map_err(super::crypt::into_io)
                })
                .await
            };
            let written = match written {
                Ok(written) => written,
                Err(_) if cancel.is_cancelled() => return Err(Stop::Cancelled),
                Err(e) => return Err(Stop::Reason(format!("{e}"))),
            };
            drop(part);
            (Part::adopt(encrypted_part), encrypted_name, written)
        } else {
            (part, name, size)
        };
        tracker.step("Computing the checksum", Some(size));
        let sha256 = match self.hash(part.path(), cancel).await {
            Ok(sha) => sha,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(Stop::Cancelled),
            Err(e) => return Err(Stop::Reason(format!("Could not read the new dump: {e}"))),
        };
        let created_ms = now_ms();
        let manifest = Manifest {
            format: files::MANIFEST_FORMAT,
            kind,
            backend: Backend::Postgres,
            created_ms,
            app_version: Some(crate::update::VERSION.to_owned()),
            size_bytes: Some(size),
            sha256: Some(sha256),
            repairs_sha256: Some(files::hex(&repairs_sha)),
            repairs_bytes: Some(repairs_size),
            encrypted,
            verified_ms: Some(created_ms),
            ..Manifest::default()
        };
        files::publish_pg(&self.manifests, &dir, part, repairs_part, &name, &manifest)
            .await
            .map_err(|e| Stop::Reason(format!("Could not save the backup: {e}")))?;
        files::own(&dir.join(&name), self.parts.owner);
        files::own(&files::manifest_path(&dir, &name), self.parts.owner);
        files::own(&files::repairs_path(&dir, &name), self.parts.owner);
        self.newest_ms.fetch_max(created_ms, Ordering::Relaxed);
        tracker.step("Removing old backups", None);
        let keep = self.settings().await.maintenance.backup.keep;
        let (pruned, pruned_bytes) = files::prune(&self.manifests, &dir, keep.into(), &name)
            .await
            .map_err(|e| {
                Stop::Reason(format!(
                    "The backup {name} was saved, but old backups could not be removed: {e}"
                ))
            })?;
        Ok(BackupReport {
            name,
            size_bytes: size,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            pruned,
            pruned_bytes,
        })
    }

    /// Compares a dump with its saved checksums and the repairs pair beside it.
    pub(super) async fn verify_pg(
        &self,
        dir: &Path,
        entry: &Entry,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let dir = dir.to_owned();
        let entry = entry.clone();
        let name = entry.name.clone();
        if entry.backend() != Backend::Postgres {
            return Err(NOT_A_PG_BACKUP.to_owned());
        }
        self.parts
            .tracker
            .step("Computing the checksum", Some(entry.size_bytes));
        let sha256 = match self.hash(&entry.path, cancel).await {
            Ok(sha) => sha,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err("Cancelled".to_owned()),
            Err(e) => return Err(format!("Could not read the backup: {e}")),
        };
        let saved = entry.manifest.as_ref().and_then(|m| m.sha256.clone());
        let mut error = if saved.is_some_and(|s| s != sha256) {
            Some(super::CHANGED.to_owned())
        } else {
            None
        };
        let repairs = files::repairs_path(&dir, &name);
        let repairs_hashed = {
            let repairs = repairs.clone();
            blk(move || {
                if repairs.is_dir() {
                    files::dir_hash(&repairs)
                } else {
                    Err(io::ErrorKind::NotFound.into())
                }
            })
            .await
        };
        let saved_repairs = entry
            .manifest
            .as_ref()
            .and_then(|m| m.repairs_sha256.clone());
        match (&error, &repairs_hashed, &saved_repairs) {
            (None, Ok((sha, _)), Some(saved)) if files::hex(sha) != *saved => {
                error = Some(REPAIRS_CHANGED.to_owned());
            }
            (None, Err(_), _) => {
                error = Some(REPAIRS_MISSING.to_owned());
            }
            _ => {}
        }
        if error.is_none() {
            let checked = if entry.encrypted() {
                self.check_encrypted_dump(&entry, cancel).await
            } else {
                dump_looks_complete(entry.path.clone()).await
            };
            match checked {
                Ok(true) => {}
                Ok(false) => error = Some(DUMP_INCOMPLETE.to_owned()),
                // A cancel is not a verdict on the backup; leave its manifest alone.
                Err(reason) if reason == "Cancelled" => return Err(reason),
                Err(reason) => error = Some(reason),
            }
        }
        let recorded = error.clone();
        files::update_manifest(&self.manifests, &dir, &name, move |m| {
            m.verified_ms = Some(now_ms());
            m.verify_error.clone_from(&recorded);
            if m.sha256.is_none() {
                m.sha256 = Some(sha256);
            }
        })
        .await
        .map_err(|e| format!("Could not save the result: {e}"))?;
        error.map_or(Ok(()), Err)
    }
}

/// Whether the file starts like a `pg_dump` and ends with its completion footer.
async fn dump_looks_complete(path: PathBuf) -> Result<bool, String> {
    blk(move || {
        use std::io::Read as _;
        let mut head = [0u8; 100];
        let mut file = std::fs::File::open(&path)?;
        let n = file.read(&mut head)?;
        Ok(files::is_pg_dump(&head[..n]) && files::pg_dump_complete(&path)?)
    })
    .await
    .map_err(|e| format!("Could not read the backup: {e}"))
}

impl Backups {
    /// Decrypts an encrypted dump with the saved passphrase to a scratch file, checks it and
    /// deletes the scratch file again.
    async fn check_encrypted_dump(
        &self,
        entry: &Entry,
        cancel: &CancellationToken,
    ) -> Result<bool, String> {
        let passphrase = self.settings().await.maintenance.backup.passphrase.0;
        if passphrase.is_empty() {
            return Err(super::crypt::Error::NeedPassphrase.to_string());
        }
        // A private folder in the config folder: the backup folder may be a NAS share.
        let scratch = self
            .scratch_path(entry)
            .map_err(|e| format!("Could not prepare a private scratch folder: {e}"))?;
        let decrypted = blk({
            let (src, dst, cancel) = (entry.path.clone(), scratch.clone(), cancel.clone());
            move || {
                files::remove(&dst)?;
                super::crypt::decrypt(&src, &dst, &passphrase, &cancel)
                    .map_err(super::crypt::into_io)
            }
        })
        .await;
        let result = match decrypted {
            Ok(_) => dump_looks_complete(scratch.clone()).await,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Err("Cancelled".to_owned()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = blk(move || files::remove(&scratch)).await {
            warn!(reason = %e, "could not remove the decrypted scratch file");
        }
        result
    }
}

/// Reads the pending PostgreSQL restore; when the database is PostgreSQL, applies it
/// before the database opens.
pub(crate) async fn apply_pending(boot: &Boot) -> Result<Option<PgPending>, Unresolved> {
    let path = intent_path(boot);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // No restore is pending, so a decrypted dump left behind (a crash between staging
            // and the restart, or a failed clean-up) is plaintext with no use; it holds logins.
            let staged = staged_dump(boot);
            if let Err(e) = files::remove(&staged) {
                warn!(reason = %e, "could not remove a leftover decrypted dump");
            }
            return Ok(None);
        }
        Err(e) => {
            return Err(Unresolved(format!(
                "Could not read the PostgreSQL restore request {}: {e}",
                path.display()
            )));
        }
    };
    if !postgres_url(&boot.database_url) {
        return Err(Unresolved(format!(
            "A PostgreSQL restore is waiting in {}, but INFINIDYSK_DATABASE_URL points at \
             SQLite. Point it at PostgreSQL to finish it, or delete {} to drop it.",
            boot.config_dir.display(),
            path.display()
        )));
    }
    let mut intent: PgIntent = serde_json::from_slice(&bytes).map_err(|e| {
        Unresolved(format!(
            "Could not read the PostgreSQL restore request {}: {e}",
            path.display()
        ))
    })?;
    if intent.format != FORMAT {
        return Err(Unresolved(format!(
            "The PostgreSQL restore request {} has unknown format {}",
            path.display(),
            intent.format
        )));
    }
    let undo_saved = match intent.phase {
        Phase::Requested => false,
        // A crash after the undo copy was saved resumes the load without saving it again.
        Phase::UndoSaved => true,
        Phase::Restored | Phase::Refused | Phase::RolledBack => {
            return Ok(Some(PgPending { intent }));
        }
    };
    apply(boot, &mut intent, undo_saved).await?;
    Ok(Some(PgPending { intent }))
}

fn write_phase(boot: &Boot, intent: &PgIntent) -> Result<(), Unresolved> {
    let path = intent_path(boot);
    let bytes = serde_json::to_vec_pretty(intent).map_err(|e| {
        Unresolved(format!(
            "Could not save the PostgreSQL restore request {}: {e}",
            path.display()
        ))
    })?;
    files::write_atomic(&path, &bytes, &mut files::Steps::default()).map_err(|e| {
        Unresolved(format!(
            "Could not save the PostgreSQL restore request {}: {e}",
            path.display()
        ))
    })
}

/// Runs the restore or undo of a `requested` intent. On a refused restore the current
/// database is untouched; on a failed load the undo copy is put back. `undo_saved` is set
/// when a previous start already saved the undo copy.
async fn apply(boot: &Boot, intent: &mut PgIntent, undo_saved: bool) -> Result<(), Unresolved> {
    let url = boot.database_url.clone();
    let cancel = CancellationToken::new();
    let dir = PathBuf::from(&intent.dir);
    let refuse = |intent: &mut PgIntent, reason: String| -> Result<(), Unresolved> {
        warn!(reason = %reason, "the PostgreSQL restore was refused; the database is unchanged");
        intent.phase = Phase::Refused;
        intent.failed = Some(reason);
        write_phase(boot, intent)
    };
    match intent.action {
        boot::Action::Restore => {
            let Some(name) = intent.backup.clone() else {
                return refuse(intent, "The restore request has no backup name.".to_owned());
            };
            let entry = match blk({
                let (dir, name) = (dir.clone(), name.clone());
                move || files::find(&dir, &name)
            })
            .await
            {
                Ok(entry) => entry,
                Err(e) => {
                    return refuse(
                        intent,
                        format!("The backup {name} is gone from {}: {e}.", dir.display()),
                    );
                }
            };
            if let Err(reason) = check_pair(&dir, &entry).await {
                return refuse(intent, reason);
            }
            let Some(pg_dump) = find_tool(PG_DUMP) else {
                return refuse(intent, MISSING_PG_DUMP.to_owned());
            };
            let Some(psql) = find_tool(PSQL) else {
                return refuse(intent, MISSING_PSQL.to_owned());
            };
            // The undo copy first: a failed load must be able to put the database back.
            if !undo_saved {
                if let Err(reason) = save_undo(boot, &url, &pg_dump, &cancel).await {
                    return refuse(
                        intent,
                        format!(
                            "Could not back up the current database before restoring: {reason} Nothing was changed."
                        ),
                    );
                }
                intent.phase = Phase::UndoSaved;
                write_phase(boot, intent)?;
            }
            // An encrypted dump was decrypted when the restore was requested; the restart
            // has no passphrase.
            let dump = if entry.encrypted() {
                staged_dump(boot)
            } else {
                entry.path.clone()
            };
            if !dump.is_file() {
                let reason = if entry.encrypted() {
                    "The decrypted dump is gone. Start the restore again."
                } else {
                    "The backup file is gone. Start the restore again."
                };
                return refuse(intent, reason.to_owned());
            }
            let repairs = files::repairs_path(&dir, &entry.name);
            match load_and_swap(boot, &url, &psql, &dump, &repairs, &cancel).await {
                Ok(()) => {
                    intent.phase = Phase::Restored;
                    write_phase(boot, intent)?;
                    info!(backup = %entry.name, "PostgreSQL restore applied");
                    Ok(())
                }
                Err(reason) => roll_back(boot, &url, &psql, &cancel, intent, reason).await,
            }
        }
        boot::Action::Undo => {
            let Some(psql) = find_tool(PSQL) else {
                return refuse(intent, MISSING_PSQL.to_owned());
            };
            let dump = undo_dump(boot);
            let repairs = undo_repairs(boot);
            if !dump.exists() {
                return refuse(intent, "There is no undo copy.".to_owned());
            }
            match load_and_swap(boot, &url, &psql, &dump, &repairs, &cancel).await {
                Ok(()) => {
                    intent.phase = Phase::Restored;
                    write_phase(boot, intent)?;
                    info!("PostgreSQL undo applied");
                    Ok(())
                }
                Err(reason) => roll_back(boot, &url, &psql, &cancel, intent, reason).await,
            }
        }
    }
}

/// Verifies the dump and its repairs pair against the manifest; `Err` is for people and
/// says what to do next.
async fn check_pair(dir: &Path, entry: &Entry) -> Result<(), String> {
    if entry.backend() != Backend::Postgres {
        return Err(NOT_A_PG_BACKUP.to_owned());
    }
    if entry.incomplete {
        return Err(DUMP_INCOMPLETE.to_owned());
    }
    let sha = {
        let path = entry.path.clone();
        let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let hashed = blk(move || files::hash(&path, &CancellationToken::new(), &progress))
            .await
            .map_err(|e| format!("Could not read the backup: {e}"))?;
        files::hex(&hashed)
    };
    if entry
        .manifest
        .as_ref()
        .and_then(|m| m.sha256.as_deref())
        .is_some_and(|saved| saved != sha)
    {
        return Err(super::CHANGED.to_owned());
    }
    let repairs = files::repairs_path(dir, &entry.name);
    let hashed = blk(move || {
        if repairs.is_dir() {
            files::dir_hash(&repairs)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    })
    .await
    .map_err(|e| format!("Could not read the repairs folder: {e}"));
    match (
        entry
            .manifest
            .as_ref()
            .and_then(|m| m.repairs_sha256.as_deref()),
        hashed,
    ) {
        (Some(saved), Ok((sha, _))) if files::hex(&sha) != saved => Err(REPAIRS_CHANGED.to_owned()),
        (_, Err(_)) => Err(REPAIRS_MISSING.to_owned()),
        _ => Ok(()),
    }
}

/// Dumps the current database and copies the live repairs aside as the undo copy.
async fn save_undo(
    boot: &Boot,
    url: &str,
    pg_dump: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let out = boot.config_dir.join(format!(".{UNDO_DUMP}.part"));
    let (part, _size) = dump(pg_dump, url, &out, cancel)
        .await
        .map_err(|stop| match stop {
            Stop::Reason(reason) => reason,
            _ => "pg_dump was cancelled".to_owned(),
        })?;
    let src = repairs_dir(boot);
    let repairs_part = boot.config_dir.join(format!(".{UNDO_REPAIRS}.part"));
    blk({
        let (src, dst) = (src, repairs_part.clone());
        move || {
            if src.exists() {
                files::copy_dir(&src, &dst)?;
            } else {
                fs::create_dir(&dst)?;
            }
            Ok::<_, io::Error>(())
        }
    })
    .await
    .map_err(|e| format!("Could not copy the repair folder: {e}"))?;
    let final_dump = undo_dump(boot);
    let final_repairs = undo_repairs(boot);
    let config_dir = boot.config_dir.clone();
    blk(move || {
        fs::rename(part.path(), &final_dump)?;
        let _ = part.keep();
        if final_repairs.exists() {
            fs::remove_dir_all(&final_repairs)?;
        }
        fs::rename(&repairs_part, &final_repairs)?;
        files::sync_dir(&config_dir)?;
        Ok::<_, io::Error>(())
    })
    .await
    .map_err(|e| format!("Could not save the undo copy: {e}"))
}

/// Drops the schema, loads `dump` and swaps `repairs` in as the live repair folder.
async fn load_and_swap(
    boot: &Boot,
    url: &str,
    psql: &Path,
    dump_file: &Path,
    repairs: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    load_dump(psql, url, dump_file, cancel).await?;
    let live = repairs_dir(boot);
    let repairs = repairs.to_owned();
    blk(move || swap_repairs(&repairs, &live))
        .await
        .map_err(|e| format!("Could not swap the repair folder: {e}"))
}

/// The load failed: put the undo copy back and record why.
async fn roll_back(
    boot: &Boot,
    url: &str,
    psql: &Path,
    cancel: &CancellationToken,
    intent: &mut PgIntent,
    reason: String,
) -> Result<(), Unresolved> {
    warn!(reason = %reason, "the PostgreSQL restore failed; putting the undo copy back");
    let undo = undo_dump(boot);
    let repairs = undo_repairs(boot);
    match load_and_swap(boot, url, psql, &undo, &repairs, cancel).await {
        Ok(()) => {
            intent.phase = Phase::RolledBack;
            intent.failed = Some(reason);
            write_phase(boot, intent)
        }
        Err(undo_reason) => Err(Unresolved(format!(
            "The PostgreSQL restore failed ({reason}), and the undo copy did not load either \
             ({undo_reason}). The database may be empty; load {} manually into it, or delete \
             {} to start over.",
            undo.display(),
            intent_path(boot).display()
        ))),
    }
}

/// Only from `restored`, after `Db::connect` failed: reloads the undo copy, then the next
/// start records the failure.
pub(crate) async fn begin_roll_back(
    boot: &Boot,
    pending: PgPending,
    reason: &str,
) -> Result<(), Unresolved> {
    let PgPending { mut intent } = pending;
    if intent.phase != Phase::Restored {
        return Err(Unresolved(
            "No applied PostgreSQL restore is waiting to roll back.".to_owned(),
        ));
    }
    let url = boot.database_url.clone();
    let cancel = CancellationToken::new();
    let psql = find_tool(PSQL).ok_or_else(|| {
        Unresolved(format!(
            "The restored database did not open ({reason}), and {MISSING_PSQL}"
        ))
    })?;
    let undo = undo_dump(boot);
    let repairs = undo_repairs(boot);
    match load_and_swap(boot, &url, &psql, &undo, &repairs, &cancel).await {
        Ok(()) => {
            intent.phase = Phase::RolledBack;
            intent.failed = Some(reason.to_owned());
            write_phase(boot, &intent)
        }
        Err(undo_reason) => Err(Unresolved(format!(
            "The restored database did not open ({reason}), and the undo copy did not load \
             either ({undo_reason}). Load {} manually, or delete {} to start over.",
            undo.display(),
            intent_path(boot).display()
        ))),
    }
}

/// After the database opened: records the outcome in `backup.last_restore` and deletes the
/// intent; a successful undo also drops the undo copy.
pub(crate) async fn finish(
    db: &infinidysk_db::Db,
    boot: &Boot,
    pending: Option<PgPending>,
) -> Result<(), Unresolved> {
    let Some(PgPending { intent }) = pending else {
        return Ok(());
    };
    let PgIntent {
        attempt,
        action,
        phase,
        backup,
        backup_created_ms,
        failed,
        ..
    } = intent;
    let fresh = || LastRestore {
        attempt,
        backup: backup.clone().unwrap_or_default(),
        backup_created_ms,
        at_ms: now_ms(),
        failed: None,
        undo_failed: None,
    };
    let last = match (action, phase) {
        (boot::Action::Restore, phase @ (Phase::Restored | Phase::Refused | Phase::RolledBack)) => {
            Some(LastRestore {
                failed: (phase != Phase::Restored).then_some(failed).flatten(),
                ..fresh()
            })
        }
        (boot::Action::Undo, Phase::Refused | Phase::RolledBack) => {
            let mut last = super::last_restore(db).await.unwrap_or_else(fresh);
            last.undo_failed = failed;
            Some(last)
        }
        (boot::Action::Undo, Phase::Restored) | (_, Phase::Requested | Phase::UndoSaved) => None,
    };
    if let Some(last) = last {
        let json = serde_json::to_string(&last).unwrap_or_default();
        if let Err(error) = db
            .write_config(&[(boot::LAST_RESTORE_KEY, &json)], &[])
            .await
        {
            warn!(reason = %error, "could not record the restore; trying again at the next start");
        }
    } else if action == boot::Action::Undo && phase == Phase::Restored {
        if let Err(error) = db.write_config(&[], &[boot::LAST_RESTORE_KEY]).await {
            warn!(reason = %error, "could not clear the restore notice");
        }
        let dump = undo_dump(boot);
        let repairs = undo_repairs(boot);
        let _ = blk(move || {
            files::remove(&dump)?;
            if repairs.exists() {
                fs::remove_dir_all(&repairs)?;
            }
            Ok::<_, io::Error>(())
        })
        .await;
    }
    let path = intent_path(boot);
    let shown = path.display().to_string();
    let config_dir = boot.config_dir.clone();
    let staged = staged_dump(boot);
    blk(move || {
        // The intent goes first so a failure below can never make the restore run again. The
        // decrypted dump holds provider logins and API keys; if it cannot be removed now, the
        // next start removes it (see `apply_pending`), so this must not stop the app.
        files::remove(&path)?;
        if let Err(e) = files::remove(&staged) {
            warn!(reason = %e, "could not remove the decrypted dump; it is removed at the next start");
        }
        files::sync_dir(&config_dir)
    })
    .await
    .map_err(|e| {
        Unresolved(format!(
            "Could not clean up after the PostgreSQL restore ({shown}): {e}"
        ))
    })?;
    Ok(())
}

/// The undo copy's size for the panel: dump plus repairs tree.
pub(super) fn undo_size(config_dir: &Path) -> Option<u64> {
    let dump = config_dir.join(UNDO_DUMP);
    if !dump.exists() || config_dir.join(INTENT_FILE).exists() {
        return None;
    }
    let mut size = fs::metadata(&dump).ok()?.len();
    size = size.saturating_add(files::dir_bytes(&config_dir.join(UNDO_REPAIRS)));
    Some(size)
}

/// Writes the restore or undo request; called from the API with the resolved backup dir.
pub(super) async fn stage(
    backups: &Backups,
    dir: &Path,
    entry: Option<Entry>,
    action: boot::Action,
    attempt: Uuid,
    passphrase: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if backups.parts.live.is_some() {
        return Err(NOT_PG_LIVE.to_owned());
    }
    if let Some(entry) = &entry {
        if entry.backend() != Backend::Postgres {
            return Err(NOT_A_PG_BACKUP.to_owned());
        }
        if entry.incomplete {
            return Err("This backup is incomplete.".to_owned());
        }
        check_pair(dir, entry).await?;
    }
    if find_tool(PG_DUMP).is_none() {
        return Err(MISSING_PG_DUMP.to_owned());
    }
    if find_tool(PSQL).is_none() {
        return Err(MISSING_PSQL.to_owned());
    }
    if let Some(entry) = entry.as_ref().filter(|e| e.encrypted()) {
        stage_decrypted(backups, entry, passphrase, cancel).await?;
    }
    let (backup, backup_created_ms) = match &entry {
        Some(e) => (Some(e.name.clone()), Some(e.created_ms())),
        None => (None, None),
    };
    let intent = PgIntent {
        format: FORMAT,
        attempt,
        action,
        phase: Phase::Requested,
        backup,
        backup_created_ms,
        dir: dir.display().to_string(),
        failed: None,
    };
    let boot_dir = backups.parts.config_dir.clone();
    let path = boot_dir.join(INTENT_FILE);
    let bytes = serde_json::to_vec_pretty(&intent).map_err(|e| format!("{e}"))?;
    let written = blk(move || {
        files::write_atomic(&path, &bytes, &mut files::Steps::default()).map_err(io::Error::from)
    })
    .await;
    if let Err(e) = written {
        let staged = boot_dir.join(STAGED_DUMP);
        if let Err(e) = blk(move || files::remove(&staged)).await {
            warn!(reason = %e, "could not remove the decrypted dump after a failed save");
        }
        return Err(format!("Could not save the restore request: {e}"));
    }
    Ok(())
}

/// Decrypts the dump of an encrypted backup to `<config dir>/pg-restore.sql` and checks that
/// it is a whole dump, so a wrong passphrase fails now and not after the restart.
async fn stage_decrypted(
    backups: &Backups,
    entry: &Entry,
    passphrase: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let passphrase = match passphrase {
        Some(pass) if !pass.is_empty() => pass.to_owned(),
        _ => backups.settings().await.maintenance.backup.passphrase.0,
    };
    if passphrase.is_empty() {
        return Err(super::crypt::Error::NeedPassphrase.to_string());
    }
    let staged = backups.parts.config_dir.join(STAGED_DUMP);
    backups
        .parts
        .tracker
        .step("Restoring: decrypting the dump", Some(entry.size_bytes));
    let decrypted = blk({
        let (src, dst, cancel) = (entry.path.clone(), staged.clone(), cancel.clone());
        move || {
            files::remove(&dst)?;
            super::crypt::decrypt(&src, &dst, &passphrase, &cancel).map_err(super::crypt::into_io)
        }
    })
    .await;
    let outcome = match decrypted {
        Ok(_) => match dump_looks_complete(staged.clone()).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(DUMP_INCOMPLETE.to_owned()),
            Err(reason) => Err(reason),
        },
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Err("Cancelled".to_owned()),
        Err(e) => Err(e.to_string()),
    };
    if outcome.is_err()
        && let Err(e) = blk(move || files::remove(&staged)).await
    {
        warn!(reason = %e, "could not remove the decrypted dump after a failed check");
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_encrypted_dump_is_checked_after_decrypting_and_a_cut_one_is_not() {
        let dir = std::env::temp_dir().join(format!("infinidysk-pgcrypt-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let whole = "-- PostgreSQL database dump\nCREATE TABLE a ();\n-- PostgreSQL database dump complete\n";
        for (text, expected) in [
            (whole, true),
            ("-- PostgreSQL database dump\nCREATE TABLE a", false),
        ] {
            let (plain, sealed, opened) =
                (dir.join("d.sql"), dir.join("d.sql.age"), dir.join("o.sql"));
            for old in [&sealed, &opened] {
                let _ = fs::remove_file(old);
            }
            fs::write(&plain, text).unwrap();
            super::super::crypt::encrypt(
                &plain,
                &sealed,
                "correct horse",
                None,
                &CancellationToken::new(),
            )
            .unwrap();
            assert!(
                !fs::read(&sealed)
                    .unwrap()
                    .windows(6)
                    .any(|w| w == b"CREATE"),
                "the sealed dump is not readable"
            );
            super::super::crypt::decrypt(
                &sealed,
                &opened,
                "correct horse",
                &CancellationToken::new(),
            )
            .unwrap();
            assert_eq!(dump_looks_complete(opened.clone()).await, Ok(expected));
            assert!(
                super::super::crypt::decrypt(
                    &sealed,
                    &dir.join("w.sql"),
                    "wrong",
                    &CancellationToken::new()
                )
                .is_err()
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tool_lookup_uses_the_given_path_only() {
        let dir = std::env::temp_dir().join(format!("infinidysk-pg-tool-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("pg_dump");
        fs::write(&tool, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let paths =
            std::env::join_paths([dir.as_os_str(), std::ffi::OsStr::new("/nonexistent")]).unwrap();
        assert_eq!(
            find_tool_in(&paths, "pg_dump").as_deref(),
            Some(tool.as_path())
        );
        assert!(find_tool_in(&paths, "psql").is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn credentials_are_redacted_from_tool_output() {
        let url = "postgres://alice:s3cret@db.internal:5432/ids?sslmode=require";
        let out = format!("pg_dump: error: connection to {url} failed: no route");
        let clean = redact(url, &out);
        assert!(!clean.contains("s3cret"), "{clean}");
        assert!(clean.contains("alice"), "{clean}");
    }

    #[tokio::test]
    async fn a_missing_pg_dump_is_one_clear_reason() {
        let dir = std::env::temp_dir().join(format!("infinidysk-pg-dump-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cancel = CancellationToken::new();
        let out = dir.join(".x.sql.part");
        let result = dump(
            Path::new("/nonexistent/pg_dump"),
            "postgres://u:p@localhost/db",
            &out,
            &cancel,
        )
        .await;
        match result {
            Err(Stop::Reason(reason)) => {
                assert!(reason.contains("pg_dump"), "{reason}");
            }
            other => panic!(
                "expected a reason, got {}",
                matches!(other, Err(Stop::Cancelled))
            ),
        }
        assert!(!out.exists(), "the part file is cleaned up");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pg_intent_on_sqlite_boot_is_refused() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-pg-intent-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let intent = PgIntent {
            format: FORMAT,
            attempt: Uuid::new_v4(),
            action: boot::Action::Restore,
            phase: Phase::Requested,
            backup: Some("b.sql".to_owned()),
            backup_created_ms: Some(1),
            dir: dir.display().to_string(),
            failed: None,
        };
        fs::write(
            dir.join(INTENT_FILE),
            serde_json::to_vec_pretty(&intent).unwrap(),
        )
        .unwrap();
        let boot = Boot {
            listen: "127.0.0.1:3000".parse().unwrap(),
            database_url: format!("sqlite:{}", dir.join("live.sqlite").display()),
            database_source: crate::database::Source::Env,
            uid: 0,
            gid: 0,
            trace_minutes: 0,
            metrics_path: dir.join("metrics.sqlite"),
            log_dir: dir.join("logs"),
            home: dir.clone(),
            config_dir: dir.clone(),
            ffprobe: "ffprobe".to_owned(),
            api_docs: false,
            arr_timing: crate::arr::Timing::default(),
        };
        let result = futures_executor_block_on(apply_pending(&boot));
        match result {
            Err(Unresolved(message)) => assert!(message.contains("SQLite"), "{message}"),
            other => panic!("expected unresolved, got ok={}", other.is_ok()),
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_decrypted_dump_without_a_pending_restore_is_removed_at_start() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-pg-stale-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(STAGED_DUMP), b"select 1;").unwrap();
        let boot = Boot {
            listen: "127.0.0.1:3000".parse().unwrap(),
            database_url: format!("sqlite:{}", dir.join("live.sqlite").display()),
            database_source: crate::database::Source::Env,
            uid: 0,
            gid: 0,
            trace_minutes: 0,
            metrics_path: dir.join("metrics.sqlite"),
            log_dir: dir.join("logs"),
            home: dir.clone(),
            config_dir: dir.clone(),
            ffprobe: "ffprobe".to_owned(),
            api_docs: false,
            arr_timing: crate::arr::Timing::default(),
        };
        let result = futures_executor_block_on(apply_pending(&boot));
        assert!(matches!(result, Ok(None)));
        assert!(
            !dir.join(STAGED_DUMP).exists(),
            "the plaintext dump is gone"
        );
        // A second start with nothing left over is fine too.
        assert!(matches!(
            futures_executor_block_on(apply_pending(&boot)),
            Ok(None)
        ));
        fs::remove_dir_all(dir).unwrap();
    }

    fn futures_executor_block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }
}
