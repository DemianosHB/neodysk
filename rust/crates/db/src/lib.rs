//! SQLite and PostgreSQL storage behind one API.
//!
//! Queries are runtime-checked strings written in the SQL both backends accept (`$N`
//! placeholders, `ON CONFLICT`, recursive CTEs), so each lives once and runs on the
//! native driver of either backend. The exception is PostgreSQL row locking (`FOR UPDATE`),
//! which SQLite lacks and does not need with its single writer; it runs behind a backend check.

use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use infinidysk_core::{BlobId, ItemId, ItemKind, JobId, name::fold};
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, broadcast};
use uuid::Uuid;

mod backup;
mod fold;
pub mod hits;
pub mod legacy_repairs;
pub mod metrics;
pub mod notifications;
pub mod play;
pub mod repair;
pub mod repair_jobs;
pub mod replacements;
pub mod resolution;
pub mod transfer;
pub mod warden;
pub mod watchdog;
pub mod watchtower;

pub use backup::{FileCheck, check_file, latest_sqlite_schema};

/// The SQLite migrations; [`check_file`] compares a backup's history with them.
static SQLITE_MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations/sqlite");

/// Buffered change notices per subscriber before it lags.
const CHANGES: usize = 256;
/// Buffered listing changes per subscriber before it lags.
const LISTING_EVENTS: usize = 32;
/// Items one [`ListingChange::Items`] names; more become [`ListingChange::Tree`].
const LISTING_ITEMS: usize = 64;
/// Files per health state; `items_health_summary` covers it.
const HEALTH_SUMMARY: &str = "SELECT health_state, CAST(COUNT(*) AS BIGINT) FROM items \
                              WHERE kind <> $1 AND meta_blob IS NOT NULL GROUP BY health_state";
/// Searches we may ask an Arr to run for one piece of media per [`SEARCH_WINDOW_MS`],
/// shared by health repair and queue management.
pub const SEARCH_LIMIT: i64 = 3;
pub const SEARCH_WINDOW_MS: i64 = 30 * 60 * 1000;
/// How long a SQLite write waits for another connection's lock before it fails.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

/// A SQLite file's size and how much of it is unused pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqliteStats {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub free_bytes: u64,
}

/// Refreshes the query planner statistics of tables that changed enough to need it.
async fn sqlite_optimize(pool: &SqlitePool) -> Result<(), Error> {
    sqlx::query("PRAGMA optimize=0x10002").execute(pool).await?;
    Ok(())
}

async fn sqlite_stats(pool: &SqlitePool) -> Result<SqliteStats, Error> {
    let (path, size, free): (String, i64, i64) = sqlx::query_as(
        "SELECT (SELECT file FROM pragma_database_list WHERE name = 'main'), \
         c.page_count * s.page_size, f.freelist_count * s.page_size \
         FROM pragma_page_count c, pragma_page_size s, pragma_freelist_count f",
    )
    .fetch_one(pool)
    .await?;
    Ok(SqliteStats {
        path: path.into(),
        size_bytes: u64::try_from(size).unwrap_or(0),
        free_bytes: u64::try_from(free).unwrap_or(0),
    })
}

/// Rewrites the file without its unused pages, then shrinks the WAL back. Blocks writers
/// on other connections until it ends.
async fn sqlite_compact(pool: &SqlitePool) -> Result<(), Error> {
    sqlx::query("VACUUM").execute(pool).await?;
    sqlite_optimize(pool).await?;
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(pool)
        .await?;
    Ok(())
}

/// Which of an Arr instance's library files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnedFile {
    Id(i64),
    Path(String),
    /// Every file under this folder.
    Under(String),
}

/// An Arr library file that is one of our items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrOwner {
    pub item: ItemId,
    /// Absent where the Arr sends none.
    pub file_id: Option<i64>,
    pub path: String,
}

/// `$head <$2 matches the file> $tail`, as one static SQL string.
macro_rules! by_file {
    ($which:expr, $head:literal, $tail:literal) => {
        match $which {
            OwnedFile::Id(_) => concat!($head, "file_id = $2", $tail),
            OwnedFile::Path(_) => concat!($head, "path = $2", $tail),
            OwnedFile::Under(_) => concat!($head, "substr(path, 1, length($2)) = $2", $tail),
        }
    };
}

