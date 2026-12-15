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
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqliteOpenHandles, SqlitePool, SqlitePoolOptions,
    SqliteSynchronous,
};
use tokio::sync::{Mutex, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, broadcast};
use uuid::Uuid;

pub mod addon;
mod backup;
mod connect;
pub mod feed_items;
mod fold;
pub mod hits;
pub mod import;
pub mod legacy_repairs;
pub mod metrics;
pub mod nntp_tokens;
pub mod notifications;
pub mod play;
pub mod repair;
pub mod repair_jobs;
pub mod replacements;
pub mod resolution;
pub mod sab_forward;
pub mod subs;
pub mod transfer;
pub mod warden;
pub mod watchdog;
pub mod watchtower;

pub use backup::{FileCheck, check_file, latest_sqlite_schema};
pub use connect::ConnectFailure;
pub use feed_items::FeedItemState;
pub use import::LegacyPathItem;
pub use nntp_tokens::{NntpToken, hash_nntp_token};
use sab_forward::owe_delete;
pub use sab_forward::{DeleteTarget, Forward, ForwardDelete, ForwardState, ForwardedResult};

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
    /// Matched by file id, falling back to `path` only when the owner's file id was
    /// cleared (such as after an in-place `manualOverride`).
    File {
        id: i64,
        path: String,
    },
    Path(String),
    /// Every file under this folder.
    Under(String),
}

/// An Arr library file that is one of our items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrOwner {
    pub item: ItemId,
    /// Absent where the Arr sends none or after an in-place file override.
    pub file_id: Option<i64>,
    pub path: String,
}

fn under(folder: &str) -> String {
    format!("{}/", folder.trim_end_matches('/'))
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Shows what the driver reported (e.g. `(code: 517) database is locked`,
    /// `pool timed out …`); a fixed text hid the cause from logs and run reports.
    /// `From<sqlx::Error>` never puts a configuration error here (see [`Error::Settings`]).
    /// Build this variant directly only for SQLite, whose settings hold no password.
    #[error(transparent)]
    Sqlx(sqlx::Error),
    /// The driver refused its settings. Its text stays out: the driver builds it from
    /// the settings, which hold the password.
    #[error("the database driver refused its settings")]
    Settings,
    /// A PostgreSQL connection failed. Holds no driver text; see [`ConnectFailure`].
    #[error("{0}")]
    PostgresConnect(ConnectFailure),
    /// `From<MigrateError>` never puts a configuration error here.
    #[error("database migration failed")]
    Migrate(#[source] sqlx::migrate::MigrateError),
    #[error(
        "the database was created by another build: one from an earlier pre-release must be \
         recreated (back it up first), one from a newer version needs that version"
    )]
    OtherSchema(#[source] sqlx::migrate::MigrateError),
    #[error("database url must start with sqlite: or postgres:")]
    UnsupportedUrl,
    #[error(
        "database url has a query parameter infinidysk does not support; use only sslmode, \
         sslrootcert, sslcert, sslkey, statement-cache-capacity, host, hostaddr, port, \
         dbname, user, password, application_name and options"
    )]
    UnsupportedUrlParameter,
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

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        match error {
            // A pool can open a connection at any query, so a login refused by SASLprep
            // can surface here too.
            sqlx::Error::Configuration(e) => match ConnectFailure::configuration(&e.to_string()) {
                ConnectFailure::NotSaslprep => Self::PostgresConnect(ConnectFailure::NotSaslprep),
                _ => Self::Settings,
            },
            error => Self::Sqlx(error),
        }
    }
}

impl From<sqlx::migrate::MigrateError> for Error {
    fn from(error: sqlx::migrate::MigrateError) -> Self {
        use sqlx::migrate::MigrateError;
        match error {
            // A configuration error keeps its text out, as in `From<sqlx::Error>`.
            MigrateError::Execute(e @ sqlx::Error::Configuration(_))
            | MigrateError::ExecuteMigration(e @ sqlx::Error::Configuration(_), _) => e.into(),
            error => Self::Migrate(error),
        }
    }
}

impl Error {
    /// A failed PostgreSQL connection attempt, as a fixed text.
    fn postgres_connect(error: &sqlx::Error) -> Self {
        Self::PostgresConnect(ConnectFailure::from(error))
    }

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

/// Opens a SQLite pool whose connections count their handles in the returned counter.
async fn sqlite_pool(
    pool: SqlitePoolOptions,
    options: SqliteConnectOptions,
) -> Result<(SqlitePool, SqliteOpenHandles), sqlx::Error> {
    let handles = SqliteOpenHandles::new();
    let pool = pool.connect_lazy_with(options.open_handles(&handles));
    // As `connect_with` does: one connection proves the database opens.
    if let Err(error) = pool.acquire().await {
        close_sqlite(&pool, &handles).await;
        return Err(error);
    }
    Ok((pool, handles))
}

/// Closes a SQLite pool and waits until no connection holds the database files open.
///
/// `close` alone can return while a connection still closes its handle on its own
/// thread: one whose connect was abandoned (its query's task stopped, or the acquire
/// timed out), or one dropped without `close`. Whoever moves the files next would take
/// the WAL file along.
async fn close_sqlite(pool: &SqlitePool, handles: &SqliteOpenHandles) {
    pool.close().await;
    handles.closed().await;
}

/// Applies migrations and backfills; returns whether a repair patch exists.
async fn prepared(pool: &Pool) -> Result<bool, Error> {
    migrated(match pool {
        Pool::Sqlite(pool) => SQLITE_MIGRATOR.run(pool).await,
        Pool::Postgres(pool) => sqlx::migrate!("./migrations/postgres").run(pool).await,
    })?;
    fold::backfill(pool).await?;
    let repair_query = "SELECT EXISTS (SELECT 1 FROM repair_patches)";
    Ok(match pool {
        Pool::Sqlite(pool) => sqlx::query_scalar(repair_query).fetch_one(pool).await?,
        Pool::Postgres(pool) => sqlx::query_scalar(repair_query).fetch_one(pool).await?,
    })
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
    /// The SQLite pool's open handles; [`Db::close`] waits for them. Stays empty on
    /// PostgreSQL.
    sqlite_handles: SqliteOpenHandles,
    changes: broadcast::Sender<Change>,
    listings: broadcast::Sender<ListingChange>,
    /// See [`Db::set_nzb_retention_days`].
    nzb_retention_ms: Arc<AtomicI64>,
    /// See [`Db::set_history_retention_days`]; `i64::MAX` keeps history forever.
    history_retention_ms: Arc<AtomicI64>,
    /// See [`Db::write_permit`].
    writes: Arc<RwLock<()>>,
    /// Serializes the replacement cap within this process; one process owns the
    /// database. A cap charge and a search reservation commit in one transaction.
    replacements: Arc<Mutex<()>>,
    /// Held shared from a history commit until its listing changes are sent; see
    /// [`Db::announced_refreshes`].
    announcing: Arc<RwLock<()>>,
    /// See [`Db::blob_epoch`].
    blob_epoch: Arc<AtomicU64>,
    /// See [`Db::repair_epoch`].
    repair_epoch: Arc<AtomicU64>,
    /// See [`Db::legacy_epoch`].
    legacy_epoch: Arc<AtomicU64>,
    repair_commits: Arc<RwLock<()>>,
    repair_present: Arc<AtomicBool>,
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

/// Reserves, on transaction `$tx`, one search on Arr `$instance` for every `$kind` media
/// id in `$ids` (a set) at `$now`, as [`Db::reserve_searches`] describes; evaluates to
/// whether it did. On PostgreSQL (`$pg`) an advisory lock per media serializes across
/// processes; on SQLite the transaction's write lock does. The caller serializes the
/// reservation with any charge it makes beside it.
macro_rules! reserve_in {
    ($tx:expr, $pg:expr, $instance:expr, $kind:expr, $ids:expr, $now:expr) => {{
        sqlx::query("DELETE FROM search_reservations WHERE at_ms <= $1")
            .bind($now.saturating_sub($crate::SEARCH_WINDOW_MS))
            .execute(&mut *$tx)
            .await?;
        let mut room = true;
        for &id in $ids {
            if $pg {
                let key = format!("{}:{}:{}", $instance, $kind, id);
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                    .bind(key)
                    .execute(&mut *$tx)
                    .await?;
            }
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

/// Runs `$body` with `$pool` bound to the native pool of whichever backend is active.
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
    /// Pinned to the disk cache: a prefetch holds the file there and eviction skips it.
    pub pinned: bool,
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
            pinned: false,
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
    pinned: i16,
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
            pinned: r.pinned != 0,
        })
    }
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

/// A published download that remove unread downloads may consider: a folder right
/// below `/content/<category>` stamped with its job, whose history, while it lasts, says
/// it completed into this folder. See [`Db::unread_roots`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadRoot {
    pub dir: ItemId,
    pub job: JobId,
    pub path: String,
    /// The category folder's name as it is below `/content`.
    pub folder_category: String,
    /// The job's SAB category, while its history row lasts.
    pub history_category: Option<String>,
    /// Whether the submitter opted the download into unread cleanup with the unread
    /// cleanup key, so shared Arr categories do not protect it.
    pub unread_consent: bool,
    /// When the download finished, Unix milliseconds: the later of the folder's creation
    /// and its history row, or the folder's creation once history is gone.
    pub completed_ms: i64,
}

/// One item of an [`UnreadRoot`]'s tree, the root included. See [`Db::unread_members`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadMember {
    pub id: ItemId,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    /// When a qualifying read through FUSE or `WebDAV` was last recorded, Unix milliseconds.
    pub read_ms: Option<i64>,
    /// An Arr imported it.
    pub owned: bool,
    /// Another job's history row names it as its download folder.
    pub other_history: bool,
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
                 created_at, release_date, health_state, encrypted, pinned, name_folded, \
                 path_folded) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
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
            .bind(i16::from(item.pinned))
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
             indexer_name, content_group_key, job_name_folded, file_name_folded, external_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, \
             (SELECT content_group_key FROM queue WHERE id = $1), $14, $15, $16)",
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
        .bind(&$h.external_id)
        .execute(&mut *$tx)
        .await?;
        if let Some(dir) = $h.download_dir {
            // A history row re-pointing a folder withdraws any earlier consent.
            sqlx::query(
                "UPDATE items SET job_id = $2, job_name = $3, unread_consent = FALSE WHERE id = $1",
            )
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
         health_state, encrypted, pinned"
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

/// `FROM … WHERE …` of the files in state `$1`, directories (`$2`) left out: the files
/// [`HEALTH_SUMMARY`] counts in that state, so `health_summary` covers it too.
macro_rules! files_in_state {
    () => {
        "FROM items WHERE health_state = $1 AND kind <> $2 AND meta_blob IS NOT NULL"
    };
}

const STATE_COUNT: &str = concat!("SELECT CAST(COUNT(*) AS BIGINT) ", files_in_state!());

/// The ids of every file in state `$1`, newest first, in the order of [`STATE_PAGE`].
const STATE_IDS: &str = concat!(
    "SELECT id ",
    files_in_state!(),
    " ORDER BY created_at DESC, id DESC"
);

/// One page of the files in state `$1` (`$3` rows from `$4`), newest first, each with its
/// newest check and the message of its newest check whose repair step is `$5`.
const STATE_PAGE: &str = concat!(
    "SELECT i.*, h.created_at AS h_created_at, h.result AS h_result, h.repair AS h_repair, \
     h.message AS h_message, (SELECT g.message FROM health_checks g \
     WHERE g.item_id = i.id AND g.repair = $5 ORDER BY g.created_at DESC, g.id DESC LIMIT 1) \
     AS reason FROM (SELECT ",
    item_columns!(),
    ", user_action, user_action_at ",
    files_in_state!(),
    " ORDER BY created_at DESC, id DESC LIMIT $3 OFFSET $4) i LEFT JOIN health_checks h ON h.id = ",
    latest_check!("i.id"),
    " ORDER BY i.created_at DESC, i.id DESC"
);

/// The files whose user request (re-check or replacement) is still running: requested
/// and in states `$1`–`$4` (unchecked, suspect, repairing, hidden).
const AWAITING_USER_ACTION: &str = "SELECT CAST(COUNT(*) AS BIGINT) FROM items \
                                    WHERE user_action IS NOT NULL \
                                    AND health_state IN ($1, $2, $3, $4)";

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

/// Locks item `$1` and its subtree (PostgreSQL). A child insert's foreign-key check
/// share-locks its parent row, so this holds new files and owners out. Rows lock in id
/// order, so two overlapping deletes cannot deadlock on each other.
const LOCK_SUBTREE: &str = "WITH RECURSIVE sub (id) AS ( \
        SELECT id FROM items WHERE id = $1 \
        UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
    SELECT id FROM items WHERE id IN (SELECT id FROM sub) ORDER BY id FOR UPDATE";

/// What [`Db::delete_unowned_exact`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnownedDelete {
    Removed,
    /// An Arr owns the item or something below it; nothing went.
    Owned,
    /// A non-recursive delete targeted a folder that still holds entries; nothing went.
    NotEmpty,
    NotFound,
}