fn under(folder: &str) -> String {
    format!("{}/", folder.trim_end_matches('/'))
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Shows what the driver reported (e.g. `(code: 517) database is locked`,
    /// `pool timed out …`); a fixed text hid the cause from logs and run reports.
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("database migration failed")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error(
        "the database was created by another build: one from an earlier pre-release must be \
         recreated (back it up first), one from a newer version needs that version"
    )]
    OtherSchema(#[source] sqlx::migrate::MigrateError),
    #[error("database url must start with sqlite: or postgres:")]
    UnsupportedUrl,
    #[error("invalid item name {0:?}")]
    InvalidName(String),
    #[error("stored row is invalid: {0}")]
    Corrupt(&'static str),
    #[error("this needs a SQLite database")]
    NotSqlite,
    #[error("stopped on request")]
    Interrupted,
    #[error("the disk is full")]
    DiskFull,
    #[error("this needs a PostgreSQL database")]
    NotPostgres,
    #[error("change capture is not running")]
    NotCapturing,
    #[error("{0} differs between SQLite and PostgreSQL")]
    Mismatch(&'static str),
    #[error("column {0} has a type the copy does not handle")]
    UnsupportedColumn(String),
    #[error("repair descriptor failed validation")]
    RepairDescriptor(#[from] infinidysk_core::repair::Error),
    #[error("repair publication exceeds its {0} bound")]
    RepairBounds(&'static str),
    #[error("the repair queue is full")]
    RepairQueueFull,
    #[error("repair publication conflicts with an immutable reference")]
    RepairConflict,
}

impl Error {
    /// The target may differ from SQLite in a way only a full copy repairs.
    #[must_use]
    pub fn needs_full_copy(&self) -> bool {
        match self {
            Self::Mismatch(_) | Self::NotCapturing => true,
            Self::Sqlx(sqlx::Error::Database(e)) => {
                e.code().is_some_and(|code| code.starts_with("23"))
            }
            _ => false,
        }
    }
}

/// A migration history this build does not know is another build's schema.
fn migrated(result: Result<(), sqlx::migrate::MigrateError>) -> Result<(), Error> {
    match result {
        Err(
            e @ (sqlx::migrate::MigrateError::VersionMissing(_)
            | sqlx::migrate::MigrateError::VersionMismatch(_)),
        ) => Err(Error::OtherSchema(e)),
        result => Ok(result?),
    }
}

#[derive(Clone, Debug)]
pub struct Db {
    pool: Pool,
    /// The `connect` URL; carries credentials, so it is never logged.
    url: String,
    changes: broadcast::Sender<Change>,
    listings: broadcast::Sender<ListingChange>,
    /// See [`Db::set_nzb_retention_days`].
    nzb_retention_ms: Arc<AtomicI64>,
    /// See [`Db::write_permit`].
    writes: Arc<RwLock<()>>,
    /// Held shared from a history commit until its listing changes are sent; see
    /// [`Db::announced_refreshes`].
    announcing: Arc<RwLock<()>>,
    /// See [`Db::blob_epoch`].
    blob_epoch: Arc<AtomicU64>,
    /// See [`Db::repair_epoch`].
    repair_epoch: Arc<AtomicU64>,
    repair_commits: Arc<RwLock<()>>,
    repair_present: Arc<AtomicBool>,
    /// Serializes search reservations within this process.
    searches: Arc<tokio::sync::Mutex<()>>,
    /// Serializes the replacement cap the same way.
    replacements: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Clone, Debug)]
enum Pool {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

/// What a write touched, for live UI updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Queue,
    History,
    Health,
}

/// A committed write that changed what a directory listing shows.
#[derive(Clone, Debug)]
pub enum ListingChange {
    /// `/nzbs`.
    Nzbs,
    /// `/completed-symlinks`.
    Completed,
    /// `/content`, `/completed-symlinks` and `/.ids`, not `/nzbs`.
    Tree,
    /// Items by path, with the id of each file.
    Items(Arc<[(String, Option<ItemId>)]>),
    /// A completed link or folder an app deleted hid or shows again, by its `/content`
    /// path.
    Link(String),
}

/// Runs `$body` with `$pool` bound to the native pool of whichever backend is active.
/// Reserves, on transaction `$tx`, one search on Arr `$instance` for every `$kind` media
/// id in `$ids` (a set) at `$now`, as [`Db::reserve_searches`] describes; evaluates to
/// whether it did. The caller holds the `searches` lock.
macro_rules! reserve_in {
    ($tx:expr, $instance:expr, $kind:expr, $ids:expr, $now:expr) => {{
        sqlx::query("DELETE FROM search_reservations WHERE at_ms <= $1")
            .bind($now.saturating_sub($crate::SEARCH_WINDOW_MS))
            .execute(&mut *$tx)
            .await?;
        let mut room = true;
        for &id in $ids {
            let used: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM search_reservations \
                 WHERE instance_id = $1 AND kind = $2 AND media_id = $3",
            )
            .bind($instance)
            .bind($kind)
            .bind(id)
            .fetch_one(&mut *$tx)
            .await?;
            room &= used < $crate::SEARCH_LIMIT;
        }
        if room {
            for &id in $ids {
                sqlx::query(
                    "INSERT INTO search_reservations (instance_id, kind, media_id, at_ms) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind($instance)
                .bind($kind)
                .bind(id)
                .bind($now)
                .execute(&mut *$tx)
                .await?;
            }
        }
        room
    }};
}

pub(crate) use reserve_in;

macro_rules! on {
    ($db:expr, $pool:ident => $body:expr) => {
        match &$db.pool {
            Pool::Sqlite($pool) => $body,
            Pool::Postgres($pool) => $body,
        }
    };
}

pub(crate) use on;

/// A file or directory in the virtual tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: ItemId,
    /// `None` only for the root.
    pub parent: Option<ItemId>,
    pub name: String,
    pub path: String,
    pub kind: ItemKind,
    pub size: Option<u64>,
    pub meta_blob: Option<BlobId>,
    pub nzb_blob: Option<BlobId>,
    /// Unix milliseconds.
    pub created_at: i64,
    /// When the release was posted, Unix milliseconds.
    pub release_date: Option<i64>,
    pub health_state: HealthState,
    /// An encrypted archive member, read through AES.
    pub encrypted: bool,
}

impl Item {
    /// A new child of `parent`; `name` must be one non-empty path component.
    pub fn child(parent: &Self, name: &str, kind: ItemKind) -> Result<Self, Error> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
            return Err(Error::InvalidName(name.to_owned()));
        }
        let sep = if parent.path.ends_with('/') { "" } else { "/" };
        Ok(Self {
            id: ItemId::new(),
            parent: Some(parent.id),
            name: name.to_owned(),
            path: format!("{}{sep}{name}", parent.path),
            kind,
            size: None,
            meta_blob: None,
            nzb_blob: None,
            created_at: now_ms(),
            release_date: None,
            health_state: HealthState::Unchecked,
            encrypted: false,
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct ItemRow {
    id: Uuid,
    parent_id: Option<Uuid>,
    name: String,
    path: String,
    kind: i16,
    size: Option<i64>,
    meta_blob: Option<Uuid>,
    nzb_blob: Option<Uuid>,
    created_at: i64,
    release_date: Option<i64>,
    health_state: i16,
    encrypted: i16,
}

impl TryFrom<ItemRow> for Item {
    type Error = Error;

    fn try_from(r: ItemRow) -> Result<Self, Error> {
        Ok(Self {
            id: ItemId(r.id),
            parent: r.parent_id.map(ItemId),
            name: r.name,
            path: r.path,
            kind: ItemKind::try_from(r.kind).map_err(|_| Error::Corrupt("unknown item kind"))?,
            size: r
                .size
                .map(|s| u64::try_from(s).map_err(|_| Error::Corrupt("negative item size")))
                .transpose()?,
            meta_blob: r.meta_blob.map(BlobId),
            nzb_blob: r.nzb_blob.map(BlobId),
            created_at: r.created_at,
            release_date: r.release_date,
            health_state: HealthState::try_from(r.health_state)?,
            encrypted: r.encrypted != 0,
        })
    }
}

/// Where an item is in the health state machine. Stored as `SMALLINT`; values must never
/// change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(i16)]
pub enum HealthState {
    #[default]
    Unchecked = 0,
    Healthy = 1,
    /// Confirmed damage small enough to play through.
    Degraded = 2,
    /// One confirmed miss, awaiting the confirming re-check.
    Suspect = 3,
    Repairing = 4,
    /// An Arr is replacing it; not served.
    Hidden = 5,
    ActionNeeded = 6,
    /// Not media (subtitles, NFOs, images…); never checked.
    Ignored = 7,
}

impl HealthState {
    pub const ALL: [Self; 8] = [
        Self::Unchecked,
        Self::Healthy,
        Self::Degraded,
        Self::Suspect,
        Self::Repairing,
        Self::Hidden,
        Self::ActionNeeded,
        Self::Ignored,
    ];
}

impl TryFrom<i16> for HealthState {
    type Error = Error;

    fn try_from(v: i16) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|s| *s as i16 == v)
            .ok_or(Error::Corrupt("unknown health state"))
    }
}

/// Why an item is due before its schedule. Stored as `SMALLINT`; ordered by urgency.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i16)]
pub enum Recheck {
    Deferred = -1,
    #[default]
    None = 0,
    User = 1,
    Playback = 2,
}

/// An item's health bookkeeping besides its state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HealthStatus {
    pub state: HealthState,
    /// Unix milliseconds.
    pub last_check: Option<i64>,
    /// Unix milliseconds; also when a repair or reconciliation step is next due.
    pub next_check: Option<i64>,
    pub repair_attempts: i16,
    /// Unix milliseconds.
    pub hidden_until: Option<i64>,
    pub recheck: Recheck,
    /// Unix milliseconds of the first confirmed article miss; stored only while `suspect`.
    pub suspect_since: Option<i64>,
    /// Set while a repair waits for the Arr's grab after blocklisting the release. Read
    /// only: [`Db::set_blocklisted`] stores it, and [`Db::set_health`] keeps the stored one
    /// while the file stays `repairing` and clears it otherwise.
    pub blocklisted: Option<Blocklisted>,
    /// How many times the user asked to repair the file. Read only: [`Db::request_repair`]
    /// raises it, and every write of a status ([`Db::set_health`], [`Db::finish_health`])
    /// stores it only while this is unchanged.
    pub repair_request: i64,
}

/// What [`Db::finish_health`] writes with a health step's status.
#[derive(Clone, Copy, Debug, Default)]
pub struct Finish<'a> {
    /// The step's history row.
    pub check: Option<&'a HealthCheck>,
    /// The step ends the file's repair: a check found it whole, or the repair gave up.
    pub ends_repair: bool,
    /// The step's conclusive check result, kept as the file's first for the files it
    /// replaced and reported to them; see [`Db::report_replacement`].
    pub verdict: Option<CheckVerdict>,
    /// The step asked an Arr for the file's replacement as this attempt, at this time
    /// (Unix ms): the attempt is finished ([`Db::requested_replacement`]) with the file's
    /// state, so a restart cannot leave the file repairing with its attempt finished. The
    /// file's other unfinished attempts are closed with it: this request replaced them,
    /// so no later repair continues their charge without room. Each keeps the time its
    /// own request started, so [`Db::hiding_replacement`] still finds this one, and a grab
    /// wait of one ends: the Arr's next download is this request's, so
    /// [`Db::waiting_replacement`] no longer gives it to the closed attempt.
    pub replaced: Option<(Uuid, i64)>,
    /// The container evidence the step leaves ([`Db::set_structural`]), written only with
    /// the step's state, so a step a repair request superseded leaves no hold.
    pub structural: Option<Structural>,
}

/// A file's container evidence as [`Db::set_structural`] stores it: the defect seen, if
/// any, and whether it holds the file suspect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Structural {
    pub defect: Option<Defect>,
    pub hold: bool,
}

/// A health step's conclusive check result; see [`Finish::verdict`].
#[derive(Clone, Copy, Debug)]
pub struct CheckVerdict {
    pub result: HealthResult,
    /// The message of the outcome reported to a file this one replaced, from this file's
    /// path and the reported result (its kept first one).
    pub message: fn(&str, HealthResult) -> String,
}

/// A repair's release blocklisted in an Arr, so a retry waits for that Arr's grab
/// instead of blocklisting again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocklisted {
    /// The Arr instance.
    pub arr: Uuid,
    /// The newest grab id read before the blocklist; the Arr's grab has a larger one.
    pub since: i64,
}

#[derive(sqlx::FromRow)]
struct HealthWorkRow {
    #[sqlx(flatten)]
    item: ItemRow,
    last_health_check: Option<i64>,
    next_health_check: Option<i64>,
    repair_attempts: i16,
    hidden_until: Option<i64>,
    recheck_requested: i16,
    suspect_since: Option<i64>,
    blocklist_arr: Option<Uuid>,
    blocklist_since: Option<i64>,
    repair_request: i64,
}

impl TryFrom<HealthWorkRow> for (Item, HealthStatus) {
    type Error = Error;

    fn try_from(r: HealthWorkRow) -> Result<Self, Error> {
        let item = Item::try_from(r.item)?;
        let status = HealthStatus {
            state: item.health_state,
            last_check: r.last_health_check,
            next_check: r.next_health_check,
            repair_attempts: r.repair_attempts,
            hidden_until: r.hidden_until,
            recheck: match r.recheck_requested {
                -1 => Recheck::Deferred,
                0 => Recheck::None,
                1 => Recheck::User,
                2 => Recheck::Playback,
                _ => return Err(Error::Corrupt("unknown recheck reason")),
            },
            suspect_since: r.suspect_since,
            blocklisted: r
                .blocklist_arr
                .zip(r.blocklist_since)
                .map(|(arr, since)| Blocklisted { arr, since }),
            repair_request: r.repair_request,
        };
        Ok((item, status))
    }
}

/// A download waiting to be imported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEntry {
    pub id: JobId,
    pub created_at: i64,
    /// The NZB's name as submitted.
    pub file_name: String,
    pub job_name: String,
    pub category: String,
    pub priority: i16,
    pub post_processing: i16,
    pub nzb_blob: BlobId,
    pub nzb_size: u64,
    pub total_bytes: u64,
    /// Held until resumed; separate from `retry_at`.
    pub paused: bool,
    /// Unix milliseconds before which the job is not retried.
    pub retry_at: Option<i64>,
    /// Attempts that ended in a transient error.
    pub attempts: u32,
    /// Attempts cancelled for making no progress.
    pub stuck_count: u32,
    /// Why the last attempt was retried.
    pub last_error: Option<String>,
    /// Hex SHA-256 of the NZB's message-ids; a submission matching it returns this job.
    pub content_hash: Option<String>,
    /// The indexer the NZB came from, when known (v1 `QueueItem.IndexerName`).
    pub indexer_name: Option<String>,
    /// The play content group (`{type}:{id}`) the NZB was committed for, when known;
    /// links a running stream to its entry's fallback candidates (#61).
    pub content_group_key: Option<String>,
}

#[derive(sqlx::FromRow)]
struct QueueRow {
    id: Uuid,
    created_at: i64,
    file_name: String,
    job_name: String,
    category: String,
    priority: i16,
    post_processing: i16,
    nzb_blob: Uuid,
    nzb_size: i64,
    total_bytes: i64,
    paused: bool,
    retry_at: Option<i64>,
    attempts: i32,
    stuck_count: i32,
    last_error: Option<String>,
    content_hash: Option<String>,
    indexer_name: Option<String>,
    content_group_key: Option<String>,
}

impl From<QueueRow> for QueueEntry {
    fn from(r: QueueRow) -> Self {
        Self {
            id: JobId(r.id),
            created_at: r.created_at,
            file_name: r.file_name,
            job_name: r.job_name,
            category: r.category,
            priority: r.priority,
            post_processing: r.post_processing,
            nzb_blob: BlobId(r.nzb_blob),
            nzb_size: r.nzb_size.cast_unsigned(),
            total_bytes: r.total_bytes.cast_unsigned(),
            paused: r.paused,
            retry_at: r.retry_at,
            attempts: r.attempts.try_into().unwrap_or(0),
            stuck_count: r.stuck_count.try_into().unwrap_or(0),
            last_error: r.last_error,
            content_hash: r.content_hash,
            indexer_name: r.indexer_name,
            content_group_key: r.content_group_key,
        }
    }
}

/// Stored as `SMALLINT`; values must never change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i16)]
pub enum JobStatus {
    Completed = 1,
    Failed = 2,
}

/// A finished download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: JobId,
    pub created_at: i64,
    pub file_name: String,
    pub job_name: String,
    pub category: String,
    pub status: JobStatus,
    pub total_bytes: u64,
    pub download_seconds: i32,
    pub fail_message: Option<String>,
    /// The job's directory under `/content`, while it exists.
    pub download_dir: Option<ItemId>,
    pub nzb_blob: Option<BlobId>,
    /// The SAB `storage` path fixed when the job was handed off; `None` derives it from
    /// the mount.
    pub storage: Option<String>,
    /// The indexer the NZB came from, when known (v1 `HistoryItem.IndexerName`).
    pub indexer_name: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct HistoryRow {
    id: Uuid,
    created_at: i64,
    file_name: String,
    job_name: String,
    category: String,
    status: i16,
    total_bytes: i64,
    download_seconds: i32,
    fail_message: Option<String>,
    download_dir: Option<Uuid>,
    nzb_blob: Option<Uuid>,
    storage: Option<String>,
    indexer_name: Option<String>,
}

impl TryFrom<HistoryRow> for HistoryEntry {
    type Error = Error;

    fn try_from(r: HistoryRow) -> Result<Self, Error> {
        Ok(Self {
            id: JobId(r.id),
            created_at: r.created_at,
            file_name: r.file_name,
            job_name: r.job_name,
            category: r.category,
            status: match r.status {
                1 => JobStatus::Completed,
                2 => JobStatus::Failed,
                _ => return Err(Error::Corrupt("unknown job status")),
            },
            total_bytes: r.total_bytes.cast_unsigned(),
            download_seconds: r.download_seconds,
            fail_message: r.fail_message,
            download_dir: r.download_dir.map(ItemId),
            nzb_blob: r.nzb_blob.map(BlobId),
            storage: r.storage,
            indexer_name: r.indexer_name,
        })
    }
}

#[derive(sqlx::FromRow)]
struct HistoryListRow {
    #[sqlx(flatten)]
    entry: HistoryRow,
    dir_path: Option<String>,
}