impl UnownedDelete {
    const fn from_code(code: Option<i32>) -> Self {
        match code {
            None => Self::NotFound,
            Some(0) => Self::Removed,
            Some(1) => Self::Owned,
            Some(_) => Self::NotEmpty,
        }
    }
}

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

/// Published downloads below `/content` (`$1`) that finished at `$2` or earlier, oldest
/// first, as [`UnreadRoot`]s; `$extra` narrows the folders further. A download qualifies
/// while it has no queue entry, no other job's history names its folder, and its own
/// history row, if it is still there, completed into this folder.
macro_rules! unread_roots {
    ($extra:literal) => {
        concat!(
            "WITH roots AS ( \
                SELECT d.id, d.job_id, d.path, c.name AS folder_category, \
                    h.category AS history_category, d.unread_consent, \
                    CASE WHEN h.created_at > d.created_at THEN h.created_at \
                        ELSE d.created_at END AS completed_ms \
                FROM items d JOIN items c ON c.id = d.parent_id \
                LEFT JOIN history h ON h.id = d.job_id \
                WHERE c.parent_id = $1 AND c.kind = 1 AND d.kind = 1 AND d.job_id IS NOT NULL \
                AND (h.id IS NULL OR (h.status = 1 AND h.download_dir = d.id)) \
                AND NOT EXISTS (SELECT 1 FROM history h2 \
                    WHERE h2.download_dir = d.id AND h2.id <> d.job_id) \
                AND NOT EXISTS (SELECT 1 FROM queue q WHERE q.id = d.job_id) ",
            $extra,
            ") SELECT id, job_id, path, folder_category, history_category, unread_consent, completed_ms \
             FROM roots WHERE completed_ms <= $2 ORDER BY completed_ms, id"
        )
    };
}

/// Every item of the tree at `$1`, the root included, in id order, with whether an Arr
/// owns it and whether a history row other than job `$2`'s names it as its folder.
const UNREAD_MEMBERS: &str = "WITH RECURSIVE sub (id) AS ( \
        SELECT id FROM items WHERE id = $1 \
        UNION ALL SELECT child.id FROM items child JOIN sub ON child.parent_id = sub.id) \
    SELECT i.id, i.path, i.kind, i.size, i.last_read_at, \
        EXISTS (SELECT 1 FROM arr_owners a WHERE a.item_id = i.id) AS owned, \
        EXISTS (SELECT 1 FROM history other \
            WHERE other.download_dir = i.id AND other.id <> $2) AS other_history \
    FROM items i JOIN sub ON sub.id = i.id ORDER BY i.id";

type UnreadRootRow = (Uuid, Uuid, String, String, Option<String>, bool, i64);
type UnreadMemberRow = (Uuid, String, i16, Option<i64>, Option<i64>, bool, bool);

fn unread_root(row: UnreadRootRow) -> UnreadRoot {
    let (dir, job, path, folder_category, history_category, unread_consent, completed_ms) = row;
    UnreadRoot {
        dir: ItemId(dir),
        job: JobId(job),
        path,
        folder_category,
        history_category,
        unread_consent,
        completed_ms,
    }
}