/// One indexer's download aggregates over history, for the overview scoreboard
/// (v1 `GetOverviewStatsResponse.IndexerRow` without the derived fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexerScore {
    pub name: String,
    pub completed: u64,
    pub failed: u64,
    pub bytes_completed: u64,
    /// Sum of `download_seconds` over completed jobs; divide by `completed` for the mean.
    pub completed_seconds: u64,
}

/// A completed download the unread-download cleanup considers, with its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadDownload {
    pub job: JobId,
    /// When the job finished, Unix milliseconds.
    pub created_at: i64,
    pub job_name: String,
    pub category: String,
    /// The job's directory under `/content`.
    pub dir: ItemId,
    pub dir_path: String,
    /// The latest external read of anything below the download directory, Unix ms.
    pub last_read: Option<i64>,
    pub files: Vec<UnreadFile>,
}

/// One file of an [`UnreadDownload`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadFile {
    pub id: ItemId,
    pub path: String,
    pub size: Option<u64>,
}

#[derive(sqlx::FromRow)]
struct UnreadRow {
    id: Uuid,
    created_at: i64,
    job_name: String,
    category: String,
    download_dir: Uuid,
    dir_path: String,
    last_read: Option<i64>,
    file_id: Option<Uuid>,
    file_path: Option<String>,
    file_size: Option<i64>,
}

/// Filters and page for [`Db::history_page`]; `None` matches anything.
#[derive(Clone, Copy, Debug, Default)]
pub struct HistoryQuery<'a> {
    /// Only these jobs.
    pub ids: Option<&'a [JobId]>,
    pub category: Option<&'a str>,
    /// Case-insensitive substring of the job or file name.
    pub search: Option<&'a str>,
    /// As reported: a completed job whose folder is gone counts as failed.
    pub status: Option<JobStatus>,
    /// Leaves out jobs stored as failed that were created before this (Unix ms).
    pub failed_since: Option<i64>,
    pub offset: usize,
    /// `None` means all.
    pub limit: Option<usize>,
}

/// Filters for [`Db::health_checks`]; `None` matches anything.
#[derive(Clone, Copy, Debug, Default)]
pub struct HealthFilter<'a> {
    /// Case-insensitive substring of the checked path.
    pub search: Option<&'a str>,
    pub result: Option<HealthResult>,
}

/// `FROM … WHERE …` of [`Db::history_page`], then `$extra`; binds `$1`-`$4`.
macro_rules! history_filter {
    ($extra:expr) => {
        format!(
            "FROM history h LEFT JOIN items i ON i.id = h.download_dir \
             WHERE ($1 IS NULL OR h.category = $1) \
             AND ($2 IS NULL OR h.job_name_folded LIKE $2 ESCAPE '\\' \
                  OR h.file_name_folded LIKE $2 ESCAPE '\\') \
             AND ($3 IS NULL \
                  OR (CASE WHEN h.status = 1 AND i.id IS NOT NULL THEN 1 ELSE 2 END) = $3) \
             AND ($4 IS NULL OR h.created_at >= $4 OR h.status <> 2){}",
            $extra
        )
    };
}

macro_rules! select_queue {
    ($filter:literal) => {
        concat!(
            "SELECT id, created_at, file_name, job_name, category, priority, post_processing, \
             nzb_blob, nzb_size, total_bytes, paused, retry_at, attempts, stuck_count, \
             last_error, content_hash, indexer_name, content_group_key FROM queue ",
            $filter
        )
    };
}

/// When the unlinked-file cleanup first and last saw a file unlinked, Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnlinkedRecord {
    pub id: ItemId,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
}

/// A file written outside the tree for an Arr to import (a STRM or a copied subtitle).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub path: String,
    /// The item it points at or copies.
    pub item: ItemId,
    /// The job it was handed off with; absent when no job is known, as for a C#
    /// handoff whose history was not imported.
    pub job: Option<JobId>,
    /// Set for copies, which hold the item's bytes.
    pub size: Option<u64>,
}

#[derive(sqlx::FromRow)]
struct HandoffRow {
    path: String,
    item_id: Uuid,
    job_id: Option<Uuid>,
    size: Option<i64>,
}

impl From<HandoffRow> for Handoff {
    fn from(r: HandoffRow) -> Self {
        Self {
            path: r.path,
            item: ItemId(r.item_id),
            job: r.job_id.map(JobId),
            size: r.size.map(i64::cast_unsigned),
        }
    }
}

/// A library pointer being converted to another name, as journalled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversion {
    pub source: String,
    pub target: String,
    pub item: ItemId,
    /// Step reached, as the converter numbers them.
    pub state: i16,
    pub from_link: bool,
    pub to_link: bool,
    pub original: String,
    pub written: String,
    /// The converter's JSON.
    pub owners: String,
    pub reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct ConversionRow {
    source: String,
    target: String,
    item_id: Uuid,
    state: i16,
    from_link: bool,
    to_link: bool,
    original: String,
    written: String,
    owners: String,
    reason: Option<String>,
}

impl From<ConversionRow> for Conversion {
    fn from(r: ConversionRow) -> Self {
        Self {
            source: r.source,
            target: r.target,
            item: ItemId(r.item_id),
            state: r.state,
            from_link: r.from_link,
            to_link: r.to_link,
            original: r.original,
            written: r.written,
            owners: r.owners,
            reason: r.reason,
        }
    }
}

/// Records handoff row `$f` on executor `$tx`; `$conflict` follows `ON CONFLICT (path)`.
macro_rules! insert_handoff {
    ($tx:expr, $f:expr, $conflict:literal) => {
        sqlx::query(concat!(
            "INSERT INTO handoff_files (path, item_id, job_id, size) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (path) ",
            $conflict
        ))
        .bind(&$f.path)
        .bind($f.item.0)
        .bind($f.job.map(|j| j.0))
        .bind($f.size.map(u64::cast_signed))
        .execute(&mut *$tx)
        .await?;
    };
}

/// Inserts `$blobs` then `$items` (parents before children) on executor `$tx`.
macro_rules! insert_rows {
    ($tx:expr, $items:expr, $blobs:expr) => {
        for (id, data) in $blobs {
            sqlx::query("INSERT INTO blobs (id, data) VALUES ($1, $2)")
                .bind(id.0)
                .bind(*data)
                .execute(&mut *$tx)
                .await?;
        }
        for item in $items {
            sqlx::query(
                "INSERT INTO items (id, parent_id, name, path, kind, size, meta_blob, nzb_blob, \
                 created_at, release_date, health_state, encrypted, name_folded, path_folded) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
            )
            .bind(item.id.0)
            .bind(item.parent.map(|p| p.0))
            .bind(&item.name)
            .bind(&item.path)
            .bind(item.kind as i16)
            .bind(item.size.map(u64::cast_signed))
            .bind(item.meta_blob.map(|b| b.0))
            .bind(item.nzb_blob.map(|b| b.0))
            .bind(item.created_at)
            .bind(item.release_date)
            .bind(item.health_state as i16)
            .bind(i16::from(item.encrypted))
            .bind(fold(&item.name))
            .bind(fold(&item.path))
            .execute(&mut *$tx)
            .await?;
        }
    };
}

/// Inserts the history row `$h` with its output `$items` and `$blobs` on executor `$tx`,
/// stamping the job onto its download directory, and marks its Arrs for a refresh.
macro_rules! insert_history {
    ($tx:expr, $h:expr, $items:expr, $blobs:expr) => {
        insert_rows!($tx, $items, $blobs);
        insert_history_row!($tx, $h);
        sqlx::query(
            "INSERT INTO arr_refresh (category, generation) VALUES ($1, 1) \
             ON CONFLICT (category) DO UPDATE SET generation = arr_refresh.generation + 1",
        )
        .bind($h.category.to_lowercase())
        .execute(&mut *$tx)
        .await?;
    };
}

/// Inserts the history row `$h` on executor `$tx`, stamping the job onto its download
/// directory.
macro_rules! insert_history_row {
    ($tx:expr, $h:expr) => {
        sqlx::query(
            "INSERT INTO history (id, created_at, file_name, job_name, category, status, \
             total_bytes, download_seconds, fail_message, download_dir, nzb_blob, storage, \
             indexer_name, content_group_key, job_name_folded, file_name_folded) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, \
             (SELECT content_group_key FROM queue WHERE id = $1), $14, $15)",
        )
        .bind($h.id.0)
        .bind($h.created_at)
        .bind(&$h.file_name)
        .bind(&$h.job_name)
        .bind(&$h.category)
        .bind($h.status as i16)
        .bind($h.total_bytes.cast_signed())
        .bind($h.download_seconds)
        .bind(&$h.fail_message)
        .bind($h.download_dir.map(|d| d.0))
        .bind($h.nzb_blob.map(|b| b.0))
        .bind(&$h.storage)
        .bind(&$h.indexer_name)
        .bind(fold(&$h.job_name))
        .bind(fold(&$h.file_name))
        .execute(&mut *$tx)
        .await?;
        if let Some(dir) = $h.download_dir {
            sqlx::query("UPDATE items SET job_id = $2, job_name = $3 WHERE id = $1")
                .bind(dir.0)
                .bind($h.id.0)
                .bind(&$h.job_name)
                .execute(&mut *$tx)
                .await?;
        }
    };
}

macro_rules! item_columns {
    () => {
        "id, parent_id, name, path, kind, size, meta_blob, nzb_blob, created_at, release_date, \
         health_state, encrypted"
    };
}

macro_rules! select_items {
    ($filter:literal) => {
        concat!("SELECT ", item_columns!(), " FROM items ", $filter)
    };
}

macro_rules! select_health {
    ($filter:literal) => {
        concat!(
            "SELECT ",
            item_columns!(),
            ", last_health_check, next_health_check, repair_attempts, hidden_until, \
             recheck_requested, suspect_since, blocklist_arr, blocklist_since, repair_request \
             FROM items ",
            $filter
        )
    };
}

/// Adds a [`HealthCheck`] to the history; [`bind_health_check!`] binds it.
const INSERT_HEALTH_CHECK: &str = "INSERT INTO health_checks \
    (id, created_at, item_id, path, result, repair, message, path_folded) \
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";

/// Stores [`Structural`] evidence of item `$1`; skipped once the item is gone. Bound by
/// [`bind_structural!`].
const SET_STRUCTURAL: &str = "INSERT INTO media_probes (item_id, defect_offset, defect_size, \
                              defect_seen_at, defect_source, structural_hold) \
                              SELECT $1, $2, $3, $4, $5, $6 \
                              WHERE EXISTS (SELECT 1 FROM items WHERE id = $1) \
                              ON CONFLICT (item_id) DO UPDATE \
                              SET defect_offset = excluded.defect_offset, \
                              defect_size = excluded.defect_size, \
                              defect_seen_at = excluded.defect_seen_at, \
                              defect_source = excluded.defect_source, \
                              structural_hold = excluded.structural_hold";

/// Binds item `$id`'s [`Structural`] evidence `$structural` to [`SET_STRUCTURAL`].
macro_rules! bind_structural {
    ($query:expr, $id:expr, $structural:expr) => {{
        let Structural { defect, hold } = $structural;
        $query
            .bind($id.0)
            .bind(defect.map(|d| d.offset.cast_signed()))
            .bind(defect.map(|d| d.size.cast_signed()))
            .bind(defect.map(|d| d.seen_at))
            .bind(defect.map(|d| d.source))
            .bind(i16::from(hold))
    }};
}

/// Binds `$check` to [`INSERT_HEALTH_CHECK`] `$query`, on either database.
macro_rules! bind_health_check {
    ($query:expr, $check:expr) => {{
        let check: &HealthCheck = $check;
        $query
            .bind(Uuid::now_v7())
            .bind(check.created_at)
            .bind(check.item_id.0)
            .bind(check.path.clone())
            .bind(check.result as i16)
            .bind(check.repair as i16)
            .bind(check.message.clone())
            .bind(fold(&check.path))
    }};
}

/// The newest health check of item `$id`.
macro_rules! latest_check {
    ($id:literal) => {
        concat!(
            "(SELECT x.id FROM health_checks x WHERE x.item_id = ",
            $id,
            " ORDER BY x.created_at DESC, x.id DESC LIMIT 1)"
        )
    };
}

/// `FROM … WHERE …` of [`Db::files`]; `bind_file_filter!` binds `$1`-`$13`.
// `kind = 1` is `ItemKind::Directory`. The latest check is only looked up when `$11` or
// `$12` filters on it, and then from the matching checks: most files are healthy, so the
// filter is usually far more selective than the rest.
macro_rules! file_filter {
    () => {
        concat!(
            "FROM items i WHERE i.path LIKE '/content/%' \
             AND ($1 IS NULL OR i.parent_id = $1) \
             AND (NOT $2 OR i.kind <> 1) \
             AND ($3 IS NULL OR i.kind = $3) \
             AND ($4 IS NULL OR i.path_folded LIKE $4 ESCAPE '\\') \
             AND ($5 IS NULL OR i.path LIKE $5 ESCAPE '\\') \
             AND ($6 IS NULL OR i.size >= $6) AND ($7 IS NULL OR i.size <= $7) \
             AND ($8 IS NULL OR i.created_at >= $8) AND ($9 IS NULL OR i.created_at < $9) \
             AND (($10 IS NULL AND i.health_state <> 5) OR i.health_state = $10) \
             AND ($13 IS NULL OR i.encrypted = $13) \
             AND (($11 IS NULL AND $12 IS NULL) OR i.id IN (SELECT h.item_id \
             FROM health_checks h WHERE ($11 IS NULL OR h.result = $11) \
             AND ($12 IS NULL OR h.repair = $12) AND h.id = ",
            latest_check!("h.item_id"),
            "))"
        )
    };
}

macro_rules! bind_file_filter {
    ($query:expr, $q:expr, $search:expr, $category:expr) => {
        $query
            .bind($q.parent.map(|p| p.0))
            .bind($q.files_only)
            .bind($q.kind.map(|k| k as i16))
            .bind($search.as_deref())
            .bind($category.as_deref())
            .bind($q.min_size.map(u64::cast_signed))
            .bind($q.max_size.map(u64::cast_signed))
            .bind($q.added_after)
            .bind($q.added_before)
            .bind($q.state.map(|s| s as i16))
            .bind($q.result.map(|r| r as i16))
            .bind($q.repair.map(|r| r as i16))
            .bind($q.encrypted.map(i16::from))
    };
}

/// Blob ids in the subtree rooted at `$1`.
const SUBTREE_BLOBS: &str = "WITH RECURSIVE sub (id) AS ( \
        SELECT id FROM items WHERE id = $1 \
        UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
    SELECT meta_blob, nzb_blob FROM items WHERE id IN (SELECT id FROM sub)";

/// `(parent, nzb)` of folder `$1` when nothing but `$2` is left in it.
const EMPTY_DIR: &str = "SELECT parent_id, nzb_blob FROM items d WHERE id = $1 AND kind = 1 \
    AND NOT EXISTS (SELECT 1 FROM items c WHERE c.parent_id = d.id AND c.id <> $2)";

/// Ids of every item in a download that history still lists.
macro_rules! in_history {
    () => {
        "(WITH RECURSIVE kept (id) AS ( \
            SELECT download_dir FROM history WHERE download_dir IS NOT NULL \
            UNION ALL SELECT i.id FROM items i JOIN kept ON i.parent_id = kept.id) \
         SELECT id FROM kept)"
    };
}