fn unread_member(row: UnreadMemberRow) -> UnreadMember {
    let (id, path, kind, size, read_ms, owned, other_history) = row;
    UnreadMember {
        id: ItemId(id),
        path,
        is_dir: kind == ItemKind::Directory as i16,
        size_bytes: size.map_or(0, i64::cast_unsigned),
        read_ms,
        owned,
        other_history,
    }
}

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
/// folders above it went. With `climb = false`, folders above `$id` stay, even empty.
macro_rules! delete_subtree {
    ($db:expr, $tx:ident, $id:expr) => {
        delete_subtree!($db, $tx, $id, climb = true)
    };
    ($db:expr, $tx:ident, $id:expr, climb = $climb:expr) => {{
        let id: Uuid = $id;
        let climb: bool = $climb;
        let refs: Vec<(Option<Uuid>, Option<Uuid>)> = sqlx::query_as(SUBTREE_BLOBS)
            .bind(id)
            .fetch_all(&mut *$tx)
            .await?;
        let mut parent: Option<Uuid> = if climb {
            sqlx::query_scalar("SELECT parent_id FROM items WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *$tx)
                .await?
                .flatten()
        } else {
            None
        };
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

const POSTGRES_PARAMETERS: [&str; 18] = [
    "sslmode",
    "ssl-mode",
    "sslrootcert",
    "ssl-root-cert",
    "ssl-ca",
    "sslcert",
    "ssl-cert",
    "sslkey",
    "ssl-key",
    "statement-cache-capacity",
    "host",
    "hostaddr",
    "port",
    "dbname",
    "user",
    "password",
    "application_name",
    "options",
];

/// Refuses a `postgres:` URL with a query parameter the driver does not read. The driver
/// logs such a parameter's name and value as a warning, and a mistyped `password` would
/// put the password in the log. Every caller that hands a URL to the driver checks first.
/// Other URLs pass unchanged.
pub fn check_postgres_url(url: &str) -> Result<(), Error> {
    if !(url.starts_with("postgres:") || url.starts_with("postgresql:")) {
        return Ok(());
    }
    // As the URL parser reads it: the query runs from the first `?` to the fragment,
    // pairs split on `&`, and names decode `+` and percent escapes.
    let before_fragment = url.split('#').next().unwrap_or_default();
    let Some((_, query)) = before_fragment.split_once('?') else {
        return Ok(());
    };
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let name = pair.split_once('=').map_or(pair, |(name, _)| name);
        let name = name.replace('+', " ");
        let name = percent_encoding::percent_decode_str(&name).decode_utf8_lossy();
        let known = POSTGRES_PARAMETERS.contains(&&*name)
            || (name.starts_with("options[") && name.ends_with(']'));
        if !known {
            return Err(Error::UnsupportedUrlParameter);
        }
    }
    Ok(())
}

mod media_probe;
pub use media_probe::{Defect, MediaProbe, ProbeAttempt, ProbeOutcome, Structural};

mod handoffs;
pub use handoffs::{Conversion, Handoff};

mod queue;
pub use queue::{JobStatus, QueueEntry};

mod history;
pub(crate) use history::HistoryRow;
pub use history::{HistoryEntry, HistoryQuery, IndexerScore};

mod health;
pub use health::{
    ActionNeeded, ActionNeededList, Blocklisted, CheckVerdict, Finish, FirstCheck, Guarded,
    HealthCheck, HealthFilter, HealthResult, HealthState, HealthStatus, Recheck, RejectedRelease,
    Repair, UserAction, UserRequest,
};
pub(crate) use health::{health_result, repair_action};

impl Db {
    /// Opens `sqlite:<path>` (created if missing) or `postgres://…` and applies migrations.
    pub async fn connect(url: &str) -> Result<Self, Error> {
        check_postgres_url(url)?;
        let mut sqlite_handles = SqliteOpenHandles::new();
        let pool = if url.starts_with("sqlite:") {
            // A SQLite URL holds no password, so its driver text stays.
            let options = SqliteConnectOptions::from_str(url)
                .map_err(Error::Sqlx)?
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Normal)
                .busy_timeout(BUSY_TIMEOUT)
                .foreign_keys(true);
            // No server can drop an idle in-process connection, so skip the checkout
            // ping: it nearly doubled single-lookup latency in measurements.
            let (pool, handles) =
                sqlite_pool(SqlitePoolOptions::new().test_before_acquire(false), options).await?;
            sqlite_handles = handles;
            Pool::Sqlite(pool)
        } else if url.starts_with("postgres:") || url.starts_with("postgresql:") {
            let options = PgConnectOptions::from_str(url)
                .map_err(|_| Error::PostgresConnect(ConnectFailure::InvalidUrl))?;
            // The pool returns connect errors without logging them. With `min_connections`
            // set, sqlx's maintenance task would log raw connect errors (at debug), which
            // can hold a character of the password.
            Pool::Postgres(
                PgPoolOptions::new()
                    .connect_with(options)
                    .await
                    .map_err(|e| Error::postgres_connect(&e))?,
            )
        } else {
            return Err(Error::UnsupportedUrl);
        };
        let repair_present = match prepared(&pool).await {
            Ok(present) => present,
            Err(error) => {
                // Closed before the caller moves the files: a dropped pool closes its
                // connections later, on their own threads.
                match &pool {
                    Pool::Sqlite(pool) => close_sqlite(pool, &sqlite_handles).await,
                    Pool::Postgres(pool) => pool.close().await,
                }
                return Err(error);
            }
        };
        Ok(Self {
            pool,
            url: url.to_owned(),
            sqlite_handles,
            changes: broadcast::channel(CHANGES).0,
            listings: broadcast::channel(LISTING_EVENTS).0,
            nzb_retention_ms: Arc::new(AtomicI64::new(30 * DAY_MS)),
            history_retention_ms: Arc::new(AtomicI64::new(30 * DAY_MS)),
            writes: Arc::default(),
            replacements: Arc::default(),
            announcing: Arc::default(),
            blob_epoch: Arc::default(),
            repair_epoch: Arc::default(),
            legacy_epoch: Arc::default(),
            repair_commits: Arc::default(),
            repair_present: Arc::new(AtomicBool::new(repair_present)),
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

    /// How long a finished history entry is kept (default 30 days); `None` keeps history
    /// forever. The daily cleanup prunes finished jobs older than this.
    pub fn set_history_retention_days(&self, days: Option<u32>) {
        let ms = days.map_or(i64::MAX, |days| i64::from(days) * DAY_MS);
        self.history_retention_ms.store(ms, Ordering::Relaxed);
    }

    /// How long a finished history entry is kept, `None` when history is kept forever.
    /// See [`Db::set_history_retention_days`].
    #[must_use]
    pub fn history_retention_ms(&self) -> Option<i64> {
        match self.history_retention_ms.load(Ordering::Relaxed) {
            i64::MAX => None,
            ms => Some(ms),
        }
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
    /// [`Db::delete_history`], in bounded batches; their downloads stay and the external
    /// SABnzbd is left alone. Returns how many.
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
            pruned += self.delete_history_with(&ids, None).await?;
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

    /// Marks `legacy_paths` as changed after a committed import or item deletion.
    pub(crate) fn legacy_paths_changed(&self) {
        self.legacy_epoch.fetch_add(1, Ordering::Release);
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

    /// Closes the pool. On SQLite, returns once no connection holds the files open.
    pub async fn close(&self) {
        match &self.pool {
            Pool::Sqlite(pool) => close_sqlite(pool, &self.sqlite_handles).await,
            Pool::Postgres(pool) => pool.close().await,
        }
    }

    /// Starts a transaction whose reads all see one snapshot. A deferred SQLite one takes
    /// it at the first read; Postgres needs repeatable read for it.
    const fn begin_read(&self) -> &'static str {
        match self.pool {
            Pool::Sqlite(_) => "BEGIN",
            Pool::Postgres(_) => "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
        }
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

    /// Pins or unpins a file for the disk cache. Returns `false` when no such file
    /// exists; directories cannot be pinned.
    pub async fn set_pinned(&self, id: ItemId, pinned: bool) -> Result<bool, Error> {
        let updated = on!(self, pool => sqlx::query(
            "UPDATE items SET pinned = $2 WHERE id = $1 AND kind <> $3"
        )
        .bind(id.0)
        .bind(i16::from(pinned))
        .bind(ItemKind::Directory as i16)
        .execute(pool)
        .await?
        .rows_affected());
        Ok(updated == 1)
    }

    /// Files pinned to the disk cache, with their metadata blob so callers can map them
    /// to cache entries.
    pub async fn pinned_files(&self) -> Result<Vec<Item>, Error> {
        let sql =
            select_items!("WHERE pinned <> 0 AND kind <> $1 AND meta_blob IS NOT NULL ORDER BY id");
        let rows: Vec<ItemRow> = on!(self, pool => sqlx::query_as(sql)
            .bind(ItemKind::Directory as i16)
            .fetch_all(pool)
            .await?);
        rows.into_iter().map(Item::try_from).collect()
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
            let mut tx = pool.begin_with(self.begin_write()).await?;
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
            let mut tx = pool.begin_with(self.begin_write()).await?;
            insert_rows!(tx, &[] as &[Item], blobs);
            for (item, h) in items {
                sqlx::query(
                    "INSERT INTO items (id, parent_id, name, path, kind, size, meta_blob, \
                     nzb_blob, created_at, release_date, health_state, last_health_check, \
                     next_health_check, encrypted, pinned, name_folded, path_folded) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, \
                     $16, $17)",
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
                .bind(h.state as i16)
                .bind(h.last_check)
                .bind(h.next_check)
                .bind(i16::from(item.encrypted))
                .bind(i16::from(item.pinned))
                .bind(fold(&item.name))
                .bind(fold(&item.path))
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        });
        self.items_changed(items.iter().map(|(item, _)| item));
        Ok(())
    }

    /// Deletes `id`, its subtree, the job folders this leaves empty, and the blobs nothing
    /// references anymore.
    pub async fn delete_item(&self, id: ItemId) -> Result<(), Error> {
        let removed = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let removed = delete_subtree!(self, tx, id.0);
            tx.commit().await?;
            removed
        });
        if removed > 0 {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
        }
        // A job whose download directory is gone reports as failed.
        self.notify(Change::History);
        Ok(())
    }

    /// Deletes file `id` like [`Db::delete_item`] while it is in health state `state`,
    /// checked in the same transaction, so a file that left the state stays. A folder is
    /// never deleted here: it reads as [`Guarded::NotFound`].
    pub async fn delete_item_in_state(
        &self,
        id: ItemId,
        state: HealthState,
    ) -> Result<Guarded, Error> {
        // The files `files_in_state!` lists; a folder has no metadata blob.
        const LOCK: &str = "SELECT health_state FROM items \
                            WHERE id = $1 AND kind <> $2 AND meta_blob IS NOT NULL FOR UPDATE";
        const STATE: &str = "SELECT health_state FROM items \
                             WHERE id = $1 AND kind <> $2 AND meta_blob IS NOT NULL";
        let read = if matches!(self.pool, Pool::Postgres(_)) {
            LOCK
        } else {
            STATE
        };
        let done = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let stored: Option<i16> = sqlx::query_scalar(read)
                .bind(id.0)
                .bind(ItemKind::Directory as i16)
                .fetch_optional(&mut *tx)
                .await?;
            match stored {
                None => {
                    tx.rollback().await?;
                    Guarded::NotFound
                }
                Some(stored) if stored != state as i16 => {
                    tx.rollback().await?;
                    Guarded::LeftState
                }
                Some(_) => {
                    delete_subtree!(self, tx, id.0);
                    tx.commit().await?;
                    Guarded::Applied
                }
            }
        });
        if done == Guarded::Applied {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            // A job whose download directory is gone reports as failed, and the file left
            // the list of its health state.
            self.notify(Change::History);
            self.notify(Change::Health);
        }
        Ok(done)
    }

    /// Stamps an external (`WebDAV` or FUSE) read on `item`, at most once a day per item:
    /// the durable last-read the unread-download cleanup counts. Internal reads (health
    /// checks, imports, analysis) never call this.
    pub async fn mark_read(&self, item: ItemId) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query(
                "UPDATE items SET last_read_at = $2 \
                 WHERE id = $1 AND (last_read_at IS NULL OR last_read_at <= $2 - $3)",
            )
            .bind(item.0)
            .bind(now_ms())
            .bind(DAY_MS)
            .execute(pool)
            .await?;
            Ok(())
        })
    }

    /// Completed downloads created before `cutoff` that nothing has read since — the
    /// later of their finish and their latest external read is older than `cutoff` —
    /// oldest first, each with its download directory and files: what the unread-download
    /// cleanup considers. Which categories an Arr owns is the caller's call.
    pub async fn unread_downloads(&self, cutoff: i64) -> Result<Vec<UnreadDownload>, Error> {
        const SQL: &str = concat!(
            "WITH RECURSIVE sub (id, root) AS (",
            "SELECT h.download_dir, h.download_dir FROM history h",
            " WHERE h.status = 1 AND h.download_dir IS NOT NULL AND h.created_at < $1",
            " UNION ALL",
            " SELECT i.id, sub.root FROM items i JOIN sub ON i.parent_id = sub.id",
            "), read_at AS (",
            " SELECT sub.root AS dir, MAX(i.last_read_at) AS last_read",
            " FROM sub JOIN items i ON i.id = sub.id GROUP BY sub.root",
            ") ",
            "SELECT h.id, h.created_at, h.job_name, h.category, h.download_dir,",
            " d.path AS dir_path, r.last_read,",
            " f.id AS file_id, f.path AS file_path, f.size AS file_size",
            " FROM history h",
            " JOIN items d ON d.id = h.download_dir",
            " LEFT JOIN read_at r ON r.dir = h.download_dir",
            " LEFT JOIN sub ON sub.root = h.download_dir",
            " LEFT JOIN items f ON f.id = sub.id AND f.kind <> 1",
            " WHERE h.status = 1 AND h.created_at < $1 AND (r.last_read IS NULL OR r.last_read < $1)",
            " ORDER BY h.created_at, h.id, f.path"
        );
        let rows: Vec<UnreadRow> =
            on!(self, pool => sqlx::query_as(SQL).bind(cutoff).fetch_all(pool).await?);
        let mut downloads: Vec<UnreadDownload> = Vec::new();
        for row in rows {
            let job = JobId(row.id);
            // Rows of one job are contiguous: the order puts h.id before f.path.
            let slot = match downloads.last_mut() {
                Some(last) if last.job == job => last,
                _ => {
                    downloads.push(UnreadDownload {
                        job,
                        created_at: row.created_at,
                        job_name: row.job_name,
                        category: row.category,
                        dir: ItemId(row.download_dir),
                        dir_path: row.dir_path,
                        last_read: row.last_read,
                        files: Vec::new(),
                    });
                    downloads.last_mut().expect("just pushed")
                }
            };
            if let (Some(id), Some(path)) = (row.file_id, row.file_path) {
                slot.files.push(UnreadFile {
                    id: ItemId(id),
                    path,
                    size: row.file_size.map(i64::cast_unsigned),
                });
            }
        }
        Ok(downloads)
    }

    /// When the unlinked-file cleanup first and last saw each file unlinked.
    pub async fn unlinked_records(&self) -> Result<Vec<UnlinkedRecord>, Error> {
        const SQL: &str = "SELECT item_id, first_seen_at, last_seen_at FROM unlinked_files";
        let rows: Vec<(Uuid, i64, i64)> =
            on!(self, pool => sqlx::query_as(SQL).fetch_all(pool).await?);
        Ok(rows
            .into_iter()
            .map(|(id, first_seen_at, last_seen_at)| UnlinkedRecord {
                id: ItemId(id),
                first_seen_at,
                last_seen_at,
            })
            .collect())
    }

    /// Records that a cleanup run at `at` saw `seen` unlinked, and forgets the record of
    /// every file not in `unlinked` (linked again, or back in history). A record last
    /// seen before `stale_before` starts over at `at`; one of a file in `unlinked` but not
    /// in `seen` is forgotten, so that file starts over when a run next sees it. One
    /// transaction.
    pub async fn note_unlinked(
        &self,
        unlinked: &[ItemId],
        seen: &[ItemId],
        at: i64,
        stale_before: i64,
    ) -> Result<(), Error> {
        let unlinked: std::collections::HashSet<Uuid> = unlinked.iter().map(|id| id.0).collect();
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let recorded: Vec<Uuid> = sqlx::query_scalar("SELECT item_id FROM unlinked_files")
                .fetch_all(&mut *tx)
                .await?;
            for id in recorded.into_iter().filter(|id| !unlinked.contains(id)) {
                sqlx::query("DELETE FROM unlinked_files WHERE item_id = $1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            let seen_ids: std::collections::HashSet<Uuid> = seen.iter().map(|id| id.0).collect();
            for id in unlinked.iter().filter(|id| !seen_ids.contains(id)) {
                sqlx::query("DELETE FROM unlinked_files WHERE item_id = $1 AND last_seen_at < $2")
                    .bind(id)
                    .bind(stale_before)
                    .execute(&mut *tx)
                    .await?;
            }
            for id in seen {
                sqlx::query(NOTE_UNLINKED)
                    .bind(id.0)
                    .bind(at)
                    .bind(stale_before)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
        Ok(())
    }

    /// Deletes file `id` like [`Db::delete_item`] if it still is one of
    /// [`Db::files_outside_history`] for `before`, and the cleanup run at `before` saw it
    /// unlinked after first seeing it at `seen_by` or earlier, checked in the same
    /// transaction. Returns whether it went.
    pub async fn delete_unlinked(
        &self,
        id: ItemId,
        before: i64,
        seen_by: i64,
    ) -> Result<bool, Error> {
        // History keeps a file through its download folder, any folder above it. A history
        // insert's foreign-key check share-locks that folder's row; SQLite has one writer.
        // The lock skips busy rows instead of waiting: other deletes lock a file before its
        // folder (removing the job folder it empties) or a folder before its files (the
        // cascade), so waiting in either order can deadlock. A file whose file or folder row
        // is busy stays, and its sighting stays for the next run.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const LOCK: &str = "WITH RECURSIVE up (id, parent_id) AS ( \
                SELECT id, parent_id FROM items WHERE id = $1 \
                UNION ALL SELECT p.id, p.parent_id FROM items p JOIN up ON p.id = up.parent_id), \
            locked AS (SELECT id FROM items WHERE id IN (SELECT id FROM up) \
                FOR UPDATE SKIP LOCKED) \
            SELECT (SELECT count(*) FROM locked) = (SELECT count(*) FROM up)";
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let still: Option<i32> = sqlx::query_scalar(STILL_OUTSIDE_HISTORY)
                .bind(id.0)
                .bind(before)
                .fetch_optional(pool)
                .await?;
            if still.is_none() {
                return Ok(false);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                let all: bool = sqlx::query_scalar(LOCK).bind(id.0).fetch_one(&mut *tx).await?;
                if !all {
                    // Roll back now: a dropped transaction only rolls back when its
                    // connection is next used, and until then its row locks make the
                    // next call's `SKIP LOCKED` see busy rows that nobody holds.
                    tx.rollback().await?;
                    return Ok(false);
                }
            }
            let still: Option<i32> = sqlx::query_scalar(STILL_OUTSIDE_HISTORY)
                .bind(id.0)
                .bind(before)
                .fetch_optional(&mut *tx)
                .await?;
            let seen: Option<i32> = sqlx::query_scalar(SEEN_UNLINKED)
                .bind(id.0)
                .bind(seen_by)
                .bind(before)
                .fetch_optional(&mut *tx)
                .await?;
            let removed = if still.is_some() && seen.is_some() {
                let removed = delete_subtree!(self, tx, id.0);
                tx.commit().await?;
                removed
            } else {
                tx.rollback().await?;
                0
            };
            removed > 0
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    /// Deletes folder `id` like [`Db::delete_item`] if no file is below it, checked in the
    /// same transaction. Returns whether it went.
    pub async fn delete_without_files(&self, id: ItemId) -> Result<bool, Error> {
        let deleted = on!(self, pool => {
            let holds: Option<i32> = sqlx::query_scalar(HOLDS_FILES)
                .bind(id.0)
                .fetch_optional(pool)
                .await?;
            if holds.is_some() {
                return Ok(false);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let holds: Option<i32> = sqlx::query_scalar(HOLDS_FILES)
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
            let removed = if holds.is_none() {
                let removed = delete_subtree!(self, tx, id.0);
                tx.commit().await?;
                removed
            } else {
                0
            };
            if removed > 0 {
                self.legacy_paths_changed();
                self.listing_changed(|| ListingChange::Tree);
            }
            holds.is_none()
        });
        if deleted {
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    /// Deletes `id` like [`Db::delete_item`] if its subtree still holds exactly `files`
    /// files, checked in the same transaction. Returns whether it went.
    pub async fn delete_item_holding(&self, id: ItemId, files: u64) -> Result<bool, Error> {
        // A child insert's foreign-key check share-locks its parent row, so locking every
        // folder in the subtree holds new files out; SQLite has one writer. READ COMMITTED
        // lets the count below see files committed while the lock waited.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const COUNT: &str = "WITH RECURSIVE sub (id) AS ( \
                SELECT id FROM items WHERE id = $1 \
                UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
            SELECT CAST(COUNT(*) AS BIGINT) FROM items \
            WHERE id IN (SELECT id FROM sub) AND kind <> $2";
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                sqlx::query(LOCK_SUBTREE).bind(id.0).execute(&mut *tx).await?;
            }
            let held: i64 = sqlx::query_scalar(COUNT)
                .bind(id.0)
                .bind(ItemKind::Directory as i16)
                .fetch_one(&mut *tx)
                .await?;
            let matches = held.cast_unsigned() == files;
            if matches {
                delete_subtree!(self, tx, id.0);
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            matches
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    /// Deletes `id` like [`Db::delete_item`] if it exists and no Arr owns it or anything
    /// below it, checked in the same transaction. Returns whether it went.
    pub async fn delete_unowned(&self, id: ItemId) -> Result<bool, Error> {
        Ok(self.unowned_delete(id, true, true, None).await? == UnownedDelete::Removed)
    }

    /// Deletes `id` (and its subtree when `recursive` is true) like [`Db::delete_unowned`],
    /// but never the folders above it, even when it leaves them empty: a client deleting a
    /// folder file by file still finds the folder for its last call. With `recursive = false`,
    /// a folder that still holds entries answers [`UnownedDelete::NotEmpty`] and nothing goes.
    /// When `forget_history` is set, removes that history row in the same transaction so the
    /// folder and its history go together.
    pub async fn delete_unowned_exact(
        &self,
        id: ItemId,
        recursive: bool,
        forget_history: Option<JobId>,
    ) -> Result<UnownedDelete, Error> {
        self.unowned_delete(id, false, recursive, forget_history)
            .await
    }

    async fn unowned_delete(
        &self,
        id: ItemId,
        climb: bool,
        recursive: bool,
        forget_history: Option<JobId>,
    ) -> Result<UnownedDelete, Error> {
        // SQLite has one writer; on PostgreSQL the subtree lock holds owner and child inserts
        // out. READ COMMITTED lets the check below see an owner or child committed while the
        // lock waited.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        // `1` when an Arr owns `$1` or anything below it, `0` when none does; no row when
        // `$1` does not exist.
        const CHECK_RECURSIVE: &str = "WITH RECURSIVE sub (id) AS ( \
                SELECT id FROM items WHERE id = $1 \
                UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
            SELECT CASE WHEN EXISTS (SELECT 1 FROM arr_owners o JOIN sub ON o.item_id = sub.id) \
                THEN 1 ELSE 0 END FROM items WHERE id = $1";
        // Same as `CHECK_RECURSIVE`, plus `2` when `$1` still has a direct child (`rmdir`).
        const CHECK_EXACT: &str = "WITH RECURSIVE sub (id) AS ( \
                SELECT id FROM items WHERE id = $1 \
                UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
            SELECT CASE \
                WHEN EXISTS (SELECT 1 FROM arr_owners o JOIN sub ON o.item_id = sub.id) THEN 1 \
                WHEN EXISTS (SELECT 1 FROM items WHERE parent_id = $1) THEN 2 \
                ELSE 0 \
            END FROM items WHERE id = $1";
        let check = if recursive {
            CHECK_RECURSIVE
        } else {
            CHECK_EXACT
        };
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let (outcome, forgot_history) = on!(self, pool => {
            let code: Option<i32> = sqlx::query_scalar(check)
                .bind(id.0)
                .fetch_optional(pool)
                .await?;
            if code != Some(0) {
                return Ok(UnownedDelete::from_code(code));
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                sqlx::query(LOCK_SUBTREE).bind(id.0).execute(&mut *tx).await?;
            }
            let code: Option<i32> = sqlx::query_scalar(check)
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
            let mut forgot_history = false;
            if code == Some(0) {
                delete_subtree!(self, tx, id.0, climb = climb);
                if let Some(job) = forget_history {
                    let blob: Option<Option<Uuid>> =
                        sqlx::query_scalar("DELETE FROM history WHERE id = $1 RETURNING nzb_blob")
                            .bind(job.0)
                            .fetch_optional(&mut *tx)
                            .await?;
                    if let Some(blob) = blob {
                        forgot_history = true;
                        if let Some(blob) = blob {
                            release_nzb!(self, tx, blob);
                        }
                    }
                }
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            (UnownedDelete::from_code(code), forgot_history)
        });
        if outcome == UnownedDelete::Removed {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            if forgot_history {
                self.listing_changed(|| ListingChange::Completed);
            }
            self.notify(Change::History);
        }
        Ok(outcome)
    }

    /// Deletes the history row of job `job` together with its download directory `dir` and
    /// the subtree below it — content and history go as one, so a later play imports the
    /// job again as new — if the job is still there and no Arr owns anything below `dir`,
    /// both checked in the same transaction. Returns whether it went.
    pub async fn delete_unread(&self, job: JobId, dir: ItemId) -> Result<bool, Error> {
        // Like delete_unowned: an owner insert's foreign-key check share-locks the item
        // row; SQLite has one writer, and READ COMMITTED lets the recheck below see an
        // owner committed while the lock waited.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const LOCK: &str = "SELECT 1 FROM items WHERE id = $1 FOR UPDATE";
        const STILL_UNREAD: &str = concat!(
            "WITH RECURSIVE sub (id) AS (",
            "SELECT id FROM items WHERE id = $2",
            " UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id",
            ") ",
            "SELECT 1 FROM history h WHERE h.id = $1 AND h.download_dir = $2",
            " AND NOT EXISTS (SELECT 1 FROM arr_owners WHERE item_id IN (SELECT id FROM sub))"
        );
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let still: Option<i32> = sqlx::query_scalar(STILL_UNREAD)
                .bind(job.0)
                .bind(dir.0)
                .fetch_optional(pool)
                .await?;
            if still.is_none() {
                return Ok(false);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                sqlx::query(LOCK).bind(dir.0).execute(&mut *tx).await?;
            }
            let still: Option<i32> = sqlx::query_scalar(STILL_UNREAD)
                .bind(job.0)
                .bind(dir.0)
                .fetch_optional(&mut *tx)
                .await?;
            if still.is_some() {
                let blob: Option<Option<Uuid>> =
                    sqlx::query_scalar("DELETE FROM history WHERE id = $1 RETURNING nzb_blob")
                        .bind(job.0)
                        .fetch_optional(&mut *tx)
                        .await?;
                if let Some(Some(blob)) = blob {
                    release_nzb!(self, tx, blob);
                }
                delete_subtree!(self, tx, dir.0);
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            still.is_some()
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.listing_changed(|| ListingChange::Completed);
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    /// Deletes one batch of the empty folders below `/content/<category>` created before
    /// `before` that no download in history holds, and the folders that leaves empty up to
    /// their job folder. Returns how many folders went; 0 once none is left.
    pub async fn delete_empty_dirs(&self, before: i64) -> Result<u64, Error> {
        let removed = on!(self, pool => {
            let any: Vec<Uuid> = sqlx::query_scalar(EMPTY_DIRS_OUTSIDE_HISTORY)
                .bind(before)
                .fetch_all(pool)
                .await?;
            if any.is_empty() {
                return Ok(0);
            }
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let dirs: Vec<Uuid> = sqlx::query_scalar(EMPTY_DIRS_OUTSIDE_HISTORY)
                .bind(before)
                .fetch_all(&mut *tx)
                .await?;
            let mut removed = 0;
            for &dir in &dirs {
                removed += delete_subtree!(self, tx, dir);
            }
            tx.commit().await?;
            removed
        });
        if removed > 0 {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(removed)
    }

    /// Records a qualifying external read of file `id` at `at_ms`, at most once a day:
    /// a stamp less than a day older than `at_ms`, or newer, stays. Returns the stamp the
    /// file has now, or `None` when it is gone or a folder.
    pub async fn note_external_read(&self, id: ItemId, at_ms: i64) -> Result<Option<i64>, Error> {
        // Only a row that changes is updated, so an unchanged one fires no transfer trigger.
        const NOTE: &str = "UPDATE items SET last_read_at = $2 \
            WHERE id = $1 AND kind <> 1 AND (last_read_at IS NULL OR last_read_at <= $3) \
            RETURNING last_read_at";
        const CURRENT: &str = "SELECT last_read_at FROM items WHERE id = $1 AND kind <> 1";
        on!(self, pool => {
            let noted: Option<Option<i64>> = sqlx::query_scalar(NOTE)
                .bind(id.0)
                .bind(at_ms)
                .bind(at_ms.saturating_sub(DAY_MS))
                .fetch_optional(pool)
                .await?;
            if let Some(stamp) = noted {
                return Ok(stamp);
            }
            // The outer option is whether the file exists; the inner one is SQL NULL.
            let current: Option<Option<i64>> = sqlx::query_scalar(CURRENT)
                .bind(id.0)
                .fetch_optional(pool)
                .await?;
            Ok(current.flatten())
        })
    }

    /// Published downloads that finished at `cutoff` or earlier, oldest first; see
    /// [`UnreadRoot`]. Their files, owners and reads are checked one download at a time
    /// with [`Db::unread_members`].
    pub async fn unread_roots(&self, cutoff: i64) -> Result<Vec<UnreadRoot>, Error> {
        const SQL: &str = unread_roots!("");
        let rows: Vec<UnreadRootRow> = on!(self, pool => sqlx::query_as(SQL)
            .bind(ItemId::CONTENT.0)
            .bind(cutoff)
            .fetch_all(pool)
            .await?);
        Ok(rows.into_iter().map(unread_root).collect())
    }

    /// Every item of `root`'s tree, the folder included, in id order.
    pub async fn unread_members(&self, root: &UnreadRoot) -> Result<Vec<UnreadMember>, Error> {
        let rows: Vec<UnreadMemberRow> = on!(self, pool => sqlx::query_as(UNREAD_MEMBERS)
            .bind(root.dir.0)
            .bind(root.job.0)
            .fetch_all(pool)
            .await?);
        Ok(rows.into_iter().map(unread_member).collect())
    }

    /// Deletes download `root` with its completed history row and every item below it, if,
    /// checked in the same transaction, it is still `root` for `cutoff`, its tree is
    /// exactly `expected` (ids and paths), no member has an owner or another job's history,
    /// and no file was read after `cutoff` less a day. Returns whether it went.
    pub async fn delete_unread_download(
        &self,
        root: &UnreadRoot,
        expected: &[UnreadMember],
        cutoff: i64,
    ) -> Result<bool, Error> {
        // As in `delete_unlinked`: locking every row of the tree holds out new children,
        // owners and history rows that would reference it, and busy rows skip the download
        // instead of waiting. SQLite has one writer.
        const ISOLATION: &str = "SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
        const LOCK: &str = "WITH RECURSIVE sub (id) AS ( \
                SELECT id FROM items WHERE id = $1 \
                UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id), \
            locked AS (SELECT id FROM items WHERE id IN (SELECT id FROM sub) \
                FOR UPDATE SKIP LOCKED) \
            SELECT (SELECT count(*) FROM locked) = (SELECT count(*) FROM sub)";
        const ROOT: &str = unread_roots!("AND d.id = $3");
        const DELETE_HISTORY: &str = "DELETE FROM history \
            WHERE id = $1 AND download_dir = $2 AND status = 1 RETURNING nzb_blob";
        let read_by = cutoff.saturating_sub(DAY_MS);
        let postgres = matches!(self.pool, Pool::Postgres(_));
        let deleted = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            if postgres {
                sqlx::query(ISOLATION).execute(&mut *tx).await?;
                let all: bool = sqlx::query_scalar(LOCK)
                    .bind(root.dir.0)
                    .fetch_one(&mut *tx)
                    .await?;
                if !all {
                    // Roll back now: a dropped transaction only rolls back when its
                    // connection is next used, and until then its row locks make the
                    // next call's `SKIP LOCKED` see busy rows that nobody holds.
                    tx.rollback().await?;
                    return Ok(false);
                }
            }
            let now: Option<UnreadRootRow> = sqlx::query_as(ROOT)
                .bind(ItemId::CONTENT.0)
                .bind(cutoff)
                .bind(root.dir.0)
                .fetch_optional(&mut *tx)
                .await?;
            if now.map(unread_root).as_ref() != Some(root) {
                tx.rollback().await?;
                return Ok(false);
            }
            let members: Vec<UnreadMemberRow> = sqlx::query_as(UNREAD_MEMBERS)
                .bind(root.dir.0)
                .bind(root.job.0)
                .fetch_all(&mut *tx)
                .await?;
            let members: Vec<UnreadMember> = members.into_iter().map(unread_member).collect();
            let same = members.len() == expected.len()
                && members
                    .iter()
                    .zip(expected)
                    .all(|(m, e)| m.id == e.id && m.path == e.path);
            let free = members.iter().all(|m| {
                !m.owned && !m.other_history && m.read_ms.is_none_or(|ms| ms <= read_by)
            });
            if !same || !free || members.iter().all(|m| m.is_dir) {
                tx.rollback().await?;
                return Ok(false);
            }
            // Pruned history leaves no row, which is normal.
            let blob: Option<Option<Uuid>> = sqlx::query_scalar(DELETE_HISTORY)
                .bind(root.job.0)
                .bind(root.dir.0)
                .fetch_optional(&mut *tx)
                .await?;
            if delete_subtree!(self, tx, root.dir.0) == 0 {
                tx.rollback().await?;
                return Ok(false);
            }
            if let Some(Some(blob)) = blob {
                release_nzb!(self, tx, blob);
            }
            tx.commit().await?;
            true
        });
        if deleted {
            self.legacy_paths_changed();
            self.listing_changed(|| ListingChange::Tree);
            self.notify(Change::History);
        }
        Ok(deleted)
    }

    pub async fn blob(&self, id: BlobId) -> Result<Option<Vec<u8>>, Error> {
        Ok(
            on!(self, pool => sqlx::query_scalar("SELECT data FROM blobs WHERE id = $1")
            .bind(id.0)
            .fetch_optional(pool)
            .await?),
        )
    }

    /// A blob's bytes with the generation every write of them advances.
    pub async fn blob_with_generation(&self, id: BlobId) -> Result<Option<(i64, Vec<u8>)>, Error> {
        Ok(
            on!(self, pool => sqlx::query_as("SELECT generation, data FROM blobs WHERE id = $1")
            .bind(id.0)
            .fetch_optional(pool)
            .await?),
        )
    }

    /// The metadata blob `item` links to now, with its generation.
    pub async fn item_meta_generation(&self, item: ItemId) -> Result<Option<(BlobId, i64)>, Error> {
        let row: Option<(Uuid, i64)> = on!(self, pool => sqlx::query_as(
            "SELECT b.id, b.generation FROM items i JOIN blobs b ON b.id = i.meta_blob WHERE i.id = $1")
            .bind(item.0)
            .fetch_optional(pool)
            .await?);
        Ok(row.map(|(id, generation)| (BlobId(id), generation)))
    }

    /// Replaces a blob's bytes, e.g. after health checks record missing segments.
    pub async fn update_blob(&self, id: BlobId, data: &[u8]) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("UPDATE blobs SET data = $2, generation = generation + 1 WHERE id = $1")
                .bind(id.0)
                .bind(data)
                .execute(pool)
                .await?;
        });
        self.blob_epoch.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Replaces a blob's bytes only while it is still at `generation`, so a write
    /// computed from older bytes never replaces a newer one. `false` when it changed.
    pub async fn update_blob_if(
        &self,
        id: BlobId,
        generation: i64,
        data: &[u8],
    ) -> Result<bool, Error> {
        let updated = on!(self, pool => sqlx::query(
            "UPDATE blobs SET data = $2, generation = generation + 1 WHERE id = $1 AND generation = $3")
            .bind(id.0)
            .bind(data)
            .bind(generation)
            .execute(pool)
            .await?
            .rows_affected());
        if updated == 0 {
            return Ok(false);
        }
        self.blob_epoch.fetch_add(1, Ordering::Release);
        Ok(true)
    }

    /// Changes after blob updates or repair publication in this process. Cached metadata
    /// and health observations must be refreshed when their epoch changes.
    pub fn blob_epoch(&self) -> u64 {
        self.blob_epoch.load(Ordering::Acquire)
    }

    /// Changes after repair patches are published or evicted in this process.
    pub fn repair_epoch(&self) -> u64 {
        self.repair_epoch.load(Ordering::Acquire)
    }

    /// Changes after `legacy_paths` rows are imported or items are deleted in this process;
    /// listing changes that leave `legacy_paths` alone do not move it, so a busy install
    /// never makes a cache keyed on it start over.
    pub fn legacy_epoch(&self) -> u64 {
        self.legacy_epoch.load(Ordering::Acquire)
    }

    /// Keep an observed repair catalog stable, or decline while a writer is pending.
    pub fn repair_observation(&self, epoch: u64) -> Option<tokio::sync::RwLockReadGuard<'_, ()>> {
        let stable = self.repair_commits.try_read().ok()?;
        (epoch == self.repair_epoch()).then_some(stable)
    }

    /// Every stored config entry as `(key, value)`.
    pub async fn config(&self) -> Result<Vec<(String, String)>, Error> {
        Ok(
            on!(self, pool => sqlx::query_as("SELECT key, value FROM config ORDER BY key")
            .fetch_all(pool)
            .await?),
        )
    }

    /// Upserts `set` and deletes `remove` in one transaction.
    pub async fn write_config(&self, set: &[(&str, &str)], remove: &[&str]) -> Result<(), Error> {
        self.config_write(set, remove, false).await
    }

    /// [`write_config`](Self::write_config), durable once it returns. Other SQLite
    /// commits use `synchronous=NORMAL`, which a power loss can roll back; this one
    /// syncs the WAL. PostgreSQL commits it with `synchronous_commit` on.
    pub async fn write_config_durable(
        &self,
        set: &[(&str, &str)],
        remove: &[&str],
    ) -> Result<(), Error> {
        self.config_write(set, remove, true).await
    }

    /// Reads and updates `key` in `config` inside one write transaction, so two writers
    /// never overwrite each other's change. Returns `false`, without inserting, when `key`
    /// is absent or `update` declines to change it.
    pub async fn update_config_entry(
        &self,
        key: &str,
        update: impl FnOnce(&str) -> Option<String>,
    ) -> Result<bool, Error> {
        let read = match self.pool {
            Pool::Postgres(_) => "SELECT value FROM config WHERE key = $1 FOR UPDATE",
            Pool::Sqlite(_) => "SELECT value FROM config WHERE key = $1",
        };
        on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let current: Option<String> = sqlx::query_scalar(read)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
            let Some(next) = current.as_deref().and_then(update) else {
                tx.rollback().await?;
                return Ok(false);
            };
            sqlx::query("UPDATE config SET value = $2 WHERE key = $1")
                .bind(key)
                .bind(&next)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(true)
        })
    }

    async fn config_write(
        &self,
        set: &[(&str, &str)],
        remove: &[&str],
        durable: bool,
    ) -> Result<(), Error> {
        let postgres = matches!(self.pool, Pool::Postgres(_));
        on!(self, pool => {
            // Never return a connection with a changed durability setting to the pool,
            // including when this future is cancelled before COMMIT.
            let mut conn = pool.acquire().await?;
            if durable && !postgres {
                conn.close_on_drop();
                sqlx::query("PRAGMA synchronous = FULL").execute(&mut *conn).await?;
            }
            let mut tx = sqlx::Connection::begin(&mut *conn).await?;
            if durable && postgres {
                sqlx::query("SET LOCAL synchronous_commit = on").execute(&mut *tx).await?;
            }
            for (key, value) in set {
                sqlx::query(
                    "INSERT INTO config (key, value) VALUES ($1, $2) \
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                )
                .bind(*key)
                .bind(*value)
                .execute(&mut *tx)
                .await?;
            }
            for key in remove {
                sqlx::query("DELETE FROM config WHERE key = $1").bind(*key).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
        Ok(())
    }

    /// The admin login as `(username, password_hash)`.
    pub async fn admin(&self) -> Result<Option<(String, String)>, Error> {
        let sql = "SELECT username, password_hash FROM accounts WHERE kind = $1";
        Ok(on!(self, pool => sqlx::query_as(sql).bind(ADMIN).fetch_optional(pool).await?))
    }

    /// Creates the admin login unless one exists; `false` if one did.
    pub async fn create_admin(&self, username: &str, password_hash: &str) -> Result<bool, Error> {
        let sql = "INSERT INTO accounts (kind, username, password_hash) VALUES ($1, $2, $3) \
                   ON CONFLICT DO NOTHING";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(ADMIN)
            .bind(username)
            .bind(password_hash)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    pub async fn set_admin(&self, username: &str, password_hash: &str) -> Result<(), Error> {
        let sql = "UPDATE accounts SET username = $2, password_hash = $3 WHERE kind = $1";
        on!(self, pool => sqlx::query(sql)
            .bind(ADMIN)
            .bind(username)
            .bind(password_hash)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(())
    }

    /// All accounts as `(username, password_hash, role)`, admin first.
    pub async fn accounts(&self) -> Result<Vec<(String, String, Role)>, Error> {
        let sql = "SELECT username, password_hash, role FROM accounts ORDER BY kind, username";
        let rows: Vec<(String, String, i16)> =
            on!(self, pool => sqlx::query_as(sql).fetch_all(pool).await?);
        rows.into_iter()
            .map(|(username, hash, role)| Role::try_from(role).map(|role| (username, hash, role)))
            .collect()
    }

    /// Creates an additional sign-in account (kind = 1) unless the username is taken;
    /// `false` if it was. The single admin (kind = 0) is never touched here.
    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: Role,
    ) -> Result<bool, Error> {
        let sql = "INSERT INTO accounts (kind, username, password_hash, role) \
                   VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(USER)
            .bind(username)
            .bind(password_hash)
            .bind(role as i16)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// Deletes an additional account (kind = 1) by username; `false` when there is none,
    /// so the admin login can never be removed this way.
    pub async fn delete_user(&self, username: &str) -> Result<bool, Error> {
        let sql = "DELETE FROM accounts WHERE kind = $1 AND username = $2";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(USER)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// Sets the password of an additional account (kind = 1); `false` when there is none.
    pub async fn set_user_password(
        &self,
        username: &str,
        password_hash: &str,
    ) -> Result<bool, Error> {
        let sql = "UPDATE accounts SET password_hash = $2 WHERE kind = $1 AND username = $3";
        let done = on!(self, pool => sqlx::query(sql)
            .bind(USER)
            .bind(password_hash)
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done == 1)
    }

    /// Why a guarded write left `id` alone.
    pub(crate) async fn why_unchanged(&self, id: ItemId) -> Result<Guarded, Error> {
        let exists: Option<i32> = on!(self, pool => sqlx::query_scalar(
            "SELECT 1 FROM items WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(pool)
        .await?);
        Ok(if exists.is_some() {
            Guarded::LeftState
        } else {
            Guarded::NotFound
        })
    }

    /// Records that Arr `instance` imported `item` as its library file `file_id` at `path`.
    pub async fn record_owner(
        &self,
        instance: Uuid,
        item: ItemId,
        file_id: Option<i64>,
        path: &str,
        job: Option<JobId>,
    ) -> Result<(), Error> {
        let sql = "INSERT INTO arr_owners (instance_id, item_id, file_id, path, job_id) \
                   VALUES ($1, $2, $3, $4, $5) ON CONFLICT (instance_id, item_id) DO UPDATE \
                   SET file_id = excluded.file_id, path = excluded.path, job_id = excluded.job_id";
        on!(self, pool => {
            sqlx::query(sql)
                .bind(instance)
                .bind(item.0)
                .bind(file_id)
                .bind(path)
                .bind(job.map(|j| j.0))
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// Forgets the files of Arr `instance` matching `which`; returns their items no Arr
    /// owns anymore.
    pub async fn forget_owners(
        &self,
        instance: Uuid,
        which: &OwnedFile,
    ) -> Result<Vec<ItemId>, Error> {
        const BY_FILE: &str = "DELETE FROM arr_owners WHERE instance_id = $1 \
                               AND (file_id = $2 OR (file_id IS NULL AND path = $3)) \
                               RETURNING item_id";
        const BY_PATH: &str = "DELETE FROM arr_owners WHERE instance_id = $1 AND path = $2 \
                               RETURNING item_id";
        const BY_UNDER: &str = "DELETE FROM arr_owners WHERE instance_id = $1 \
                                AND substr(path, 1, length($2)) = $2 RETURNING item_id";
        let unowned = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let items: Vec<Uuid> = match which {
                OwnedFile::File { id, path } => sqlx::query_scalar(BY_FILE)
                    .bind(instance)
                    .bind(*id)
                    .bind(path.as_str())
                    .fetch_all(&mut *tx)
                    .await?,
                OwnedFile::Path(p) => sqlx::query_scalar(BY_PATH)
                    .bind(instance)
                    .bind(p.as_str())
                    .fetch_all(&mut *tx)
                    .await?,
                OwnedFile::Under(p) => sqlx::query_scalar(BY_UNDER)
                    .bind(instance)
                    .bind(under(p))
                    .fetch_all(&mut *tx)
                    .await?,
            };
            let mut unowned = Vec::new();
            for item in items {
                let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM arr_owners WHERE item_id = $1")
                    .bind(item)
                    .fetch_one(&mut *tx)
                    .await?;
                if left == 0 {
                    unowned.push(ItemId(item));
                }
            }
            tx.commit().await?;
            unowned
        });
        Ok(unowned)
    }

    /// Clears the Arr file id on `file_id` while keeping its ownership and path, after an
    /// in-place override replaced the id without removing the file on disk; returns whether
    /// an owner held it.
    pub async fn clear_owner_file(&self, instance: Uuid, file_id: i64) -> Result<bool, Error> {
        let sql = "UPDATE arr_owners SET file_id = NULL WHERE instance_id = $1 AND file_id = $2";
        let cleared = on!(self, pool => {
            sqlx::query(sql)
                .bind(instance)
                .bind(file_id)
                .execute(pool)
                .await?
                .rows_affected()
        });
        Ok(cleared > 0)
    }

    /// Moves the file of Arr `instance` from `previous` to `path`. A `file_id` matches its
    /// owner, or else an owner at `previous` whose file id was cleared. That owner keeps no
    /// file id: only a lookup that checks the Arr's import history may give it the new one,
    /// since another download may have imported the file now at its path.
    pub async fn rename_owner(
        &self,
        instance: Uuid,
        file_id: Option<i64>,
        previous: &str,
        path: &str,
    ) -> Result<(), Error> {
        // One statement, so the cleared owner moves only while no owner holds the id.
        const BY_FILE: &str = "UPDATE arr_owners SET path = $4 \
                               WHERE instance_id = $1 AND (file_id = $2 OR (file_id IS NULL \
                               AND path = $3 AND NOT EXISTS (SELECT 1 FROM arr_owners o \
                               WHERE o.instance_id = $1 AND o.file_id = $2)))";
        const BY_PATH: &str =
            "UPDATE arr_owners SET path = $3 WHERE instance_id = $1 AND path = $2";
        on!(self, pool => {
            match file_id {
                Some(id) => sqlx::query(BY_FILE).bind(instance).bind(id).bind(previous).bind(path),
                None => sqlx::query(BY_PATH).bind(instance).bind(previous).bind(path),
            }
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// The Arr instances that own `item`.
    pub async fn owner_instances(&self, item: ItemId) -> Result<Vec<Uuid>, Error> {
        let sql = "SELECT instance_id FROM arr_owners WHERE item_id = $1";
        Ok(on!(self, pool => sqlx::query_scalar(sql).bind(item.0).fetch_all(pool).await?))
    }

    /// The download each Arr instance recorded for `item`, where it sent one.
    pub async fn owner_jobs(&self, item: ItemId) -> Result<Vec<(Uuid, JobId)>, Error> {
        let sql = "SELECT instance_id, job_id FROM arr_owners \
                   WHERE item_id = $1 AND job_id IS NOT NULL";
        let rows: Vec<(Uuid, Uuid)> =
            on!(self, pool => sqlx::query_as(sql).bind(item.0).fetch_all(pool).await?);
        Ok(rows.into_iter().map(|(i, j)| (i, JobId(j))).collect())
    }

    /// The id of Arr `instance`'s file that is `item`, where it sent one.
    pub async fn owner_file(&self, instance: Uuid, item: ItemId) -> Result<Option<i64>, Error> {
        let sql = "SELECT file_id FROM arr_owners WHERE instance_id = $1 AND item_id = $2";
        let id: Option<Option<i64>> = on!(self, pool => sqlx::query_scalar(sql)
            .bind(instance)
            .bind(item.0)
            .fetch_optional(pool)
            .await?);
        Ok(id.flatten())
    }

    /// Every file Arr `instance` owns.
    pub async fn owners(&self, instance: Uuid) -> Result<Vec<ArrOwner>, Error> {
        let sql = "SELECT item_id, file_id, path FROM arr_owners WHERE instance_id = $1";
        let rows: Vec<(Uuid, Option<i64>, String)> =
            on!(self, pool => sqlx::query_as(sql).bind(instance).fetch_all(pool).await?);
        Ok(rows
            .into_iter()
            .map(|(item, file_id, path)| ArrOwner {
                item: ItemId(item),
                file_id,
                path,
            })
            .collect())
    }

    /// Forgets exactly `owner` of Arr `instance`, unless it changed since it was read.
    /// Returns its item when no Arr owns it anymore.
    pub async fn forget_owner(
        &self,
        instance: Uuid,
        owner: &ArrOwner,
    ) -> Result<Option<ItemId>, Error> {
        let sql = "DELETE FROM arr_owners WHERE instance_id = $1 AND item_id = $2 \
                   AND file_id IS NOT DISTINCT FROM $3 AND path = $4";
        let unowned = on!(self, pool => {
            let mut tx = pool.begin_with(self.begin_write()).await?;
            let gone = sqlx::query(sql)
                .bind(instance)
                .bind(owner.item.0)
                .bind(owner.file_id)
                .bind(&owner.path)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM arr_owners WHERE item_id = $1")
                .bind(owner.item.0)
                .fetch_one(&mut *tx)
                .await?;
            tx.commit().await?;
            gone > 0 && left == 0
        });
        Ok(unowned.then_some(owner.item))
    }

    /// Gives `owner` of Arr `instance` library file id `file_id`, unless it changed since
    /// it was read.
    pub async fn refile_owner(
        &self,
        instance: Uuid,
        owner: &ArrOwner,
        file_id: i64,
    ) -> Result<(), Error> {
        let sql = "UPDATE arr_owners SET file_id = $5 WHERE instance_id = $1 AND item_id = $2 \
                   AND file_id IS NOT DISTINCT FROM $3 AND path = $4";
        on!(self, pool => {
            sqlx::query(sql)
                .bind(instance)
                .bind(owner.item.0)
                .bind(owner.file_id)
                .bind(&owner.path)
                .bind(file_id)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// Every Arr file that is `item`, with its instance.
    pub async fn item_owners(&self, item: ItemId) -> Result<Vec<(Uuid, ArrOwner)>, Error> {
        let sql = "SELECT instance_id, file_id, path FROM arr_owners WHERE item_id = $1";
        let rows: Vec<(Uuid, Option<i64>, String)> =
            on!(self, pool => sqlx::query_as(sql).bind(item.0).fetch_all(pool).await?);
        Ok(rows
            .into_iter()
            .map(|(instance, file_id, path)| {
                (
                    instance,
                    ArrOwner {
                        item,
                        file_id,
                        path,
                    },
                )
            })
            .collect())
    }

    /// Moves Arr `instance`'s file that is `item` from `from` to `to`, waiting for a new
    /// file id when `pending`. Does nothing when it is no longer at `from`.
    pub async fn move_owner(
        &self,
        instance: Uuid,
        item: ItemId,
        from: &str,
        to: &str,
        pending: bool,
    ) -> Result<(), Error> {
        let sql = "UPDATE arr_owners SET path = $4, remap_pending = $5 \
                   WHERE instance_id = $1 AND item_id = $2 AND path = $3";
        on!(self, pool => {
            sqlx::query(sql)
                .bind(instance)
                .bind(item.0)
                .bind(from)
                .bind(to)
                .bind(pending)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// Gives Arr `instance`'s file that is `item` the id its rescan gave it.
    pub async fn settle_owner(
        &self,
        instance: Uuid,
        item: ItemId,
        file_id: i64,
    ) -> Result<(), Error> {
        let sql = "UPDATE arr_owners SET file_id = $3, remap_pending = FALSE \
                   WHERE instance_id = $1 AND item_id = $2";
        on!(self, pool => {
            sqlx::query(sql)
                .bind(instance)
                .bind(item.0)
                .bind(file_id)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// How many Arr files wait for a new file id, of `instance` or of any.
    pub async fn remap_pending(&self, instance: Option<Uuid>) -> Result<u64, Error> {
        let sql = "SELECT COUNT(*) FROM arr_owners WHERE remap_pending \
                   AND ($1 IS NULL OR instance_id = $1)";
        let n: i64 =
            on!(self, pool => sqlx::query_scalar(sql).bind(instance).fetch_one(pool).await?);
        Ok(n.cast_unsigned())
    }

    /// Whether an Arr file that is `item` waits for a new file id.
    pub async fn item_remap_pending(&self, item: ItemId) -> Result<bool, Error> {
        let sql = "SELECT 1 FROM arr_owners WHERE item_id = $1 AND remap_pending LIMIT 1";
        let found: Option<i32> =
            on!(self, pool => sqlx::query_scalar(sql).bind(item.0).fetch_optional(pool).await?);
        Ok(found.is_some())
    }

    /// Stores a webhook delivery from Arr `instance` until it is applied.
    pub async fn push_arr_event(&self, instance: Uuid, body: &[u8]) -> Result<(), Error> {
        let sql = "INSERT INTO arr_events (id, instance_id, body) VALUES ($1, $2, $3)";
        on!(self, pool => {
            sqlx::query(sql)
                .bind(Uuid::now_v7())
                .bind(instance)
                .bind(body)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// The oldest stored delivery as `(id, instance, body)`.
    pub async fn next_arr_event(&self) -> Result<Option<(Uuid, Uuid, Vec<u8>)>, Error> {
        let sql = "SELECT id, instance_id, body FROM arr_events ORDER BY id LIMIT 1";
        Ok(on!(self, pool => sqlx::query_as(sql).fetch_optional(pool).await?))
    }

    pub async fn drop_arr_event(&self, id: Uuid) -> Result<(), Error> {
        on!(self, pool => {
            sqlx::query("DELETE FROM arr_events WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// One page of items under `/content` matching `q`, directories first, and how many
    /// match in total.
    pub async fn files(&self, q: &FileQuery<'_>) -> Result<(Vec<FileRow>, u64), Error> {
        // The page is chosen first, so only its rows look up their latest check.
        macro_rules! sql {
            ($order:literal) => {
                concat!(
                    "SELECT i.*, h.created_at AS h_created_at, h.result AS h_result, \
                     h.repair AS h_repair, h.message AS h_message FROM (\
                     SELECT i.id, i.parent_id, i.name, i.path, i.kind, i.size, i.meta_blob, \
                     i.nzb_blob, i.created_at, i.release_date, i.health_state, i.encrypted, \
                     i.pinned, i.last_health_check, i.next_health_check, i.name_folded ",
                    file_filter!(),
                    " ORDER BY CASE WHEN i.kind = 1 THEN 0 ELSE 1 END, ",
                    $order,
                    " LIMIT $14 OFFSET $15) i LEFT JOIN health_checks h ON h.id = ",
                    latest_check!("i.id"),
                    " ORDER BY CASE WHEN i.kind = 1 THEN 0 ELSE 1 END, ",
                    $order
                )
            };
        }
        let sql = match (q.sort, q.descending) {
            (FileSort::Name, false) => sql!("i.name_folded, i.id"),
            (FileSort::Name, true) => sql!("i.name_folded DESC, i.id DESC"),
            (FileSort::Size, false) => sql!("COALESCE(i.size, 0), i.id"),
            (FileSort::Size, true) => sql!("COALESCE(i.size, 0) DESC, i.id DESC"),
            (FileSort::Added, false) => sql!("i.created_at, i.id"),
            (FileSort::Added, true) => sql!("i.created_at DESC, i.id DESC"),
        };
        let search = q.search.map(|s| format!("%{}%", like_escape(&fold(s))));
        let category = q.category.map(|c| format!("/content/{}/%", like_escape(c)));
        let count_sql = concat!("SELECT COUNT(*) ", file_filter!());
        let (rows, total): (Vec<FileRowRaw>, i64) = on!(self, pool => {
            let rows = bind_file_filter!(sqlx::query_as(sql), q, search, category)
                .bind(q.limit)
                .bind(q.offset)
                .fetch_all(pool)
                .await?;
            let total = bind_file_filter!(sqlx::query_scalar(count_sql), q, search, category)
                .fetch_one(pool)
                .await?;
            (rows, total)
        });
        let rows = rows
            .into_iter()
            .map(FileRow::try_from)
            .collect::<Result<_, _>>()?;
        Ok((rows, total.cast_unsigned()))
    }

    /// The newest `limit` health checks of `item`, newest first.
    pub async fn item_checks(&self, item: ItemId, limit: i64) -> Result<Vec<HealthCheck>, Error> {
        type Row = (i64, String, i16, i16, Option<String>);
        let sql = "SELECT created_at, path, result, repair, message FROM health_checks \
                   WHERE item_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2";
        let rows: Vec<Row> =
            on!(self, pool => sqlx::query_as(sql).bind(item.0).bind(limit).fetch_all(pool).await?);
        rows.into_iter()
            .map(|(created_at, path, result, repair, message)| {
                Ok(HealthCheck {
                    created_at,
                    item_id: item,
                    path,
                    result: health_result(result)?,
                    repair: repair_action(repair)?,
                    message,
                })
            })
            .collect()
    }

    /// What deleting `id` removes: its subtree's files, directories and file bytes.
    pub async fn subtree_stats(&self, id: ItemId) -> Result<SubtreeStats, Error> {
        let sql = "WITH RECURSIVE sub (id) AS ( \
                SELECT id FROM items WHERE id = $1 \
                UNION ALL SELECT i.id FROM items i JOIN sub ON i.parent_id = sub.id) \
            SELECT CAST(COALESCE(SUM(CASE WHEN kind = $2 THEN 0 ELSE 1 END), 0) AS BIGINT), \
                CAST(COALESCE(SUM(CASE WHEN kind = $2 THEN 1 ELSE 0 END), 0) AS BIGINT), \
                CAST(COALESCE(SUM(size), 0) AS BIGINT) \
            FROM items WHERE id IN (SELECT id FROM sub)";
        let (files, directories, bytes): (i64, i64, i64) = on!(self, pool => sqlx::query_as(sql)
            .bind(id.0)
            .bind(ItemKind::Directory as i16)
            .fetch_one(pool)
            .await?);
        Ok(SubtreeStats {
            files: files.cast_unsigned(),
            directories: directories.cast_unsigned(),
            bytes: bytes.cast_unsigned(),
        })
    }

    /// Files in the library: count, total and largest size, and how many were added since
    /// `added_since` (Unix milliseconds).
    pub async fn catalogue(&self, added_since: i64) -> Result<Catalogue, Error> {
        let sql = "SELECT CAST(COUNT(*) AS BIGINT), CAST(COALESCE(SUM(size), 0) AS BIGINT), \
                CAST(COALESCE(MAX(size), 0) AS BIGINT), \
                CAST(COALESCE(SUM(CASE WHEN created_at >= $2 THEN 1 ELSE 0 END), 0) AS BIGINT) \
            FROM items WHERE kind <> $1";
        let (files, bytes, largest, added): (i64, i64, i64, i64) = on!(self, pool => sqlx::query_as(sql)
            .bind(ItemKind::Directory as i16)
            .bind(added_since)
            .fetch_one(pool)
            .await?);
        Ok(Catalogue {
            files: files.cast_unsigned(),
            bytes: bytes.cast_unsigned(),
            largest: largest.cast_unsigned(),
            added: added.cast_unsigned(),
        })
    }
}

/// `s` matching itself literally inside a `LIKE … ESCAPE '\'` pattern.
fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileSort {
    #[default]
    Name,
    Size,
    Added,
}

/// Filters, order and page for [`Db::files`]; `None` matches anything.
#[derive(Clone, Debug, Default)]
pub struct FileQuery<'a> {
    pub parent: Option<ItemId>,
    pub files_only: bool,
    pub kind: Option<ItemKind>,
    /// Case-insensitive substring of the path.
    pub search: Option<&'a str>,
    pub category: Option<&'a str>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Unix milliseconds, inclusive.
    pub added_after: Option<i64>,
    /// Unix milliseconds, exclusive.
    pub added_before: Option<i64>,
    /// Hidden items only match when asked for by state.
    pub state: Option<HealthState>,
    /// Matches the latest check.
    pub result: Option<HealthResult>,
    /// Matches the latest check.
    pub repair: Option<Repair>,
    pub encrypted: Option<bool>,
    pub sort: FileSort,
    pub descending: bool,
    pub limit: i64,
    pub offset: i64,
}

/// An item with its health schedule and latest check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    pub item: Item,
    pub last_health_check: Option<i64>,
    pub next_health_check: Option<i64>,
    pub health: Option<HealthCheck>,
}

#[derive(sqlx::FromRow)]
struct FileRowRaw {
    #[sqlx(flatten)]
    item: ItemRow,
    last_health_check: Option<i64>,
    next_health_check: Option<i64>,
    h_created_at: Option<i64>,
    h_result: Option<i16>,
    h_repair: Option<i16>,
    h_message: Option<String>,
}

impl TryFrom<FileRowRaw> for FileRow {
    type Error = Error;

    fn try_from(r: FileRowRaw) -> Result<Self, Error> {
        let item = Item::try_from(r.item)?;
        let health = match (r.h_created_at, r.h_result, r.h_repair) {
            (Some(created_at), Some(result), Some(repair)) => Some(HealthCheck {
                created_at,
                item_id: item.id,
                path: item.path.clone(),
                result: health_result(result)?,
                repair: repair_action(repair)?,
                message: r.h_message,
            }),
            _ => None,
        };
        Ok(Self {
            item,
            last_health_check: r.last_health_check,
            next_health_check: r.next_health_check,
            health,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubtreeStats {
    pub files: u64,
    pub directories: u64,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Catalogue {
    pub files: u64,
    pub bytes: u64,
    pub largest: u64,
    pub added: u64,
}

/// `accounts.kind` of the single admin login.
const ADMIN: i16 = 0;
/// `accounts.kind` of the additional (read-only) sign-in accounts.
const USER: i16 = 1;

/// An account's role, stored as `accounts.role` (`SMALLINT`; values must never change).
/// Existing accounts were migrated with the default `Admin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i16)]
pub enum Role {
    /// Full access: settings, queue, health and admin routes.
    Admin = 0,
    /// Browses the UI and the read-only `WebDAV` paths; mutating routes are refused.
    ReadOnly = 1,
}

impl TryFrom<i16> for Role {
    type Error = Error;

    fn try_from(v: i16) -> Result<Self, Error> {
        match v {
            0 => Ok(Self::Admin),
            1 => Ok(Self::ReadOnly),
            _ => Err(Error::Corrupt("unknown account role")),
        }
    }
}

/// Unix milliseconds now.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Reads in a transaction while another connection writes, then writes.
    async fn read_then_write(
        pool: &sqlx::SqlitePool,
        begin: &'static str,
    ) -> Result<(), sqlx::Error> {
        let mut tx = pool.begin_with(begin).await?;
        sqlx::query("SELECT COUNT(*) FROM t")
            .execute(&mut *tx)
            .await?;
        let other = pool.clone();
        let mut writer = Some(tokio::spawn(async move {
            sqlx::query("INSERT INTO t VALUES (1)")
                .execute(&other)
                .await
        }));
        if begin == "BEGIN" {
            // A deferred read holds no write lock, so the other writer commits first.
            writer
                .take()
                .expect("spawned")
                .await
                .expect("writer task")?;
        } else {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let wrote = sqlx::query("INSERT INTO t VALUES (2)")
            .execute(&mut *tx)
            .await;
        if wrote.is_ok() {
            tx.commit().await?;
        }
        if let Some(writer) = writer {
            writer.await.expect("writer task")?;
        }
        wrote.map(drop)
    }

    /// The query plan of `sql` on a new SQLite database, one row per step.
    async fn plan(sql: &str, binds: &[i64]) -> Vec<String> {
        let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("connect");
        let Pool::Sqlite(pool) = &db.pool else {
            unreachable!("the test opens SQLite")
        };
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut query = sqlx::query_as(sqlx::AssertSqlSafe(explain));
        for bind in binds {
            query = query.bind(*bind);
        }
        let plan: Vec<(i64, i64, i64, String)> = query.fetch_all(pool).await.expect("plan");
        db.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        plan.into_iter().map(|row| row.3).collect()
    }

    #[tokio::test]
    async fn the_health_summary_reads_its_index() {
        let plan = plan(HEALTH_SUMMARY, &[ItemKind::Directory as i64]).await;
        assert_eq!(plan, ["SCAN items USING INDEX items_health_summary"]);
    }

    /// The Health page refreshes this list on every health event, so it must not scan the
    /// library.
    #[tokio::test]
    async fn the_files_in_one_state_are_read_through_the_summary_index() {
        let search = "SEARCH items USING INDEX items_health_summary (health_state=?)";
        let state = HealthState::ActionNeeded as i64;
        let directory = ItemKind::Directory as i64;
        assert_eq!(plan(STATE_COUNT, &[state, directory]).await, [search]);
        let ids = plan(STATE_IDS, &[state, directory]).await;
        assert_eq!(ids[0], search, "{ids:?}");
        let page = plan(STATE_PAGE, &[state, directory, 50, 0, 3]).await;
        assert!(page.iter().any(|step| step == search), "{page:?}");
        assert!(!page.iter().any(|step| step == "SCAN items"), "{page:?}");
    }

    #[tokio::test]
    async fn the_files_awaiting_a_user_request_are_read_through_their_index() {
        let plan = plan(AWAITING_USER_ACTION, &[0, 3, 4, 5]).await;
        assert_eq!(
            plan,
            ["SEARCH items USING INDEX items_user_action (health_state=?)"]
        );
    }

    #[tokio::test]
    async fn a_read_then_write_survives_a_concurrent_sqlite_writer() {
        let path = std::env::temp_dir().join(format!("infinidysk-db-{}.sqlite", ItemId::new()));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("connect");
        let Pool::Sqlite(pool) = &db.pool else {
            unreachable!("the test opens SQLite")
        };
        sqlx::query("CREATE TABLE t (x INTEGER)")
            .execute(pool)
            .await
            .expect("create");

        let deferred = read_then_write(pool, "BEGIN")
            .await
            .expect_err("snapshot is stale");
        let code = deferred
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code);
        assert_eq!(code.as_deref(), Some("517"), "{deferred}");
        read_then_write(pool, db.begin_write())
            .await
            .expect("an immediate transaction waits for the other writer");

        db.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