/// `1` when file `$1` is under `/content`, created before `$2`, in no download history
/// lists.
const STILL_OUTSIDE_HISTORY: &str = "WITH RECURSIVE up (id, parent_id) AS ( \
        SELECT id, parent_id FROM items WHERE id = $1 \
        UNION ALL SELECT p.id, p.parent_id FROM items p JOIN up ON p.id = up.parent_id) \
    SELECT 1 FROM items WHERE id = $1 AND kind <> 1 AND path LIKE '/content/%' \
    AND created_at < $2 \
    AND NOT EXISTS (SELECT 1 FROM history h JOIN up ON h.download_dir = up.id)";

/// `1` when the cleanup first saw file `$1` unlinked at `$2` or earlier and saw it again
/// at `$3` or later.
const SEEN_UNLINKED: &str = "SELECT 1 FROM unlinked_files \
    WHERE item_id = $1 AND first_seen_at <= $2 AND last_seen_at >= $3";

/// Records file `$1` as seen unlinked at `$2`, if it still exists. A record last seen
/// before `$3` starts over at `$2`.
const NOTE_UNLINKED: &str = "INSERT INTO unlinked_files (item_id, first_seen_at, last_seen_at) \
    SELECT $1, $2, $2 WHERE EXISTS (SELECT 1 FROM items WHERE id = $1) \
    ON CONFLICT (item_id) DO UPDATE SET \
    first_seen_at = CASE WHEN unlinked_files.last_seen_at < $3 \
        THEN excluded.first_seen_at ELSE unlinked_files.first_seen_at END, \
    last_seen_at = excluded.last_seen_at";

/// `1` when a file is anywhere below item `$1`.
const HOLDS_FILES: &str = "WITH RECURSIVE sub (id) AS ( \
        SELECT id FROM items WHERE parent_id = $1 \
        UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
    SELECT 1 FROM items WHERE id IN (SELECT id FROM sub) AND kind <> 1 LIMIT 1";

/// Empty folders below `/content/<category>` created before `$1` in no download history
/// lists.
const EMPTY_DIRS_OUTSIDE_HISTORY: &str = concat!(
    "SELECT id FROM items d WHERE kind = 1 AND path LIKE '/content/%/%' AND created_at < $1 \
     AND NOT EXISTS (SELECT 1 FROM items c WHERE c.parent_id = d.id) AND id NOT IN ",
    in_history!(),
    " LIMIT 500"
);

/// Nothing references the blob `$id`.
macro_rules! unreferenced {
    ($id:literal) => {
        concat!(
            "NOT EXISTS (SELECT 1 FROM items WHERE meta_blob = ",
            $id,
            " OR nzb_blob = ",
            $id,
            ") \
             AND NOT EXISTS (SELECT 1 FROM queue WHERE nzb_blob = ",
            $id,
            ") \
             AND NOT EXISTS (SELECT 1 FROM history WHERE nzb_blob = ",
            $id,
            ") AND NOT EXISTS (SELECT 1 FROM repair_jobs WHERE nzb_blob = ",
            $id,
            " AND state IN (0, 1, 4))"
        )
    };
}

const DELETE_UNUSED_BLOB: &str =
    concat!("DELETE FROM blobs WHERE id = $1 AND ", unreferenced!("$1"));

/// Starts the retention clock of an NZB blob that just lost its last reference.
const RELEASE_NZB: &str = concat!(
    "UPDATE blobs SET unreferenced_at = $2 WHERE id = $1 AND unreferenced_at IS NULL AND ",
    unreferenced!("$1")
);

/// Up to `$2` NZB blobs unreferenced since `$1` or earlier, rechecked as they go.
const DELETE_EXPIRED_NZBS: &str = concat!(
    "DELETE FROM blobs WHERE id IN (SELECT id FROM blobs WHERE unreferenced_at <= $1 \
     ORDER BY unreferenced_at LIMIT $2) AND unreferenced_at <= $1 AND ",
    unreferenced!("blobs.id")
);

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Releases an NZB blob after a reference to it went in `$tx`: deleted at once with no
/// retention, otherwise kept until the daily cleanup finds it expired.
macro_rules! release_nzb {
    ($db:expr, $tx:ident, $blob:expr) => {
        if $db.nzb_retention_ms.load(Ordering::Relaxed) <= 0 {
            sqlx::query(DELETE_UNUSED_BLOB)
                .bind($blob)
                .execute(&mut *$tx)
                .await?;
        } else {
            sqlx::query(RELEASE_NZB)
                .bind($blob)
                .bind(now_ms())
                .execute(&mut *$tx)
                .await?;
        }
    };
}
pub(crate) use release_nzb;

/// Deletes item `$id` (a `Uuid`), its subtree, the job folders this leaves empty, and the
/// blobs nothing references anymore, in `$tx`. Evaluates to how many of `$id` and the
/// folders above it went.
macro_rules! delete_subtree {
    ($db:expr, $tx:ident, $id:expr) => {{
        let id: Uuid = $id;
        let refs: Vec<(Option<Uuid>, Option<Uuid>)> = sqlx::query_as(SUBTREE_BLOBS)
            .bind(id)
            .fetch_all(&mut *$tx)
            .await?;
        let mut parent: Option<Uuid> =
            sqlx::query_scalar("SELECT parent_id FROM items WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *$tx)
                .await?
                .flatten();
        let mut removed = sqlx::query("DELETE FROM items WHERE id = $1")
            .bind(id)
            .execute(&mut *$tx)
            .await?
            .rows_affected();
        let (mut meta, mut nzbs): (Vec<Uuid>, Vec<Uuid>) = (Vec::new(), Vec::new());
        for (m, n) in refs {
            meta.extend(m);
            nzbs.extend(n);
        }
        // Climb empty folders to the job folder (the one carrying the NZB) and delete it
        // with them; an empty chain that ends anywhere else (a category) stays.
        let mut below = id;
        let mut climbed = 0;
        while let Some(dir) = parent {
            let empty: Option<(Option<Uuid>, Option<Uuid>)> = sqlx::query_as(EMPTY_DIR)
                .bind(dir)
                .bind(below)
                .fetch_optional(&mut *$tx)
                .await?;
            let Some((up, nzb)) = empty else { break };
            climbed += 1;
            if let Some(nzb) = nzb {
                sqlx::query("DELETE FROM items WHERE id = $1")
                    .bind(dir)
                    .execute(&mut *$tx)
                    .await?;
                nzbs.push(nzb);
                removed += climbed;
                break;
            }
            (below, parent) = (dir, up);
        }
        for list in [&mut meta, &mut nzbs] {
            list.sort_unstable();
            list.dedup();
        }
        for blob in meta {
            sqlx::query(DELETE_UNUSED_BLOB)
                .bind(blob)
                .execute(&mut *$tx)
                .await?;
        }
        for blob in nzbs {
            release_nzb!($db, $tx, blob);
        }
        removed
    }};
}

impl Db {
    /// Opens `sqlite:<path>` (created if missing) or `postgres://…` and applies migrations.
    pub async fn connect(url: &str) -> Result<Self, Error> {
        let pool = if url.starts_with("sqlite:") {
            let options = SqliteConnectOptions::from_str(url)?
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Normal)
                .busy_timeout(BUSY_TIMEOUT)
                .foreign_keys(true);
            // No server can drop an idle in-process connection, so skip the checkout
            // ping: it nearly doubled single-lookup latency in measurements.
            Pool::Sqlite(
                SqlitePoolOptions::new()
                    .test_before_acquire(false)
                    .connect_with(options)
                    .await?,
            )
        } else if url.starts_with("postgres:") || url.starts_with("postgresql:") {
            Pool::Postgres(PgPoolOptions::new().connect(url).await?)
        } else {
            return Err(Error::UnsupportedUrl);
        };
        migrated(match &pool {
            Pool::Sqlite(pool) => SQLITE_MIGRATOR.run(pool).await,
            Pool::Postgres(pool) => sqlx::migrate!("./migrations/postgres").run(pool).await,
        })?;
        fold::backfill(&pool).await?;
        let repair_query = "SELECT EXISTS (SELECT 1 FROM repair_patches)";
        let repair_present: bool = match &pool {
            Pool::Sqlite(pool) => sqlx::query_scalar(repair_query).fetch_one(pool).await?,
            Pool::Postgres(pool) => sqlx::query_scalar(repair_query).fetch_one(pool).await?,
        };
        Ok(Self {
            pool,
            url: url.to_owned(),
            changes: broadcast::channel(CHANGES).0,
            listings: broadcast::channel(LISTING_EVENTS).0,
            nzb_retention_ms: Arc::new(AtomicI64::new(30 * DAY_MS)),
            writes: Arc::default(),
            announcing: Arc::default(),
            blob_epoch: Arc::default(),
            repair_epoch: Arc::default(),
            repair_commits: Arc::default(),
            repair_present: Arc::new(AtomicBool::new(repair_present)),
            searches: Arc::default(),
            replacements: Arc::default(),
        })
    }

    /// Held by background work around one unit of writes, so [`Db::pause_writes`] can
    /// wait for it to finish. Never acquire one while holding a permit or a pause: the
    /// lock is write-preferring, so a nested permit deadlocks behind a waiting pause.
    pub async fn write_permit(&self) -> OwnedRwLockReadGuard<()> {
        Arc::clone(&self.writes).read_owned().await
    }

    /// Clones share publication/maintenance admission; independent owners do not.
    pub fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.writes, &other.writes)
    }

    /// Waits for every [`Db::write_permit`] to drop and holds new ones back until the
    /// guard drops.
    pub async fn pause_writes(&self) -> OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.writes).write_owned().await
    }

    /// Refreshes stale query planner statistics; PostgreSQL's autovacuum does this itself.
    pub async fn optimize(&self) -> Result<(), Error> {
        match &self.pool {
            Pool::Sqlite(pool) => sqlite_optimize(pool).await,
            Pool::Postgres(_) => Ok(()),
        }
    }

    /// The SQLite file's size and unused space; `None` on PostgreSQL.
    pub async fn sqlite_stats(&self) -> Result<Option<SqliteStats>, Error> {
        match &self.pool {
            Pool::Sqlite(pool) => sqlite_stats(pool).await.map(Some),
            Pool::Postgres(_) => Ok(None),
        }
    }

    /// The [`Db::connect`] URL, exactly as given. Carries credentials: never log it.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Bytes the database itself uses: used pages of the SQLite file, or
    /// `pg_database_size` on PostgreSQL. For size estimates, like one backup's.
    pub async fn database_size_bytes(&self) -> Result<u64, Error> {
        match &self.pool {
            Pool::Sqlite(pool) => {
                let stats = sqlite_stats(pool).await?;
                Ok(stats.size_bytes.saturating_sub(stats.free_bytes))
            }
            Pool::Postgres(pool) => {
                let bytes: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
                    .fetch_one(pool)
                    .await?;
                Ok(u64::try_from(bytes).unwrap_or(0))
            }
        }
    }

    /// Rewrites the SQLite file without its unused pages (`VACUUM`); writes wait until it
    /// ends. Does nothing on PostgreSQL.
    pub async fn compact(&self) -> Result<(), Error> {
        match &self.pool {
            Pool::Sqlite(pool) => sqlite_compact(pool).await,
            Pool::Postgres(_) => Ok(()),
        }
    }

    /// How long an NZB nothing references anymore is kept (default 30 days). `0` deletes
    /// it with its last reference.
    pub fn set_nzb_retention_days(&self, days: u32) {
        self.nzb_retention_ms
            .store(i64::from(days) * DAY_MS, Ordering::Relaxed);
    }

    /// Deletes NZBs unreferenced longer than the retention window, in bounded batches.
    /// Returns how many went.
    pub async fn delete_expired_nzbs(&self) -> Result<u64, Error> {
        const BATCH: u16 = 500;
        let cutoff = now_ms() - self.nzb_retention_ms.load(Ordering::Relaxed);
        let mut deleted = 0;
        loop {
            let n = on!(self, pool => sqlx::query(DELETE_EXPIRED_NZBS)
                .bind(cutoff)
                .bind(i64::from(BATCH))
                .execute(pool)
                .await?
                .rows_affected());
            deleted += n;
            if n < u64::from(BATCH) {
                return Ok(deleted);
            }
        }
    }

    /// Forgets finished jobs older than `before` (Unix milliseconds) like
    /// [`Db::delete_history`], in bounded batches; their downloads stay. Returns how many.
    pub async fn prune_history(&self, before: i64) -> Result<u64, Error> {
        const BATCH: u16 = 500;
        let mut pruned = 0;
        loop {
            let ids: Vec<Uuid> = on!(self, pool => sqlx::query_scalar(
                "SELECT id FROM history WHERE created_at < $1 ORDER BY created_at LIMIT $2",
            )
            .bind(before)
            .bind(i64::from(BATCH))
            .fetch_all(pool)
            .await?);
            let ids: Vec<JobId> = ids.into_iter().map(JobId).collect();
            pruned += self.delete_history(&ids).await?;
            if ids.len() < usize::from(BATCH) {
                return Ok(pruned);
            }
        }
    }

    /// Stored NZBs with this content hash, to reuse for an identical submission.
    pub async fn nzbs_with_content(&self, hash: &str) -> Result<Vec<BlobId>, Error> {
        let ids: Vec<Uuid> = on!(self, pool => sqlx::query_scalar(
            "SELECT id FROM blobs WHERE content_hash = $1",
        )
        .bind(hash)
        .fetch_all(pool)
        .await?);
        Ok(ids.into_iter().map(BlobId).collect())
    }

    /// Changes from now on. A lagging receiver gets `Lagged` and should assume everything
    /// changed.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// Announces a change that is not a write here, e.g. a job starting to import.
    pub fn notify(&self, change: Change) {
        // No receivers is fine.
        let _ = self.changes.send(change);
    }

    /// Listing changes from now on. A lagging receiver gets `Lagged` and should assume
    /// every listing changed.
    #[must_use]
    pub fn subscribe_listings(&self) -> broadcast::Receiver<ListingChange> {
        self.listings.subscribe()
    }

    /// Whether anyone receives [`Self::subscribe_listings`].
    #[must_use]
    pub fn listings_heard(&self) -> bool {
        self.listings.receiver_count() != 0
    }

    /// Announces a listing change; `make` runs only when someone listens.
    pub fn listing_changed(&self, make: impl FnOnce() -> ListingChange) {
        if self.listings_heard() {
            let _ = self.listings.send(make());
        }
    }

    /// Announces that `items` appeared, went or changed visibility.
    pub fn items_changed<'a, I>(&self, items: I)
    where
        I: IntoIterator<Item = &'a Item>,
        I::IntoIter: ExactSizeIterator,
    {
        let items = items.into_iter();
        if items.len() != 0 {
            self.listing_changed(|| {
                if items.len() > LISTING_ITEMS {
                    return ListingChange::Tree;
                }
                ListingChange::Items(
                    items
                        .map(|item| {
                            let file = (item.kind != ItemKind::Directory).then_some(item.id);
                            (item.path.clone(), file)
                        })
                        .collect(),
                )
            });
        }
    }

    pub async fn close(&self) {
        on!(self, pool => pool.close().await);
    }

    /// Starts a transaction that reads, then writes. A deferred SQLite one fails with
    /// `SQLITE_BUSY_SNAPSHOT` (517) when another writer commits between the two.
    const fn begin_write(&self) -> &'static str {
        match self.pool {
            Pool::Sqlite(_) => "BEGIN IMMEDIATE",
            Pool::Postgres(_) => "BEGIN",
        }
    }

    pub async fn item(&self, id: ItemId) -> Result<Option<Item>, Error> {
        let sql = select_items!("WHERE id = $1");
        let row: Option<ItemRow> =
            on!(self, pool => sqlx::query_as(sql).bind(id.0).fetch_optional(pool).await?);
        row.map(Item::try_from).transpose()
    }

    pub async fn item_by_path(&self, path: &str) -> Result<Option<Item>, Error> {
        let sql = select_items!("WHERE path = $1");
        let row: Option<ItemRow> =
            on!(self, pool => sqlx::query_as(sql).bind(path).fetch_optional(pool).await?);
        row.map(Item::try_from).transpose()
    }

    /// Children of `parent`, ordered by name.
    pub async fn children(&self, parent: ItemId) -> Result<Vec<Item>, Error> {
        let sql = select_items!("WHERE parent_id = $1 ORDER BY name");
        let rows: Vec<ItemRow> =
            on!(self, pool => sqlx::query_as(sql).bind(parent.0).fetch_all(pool).await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// Whether `parent` has a child named `name`, compared case-insensitively with
    /// [`fold`] as Windows clients do.
    pub async fn has_child_named(&self, parent: ItemId, name: &str) -> Result<bool, Error> {
        let sql = "SELECT EXISTS (SELECT 1 FROM items WHERE parent_id = $1 AND name_folded = $2)";
        Ok(on!(self, pool => sqlx::query_scalar(sql)
            .bind(parent.0)
            .bind(fold(name))
            .fetch_one(pool)
            .await?))
    }

    /// The folded names of `parent`'s children that match one of `candidates`
    /// case-insensitively: the taken candidates, looked up through
    /// `items_parent_folded` instead of reading every sibling.
    pub async fn taken_child_names(
        &self,
        parent: ItemId,
        candidates: &[String],
    ) -> Result<Vec<String>, Error> {
        use std::fmt::Write as _;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let folded: Vec<String> = candidates.iter().map(|c| fold(c)).collect();
        let mut sql =
            "SELECT i.name FROM items i WHERE i.parent_id = $1 AND i.name_folded IN (".to_owned();
        for n in 0..folded.len() {
            if n > 0 {
                sql.push_str(", ");
            }
            let _ = write!(sql, "${}", n + 2);
        }
        sql.push(')');
        let rows: Vec<String> = on!(self, pool => {
            let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(parent.0);
            for candidate in &folded {
                query = query.bind(candidate);
            }
            query.fetch_all(pool).await?
        });
        Ok(rows)
    }

    /// Files (not directories) with ids in `start..end`, ordered by id.
    pub async fn files_in_id_range(
        &self,
        start: ItemId,
        end: Option<ItemId>,
    ) -> Result<Vec<Item>, Error> {
        let sql =
            select_items!("WHERE id >= $1 AND ($2 IS NULL OR id < $2) AND kind <> $3 ORDER BY id");
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(start.0)
            .bind(end.map(|e| e.0))
            .bind(ItemKind::Directory as i16)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// Up to `limit` files with stored metadata whose id sorts after `start`, by id —
    /// the paging of a library-wide availability scan.
    pub async fn scannable_files(&self, start: ItemId, limit: i64) -> Result<Vec<Item>, Error> {
        let sql = select_items!(
            "WHERE id > $1 AND kind <> $2 AND meta_blob IS NOT NULL ORDER BY id LIMIT $3"
        );
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(start.0)
            .bind(ItemKind::Directory as i16)
            .bind(limit)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// How many files with stored metadata the library has, as a scan's progress total.
    pub async fn scannable_count(&self) -> Result<u64, Error> {
        let count: i64 = on!(self, pool => sqlx::query_scalar(
            "SELECT COUNT(*) FROM items WHERE kind <> $1 AND meta_blob IS NOT NULL"
        )
        .bind(ItemKind::Directory as i16)
        .fetch_one(pool)
        .await?);
        Ok(count.cast_unsigned())
    }

    /// Children of `parent` that are the directory of a completed download, by name.
    pub async fn completed_dirs(&self, parent: ItemId) -> Result<Vec<Item>, Error> {
        let sql = select_items!(
            "WHERE parent_id = $1 AND id IN (SELECT download_dir FROM history WHERE status = $2) ORDER BY name"
        );
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(parent.0)
            .bind(JobStatus::Completed as i16)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
    }

    /// Whether `id` is the directory of a completed download.
    pub async fn is_completed_dir(&self, id: ItemId) -> Result<bool, Error> {
        let found: Option<i32> = on!(self, pool => sqlx::query_scalar(
            "SELECT 1 FROM history WHERE download_dir = $1 AND status = $2 LIMIT 1",
        )
        .bind(id.0)
        .bind(JobStatus::Completed as i16)
        .fetch_optional(pool)
        .await?);
        Ok(found.is_some())
    }

    /// Inserts `blobs` then `items` (parents before children) in one transaction.
    pub async fn insert(&self, items: &[Item], blobs: &[(BlobId, &[u8])]) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin().await?;
            insert_rows!(tx, items, blobs);
            tx.commit().await?;
        });
        self.items_changed(items);
        Ok(())
    }

    /// Reads the root folder's row: the database answers and holds our schema.
    pub async fn ping(&self) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("SELECT 1 FROM items WHERE id = $1")
                .bind(ItemId::ROOT.0)
                .fetch_optional(pool)
                .await?;
        });
        Ok(())
    }

    /// Whether nothing was written yet besides the seeded folders: no items, jobs,
    /// settings or admin.
    pub async fn is_fresh(&self) -> Result<bool, Error> {
        let used: Option<i32> = on!(self, pool => sqlx::query_scalar(
            "SELECT 1 WHERE EXISTS (SELECT 1 FROM items WHERE id NOT IN ($1, $2)) \
             OR EXISTS (SELECT 1 FROM queue) OR EXISTS (SELECT 1 FROM history) \
             OR EXISTS (SELECT 1 FROM config) OR EXISTS (SELECT 1 FROM accounts)",
        )
        .bind(ItemId::ROOT.0)
        .bind(ItemId::CONTENT.0)
        .fetch_optional(pool)
        .await?);
        Ok(used.is_none())
    }

    pub async fn item_ids(&self) -> Result<Vec<ItemId>, Error> {
        let ids: Vec<Uuid> =
            on!(self, pool => sqlx::query_scalar("SELECT id FROM items").fetch_all(pool).await?);
        Ok(ids.into_iter().map(ItemId).collect())
    }

    pub async fn blob_ids(&self) -> Result<Vec<BlobId>, Error> {
        let ids: Vec<Uuid> =
            on!(self, pool => sqlx::query_scalar("SELECT id FROM blobs").fetch_all(pool).await?);
        Ok(ids.into_iter().map(BlobId).collect())
    }

    /// Writes `blobs`, then items carried over from another install with their health
    /// bookkeeping (parents before children), in one transaction.
    pub async fn import_items(
        &self,
        items: &[(Item, HealthStatus)],
        blobs: &[(BlobId, &[u8])],
    ) -> Result<(), Error> {
        on!(self, pool => {
            let mut tx = pool.begin().await?;
            insert_rows!(tx, &[] as &[Item], blobs);
            for (item, h) in items {
                sqlx::query(
                    "INSERT INTO items (id, parent_id, name, path, kind, size, meta_blob, \
                     nzb_blob, created_at, release_date, health_state, last_health_check, \
                     next_health_check, encrypted, name_folded, path_folded) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, \
                     $16)",
                )
