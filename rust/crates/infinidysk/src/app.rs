//! Process wiring: the SAB API and `WebDAV` on one port, the queue worker and the FUSE mount.

use std::collections::HashMap;
use std::future::{Future, IntoFuture as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use axum::extract::Request;
use infinidysk_core::ItemId;
use infinidysk_core::link::Refused;
use infinidysk_db::Db;
use infinidysk_db::watchdog::{NewWatchdogEntry, WatchdogOutcome};
use infinidysk_forkapi::sab::{self, Sab};
use infinidysk_health::{
    Arr, CategoryMatch, CategoryRule, Health, Profile, Settings as HealthSettings, UnownedAction,
    Unverified,
};
use infinidysk_nntp::{
    Articles, Bandwidth, Client, Connections, Credentials, Downloads, Endpoint, IoRuntime,
    IoRuntimeConfig, Pool, PoolConfig, PrimaryHooks, Provider, TlsMode, Workload, spawn_named,
};
use infinidysk_queue::import::{self, Output, Verifier};
use infinidysk_queue::{Queue, QueueEvent};
use infinidysk_stream::{Budget, Cache, CacheConfig, DiskConfig, Fault};
use infinidysk_vfs::{Delivery, ReadAhead, ReadVersion, Tracing, Vfs};
use infinidysk_webdav::{Access, Auth as DavAuth, Basic, Credential, WebDav};
use jiff::Span;
use tokio::net::TcpListener;
use tokio::sync::{Notify, RwLock, mpsc, watch};
use tokio_util::sync::CancellationToken;
use tower::Layer as _;
use tracing::{info, warn};
use uuid::Uuid;

use crate::accounts::Accounts;
use crate::admin::{self, Admin};
use crate::arr::{Discovery, Probe};
use crate::auth::{self, Auth};
use crate::config::{self, ConfigStore, Settings, Tuning};
use crate::metrics::{Metrics, Sources};
use crate::quota::Quotas;
use crate::ui;

const MB: u64 = 1_000_000;
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Idle connections kept open to each primary-level provider, so a play after a
/// pause skips the handshake.
const WARM_FLOOR: usize = 2;
/// How long open responses (streams) get to finish once shutdown starts.
const DRAIN: Duration = Duration::from_secs(5);
/// Grace period after shutdown starts before stalled or trickling playback HTTP writes are
/// cut, leaving room inside [`DRAIN`] for the cut playback connections to drop their
/// readers while unrelated HTTP responses keep their full drain budget.
const SHUTDOWN_WRITE_GRACE: Duration = Duration::from_secs(2);
/// How often what the access links used is written; a crash loses at most this much.
/// A Watchdog row for each play `/view` refuses under an access link, at most one a minute
/// for a link and reason: players retry.
fn record_link_refusals(db: &Db, meter: &Arc<infinidysk_core::link::LinkMeter>) {
    const AGAIN_AFTER: Duration = Duration::from_secs(60);
    let db = db.clone();
    let recent: Mutex<Vec<(Uuid, Refused, Instant)>> = Mutex::default();
    meter.on_refused(move |link, refused, name| {
        let now = Instant::now();
        {
            let mut recent = recent.lock().unwrap_or_else(PoisonError::into_inner);
            recent.retain(|(_, _, at)| now.saturating_duration_since(*at) < AGAIN_AFTER);
            if recent.iter().any(|(l, r, _)| (*l, *r) == (link, refused)) {
                return;
            }
            recent.push((link, refused, now));
        }
        let db = db.clone();
        spawn_named("link-refusal", async move {
            let label = match db.addon_tokens().await {
                Ok(tokens) => tokens.into_iter().find(|t| t.id == link).map(|t| t.label),
                Err(_) => None,
            };
            let entry = NewWatchdogEntry {
                click_id: Uuid::new_v4().as_simple().to_string(),
                attempted_at: infinidysk_db::now_ms(),
                content_type: "view".to_owned(),
                requested_title: name.clone(),
                candidate_title: name,
                indexer_name: String::new(),
                size: 0,
                rank_index: 0,
                result: WatchdogOutcome::LinkRefused,
                fail_reason: Some(refused.message().to_owned()),
                duration_ms: 0,
                is_winner: false,
                provider_host: None,
                queue_item_id: None,
                content_group_key: None,
                client_label: label,
            };
            if let Err(error) = db.watchdog_record(&entry).await {
                tracing::debug!(%error, "watchdog record failed");
            }
        });
    });
}

const LINK_USAGE_EVERY: Duration = Duration::from_secs(60);
/// How often stale query planner statistics are refreshed after the refresh at startup.
const OPTIMIZE_EVERY: Duration = Duration::from_hours(6);
/// Where infinidysk keeps its files when `INFINIDYSK_CONFIG_DIR` is unset: the image's volume.
const DEFAULT_HOME: &str = "/config";

/// Process settings needed before the database is open.
pub struct Boot {
    pub listen: SocketAddr,
    pub database_url: String,
    /// Where `database_url` came from.
    pub database_source: crate::database::Source,
    /// Owner of every mounted file.
    pub uid: u32,
    pub gid: u32,
    /// Trace reads opened in the first this many minutes; 0 for none.
    pub trace_minutes: u32,
    /// The metrics store, always its own SQLite file.
    pub metrics_path: std::path::PathBuf,
    /// Where log files are kept across restarts.
    pub log_dir: std::path::PathBuf,
    /// Where infinidysk keeps its own files: the boot file, the default SQLite file and the
    /// default disk cache folder. `INFINIDYSK_CONFIG_DIR`, else `/config`.
    pub home: std::path::PathBuf,
    /// `INFINIDYSK_CONFIG_DIR`, else beside a SQLite database, else `/config`. Metrics and
    /// logs default to it; a 1.x install found here is imported on first boot.
    pub config_dir: std::path::PathBuf,
    /// The ffprobe binary for media analysis.
    pub ffprobe: String,
    /// Serve the API browser at `/api/v1/docs`.
    pub api_docs: bool,
    /// How often the Arr tasks wake; only tests shorten it.
    pub arr_timing: crate::arr::Timing,
}

impl Boot {
    /// `setting` is `INFINIDYSK_CONFIG_DIR` as [`config_dir_from_env`] checked it; it sets
    /// [`Self::home`] and [`Self::config_dir`]. Also reads `INFINIDYSK_LISTEN`,
    /// `INFINIDYSK_DATABASE_URL` (default: the URL in `<home>/database.toml`, else
    /// `<home>/infinidysk.sqlite`), `PUID`, `PGID`, `INFINIDYSK_TRACE_MINUTES`,
    /// `INFINIDYSK_METRICS_PATH` (default: `metrics.sqlite` in `config_dir`),
    /// `INFINIDYSK_LOG_DIR` (default: `logs` in `config_dir`), `INFINIDYSK_FFPROBE`
    /// (default: `ffprobe` on `PATH`) and `INFINIDYSK_API_DOCS` (default: `false`).
    pub fn from_env(setting: Option<&Path>) -> anyhow::Result<Self> {
        let home = home(setting);
        let (_, database_url, database_source) =
            crate::database::select(std::env::var("INFINIDYSK_DATABASE_URL").ok(), &home)?;
        let beside = base_dir(setting, &database_url);
        Ok(Self {
            listen: listen_from_env()?,
            metrics_path: var("INFINIDYSK_METRICS_PATH", beside.join("metrics.sqlite"))?,
            log_dir: var("INFINIDYSK_LOG_DIR", beside.join("logs"))?,
            home,
            config_dir: beside,
            database_url,
            database_source,
            uid: var("PUID", 1000)?,
            gid: var("PGID", 1000)?,
            trace_minutes: var("INFINIDYSK_TRACE_MINUTES", 0)?,
            ffprobe: var("INFINIDYSK_FFPROBE", "ffprobe".to_owned())?,
            api_docs: var("INFINIDYSK_API_DOCS", false)?,
            arr_timing: crate::arr::Timing::default(),
        })
    }
}

/// Replaces the local admin's password from a terminal while the server is stopped.
/// The returned reason is safe to display even if a setting or driver error holds a secret.
pub async fn reset_password() -> Result<(), String> {
    use std::io::IsTerminal as _;

    use infinidysk_db::Error as DbError;

    use crate::instance::{Attempt, Error as LockError, InstanceLock};

    // Resolve the same home as startup, without creating an empty config folder.
    let setting = config_dir_var()
        .and_then(|value| config_dir_setting(value.as_deref()))
        .map_err(|_| "check INFINIDYSK_CONFIG_DIR")?;
    let _instance = match InstanceLock::try_acquire(&home(setting.as_deref())) {
        Ok(Attempt::Acquired(lock)) => lock,
        Ok(Attempt::Busy(_)) => {
            return Err("stop infinidysk before resetting the password".into());
        }
        Err(LockError::Open { .. }) => {
            return Err("cannot open the config lock, check the folder and permissions".into());
        }
        Err(LockError::Lock { .. }) => {
            return Err("password recovery requires file locking on the config folder".into());
        }
    };
    let boot = Boot::from_env(setting.as_deref())
        .map_err(|_| "check the service environment and database.toml")?;
    // Before asking for a password the update could not use.
    infinidysk_db::check_postgres_url(&boot.database_url)
        .map_err(|_| "check the database URL in the service environment and database.toml")?;
    // Startup could replace the database we are about to edit, or refuse to open it.
    let (paths, _) = crate::backup::boot::Paths::of(&boot);
    if paths
        .intent()
        .try_exists()
        .map_err(|_| "cannot check for a pending restore")?
    {
        return Err("finish the pending restore or undo before resetting the password".into());
    }
    if !std::io::stdin().is_terminal() {
        return Err("run reset-password in an interactive terminal".into());
    }

    let hash = crate::reset_password::prompt_password_hash().await?;
    let update = infinidysk_db::reset_admin_password(&boot.database_url, &hash);
    let result = if boot.database_url.starts_with("sqlite:") {
        // The SQLite worker must finish and close before we release the lock.
        update.await
    } else {
        tokio::time::timeout(Duration::from_secs(30), update)
            .await
            .map_err(|_| "PostgreSQL timed out, the password update is unconfirmed")?
    };
    let changed = result.map_err(|error| match error {
        DbError::PostgresConnect(_)
        | DbError::UnsupportedUrl
        | DbError::UnsupportedUrlParameter => error.to_string(),
        _ => "could not confirm the update, check the selected database and permissions".to_owned(),
    })?;
    if !changed {
        return Err("no local admin account exists in this database".into());
    }
    Ok(())
}

/// The base folder: `INFINIDYSK_CONFIG_DIR` (`setting`), else the folder of a `sqlite:`
/// `database_url`, else `/config`.
fn base_dir(setting: Option<&Path>, database_url: &str) -> PathBuf {
    setting.map_or_else(
        || {
            sqlite_path(database_url)
                .as_deref()
                .and_then(Path::parent)
                .filter(|dir| !dir.as_os_str().is_empty())
                .map_or_else(|| DEFAULT_HOME.into(), Path::to_path_buf)
        },
        Path::to_path_buf,
    )
}

/// `INFINIDYSK_CONFIG_DIR`, checked: an absolute folder infinidysk can write in, created
/// when missing. `None` when unset; `/config` is then used as is, as before.
pub fn config_dir_from_env() -> anyhow::Result<Option<PathBuf>> {
    let setting = config_dir_setting(config_dir_var()?.as_deref())?;
    if let Some(dir) = &setting {
        prepare(dir)?;
    }
    Ok(setting)
}

/// Creates `dir` when missing and checks that files can be written there.
fn prepare(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let probe = dir.join(format!(".infinidysk-probe-{}", ItemId::new()));
    std::fs::write(&probe, b"")
        .and_then(|()| std::fs::remove_file(&probe))
        .with_context(|| format!("writing in {}", dir.display()))
}

/// [`Boot::home`] without creating or checking it, for `import-report`.
pub fn home_from_env() -> anyhow::Result<PathBuf> {
    Ok(home(
        config_dir_setting(config_dir_var()?.as_deref())?.as_deref(),
    ))
}

/// [`Boot::home`] for `INFINIDYSK_CONFIG_DIR` as [`config_dir_from_env`] checked it.
#[must_use]
pub fn home(setting: Option<&Path>) -> PathBuf {
    setting.map_or_else(|| DEFAULT_HOME.into(), Path::to_path_buf)
}

/// The raw `INFINIDYSK_CONFIG_DIR`; a value that is not UTF-8 is an error, not unset.
fn config_dir_var() -> anyhow::Result<Option<String>> {
    match std::env::var("INFINIDYSK_CONFIG_DIR") {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(value)) => {
            anyhow::bail!(
                "INFINIDYSK_CONFIG_DIR must be valid UTF-8, not {}",
                value.display()
            )
        }
    }
}

/// `INFINIDYSK_CONFIG_DIR` (`value`): an absolute folder, or `None` when unset.
fn config_dir_setting(value: Option<&str>) -> anyhow::Result<Option<PathBuf>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let dir = Path::new(value);
    // An empty value is not absolute either.
    if !dir.is_absolute() {
        anyhow::bail!("INFINIDYSK_CONFIG_DIR must be an absolute path, not {value:?}");
    }
    Ok(Some(dir.to_path_buf()))
}

/// Bytes a path cannot carry raw in a `sqlite:` URL: sqlx percent-decodes the path and splits
/// parameters off at `?`.
const SQLITE_PATH: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS.add(b'%').add(b'?');

/// The `sqlite:` URL that opens `path`; [`sqlite_path`] turns it back into `path`.
pub(crate) fn sqlite_url(path: &Path) -> String {
    let encoded =
        percent_encoding::percent_encode(path.as_os_str().as_encoded_bytes(), SQLITE_PATH)
            .to_string();
    // sqlx and `sqlite_path` drop a leading `//`, which would make `//dir` relative.
    match encoded.strip_prefix("//") {
        Some(rest) => format!("sqlite:%2F/{rest}"),
        None => format!("sqlite:{encoded}"),
    }
}

/// The file of a `sqlite:` URL, decoded the way sqlx opens it; `None` for any other database.
pub(crate) fn sqlite_path(url: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    url.strip_prefix("sqlite:").map(|p| {
        let encoded = p
            .trim_start_matches("//")
            .split('?')
            .next()
            .unwrap_or_default();
        std::ffi::OsString::from_vec(percent_encoding::percent_decode_str(encoded).collect()).into()
    })
}

/// `INFINIDYSK_LISTEN`, default `0.0.0.0:3000`.
pub fn listen_from_env() -> anyhow::Result<SocketAddr> {
    var("INFINIDYSK_LISTEN", SocketAddr::from(([0, 0, 0, 0], 3000)))
}

fn var<T>(key: &str, default: T) -> anyhow::Result<T>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    std::env::var(key).map_or(Ok(default), |v| {
        v.parse().with_context(|| format!("{key} is invalid"))
    })
}

/// How [`serve`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Stopped,
    /// The admin API asked for a restart, to apply settings read only at startup or a
    /// restore, or a restored database did not open and boot rolls it back.
    Restart,
}

/// Serves until `cancel` fires, then unmounts and closes the database.
///
/// Compatibility wrapper for tests and embedders: NNTP socket I/O runs on dedicated
/// shards. The binary calls [`serve_with_primary`] so the process primary runtime
/// acts as shard 0.
pub async fn serve(
    listener: TcpListener,
    boot: &Boot,
    vars: impl IntoIterator<Item = (String, String)>,
    cancel: CancellationToken,
) -> anyhow::Result<Exit> {
    Box::pin(serve_with_primary(listener, boot, vars, cancel, None)).await
}

/// [`serve`], attaching `primary` so the process's single-threaded Tokio runtime acts
/// as shard 0 of [`IoRuntime`] and spills overflow NNTP shards only under saturation.
#[allow(clippy::significant_drop_tightening)] // False positive: `vfs` is moved into `WebDav`.
pub async fn serve_with_primary(
    listener: TcpListener,
    boot: &Boot,
    vars: impl IntoIterator<Item = (String, String)>,
    cancel: CancellationToken,
    primary: Option<PrimaryHooks>,
) -> anyhow::Result<Exit> {
    crate::logs::mark_started();
    let pending = crate::backup::boot::apply_pending(boot)?;
    let pg_pending = crate::backup::pg::apply_pending(boot).await?;
    let vars: Vec<(String, String)> = vars.into_iter().collect();
    let default_cache_dir = boot.home.join("cache").display().to_string();
    let db = match Db::connect(&boot.database_url).await {
        Ok(db) => db,
        Err(error) if pending.swapped() => {
            // Only text leaves here: the URL can hold a password.
            let reason = crate::database::reason(&error.into(), &boot.database_url);
            warn!(%reason, "the restored database did not open; putting the previous one back");
            crate::backup::boot::begin_roll_back(boot, pending, &reason)?;
            return Ok(Exit::Restart);
        }
        Err(error)
            if pg_pending
                .as_ref()
                .is_some_and(crate::backup::pg::PgPending::restored) =>
        {
            // Only text leaves here: the URL can hold a password.
            let reason = crate::database::reason(&error.into(), &boot.database_url);
            warn!(%reason, "the restored database did not open; putting the previous one back");
            // The match guard checked the pending restore is in `restored`.
            let pending = pg_pending.expect("the guard checked it is restored");
            crate::backup::pg::begin_roll_back(boot, pending, &reason).await?;
            return Ok(Exit::Restart);
        }
        Err(error) => return Err(anyhow::Error::from(error).context("opening the database")),
    };
    // Past `finish` a restore no longer rolls back, so its settings must load first.
    if pending.swapped()
        && let Err(error) =
            ConfigStore::load_in(db.clone(), vars.iter().cloned(), default_cache_dir.clone()).await
    {
        db.close().await;
        let reason = format!(
            "{:#}",
            anyhow::Error::from(error).context("loading settings")
        );
        warn!(%reason, "the restored database did not open; putting the previous one back");
        crate::backup::boot::begin_roll_back(boot, pending, &reason)?;
        return Ok(Exit::Restart);
    }
    // `finish` records the switch; startup below also starts read recording over, in
    // case recording it failed.
    let replaced = pending.replaced();
    crate::backup::boot::finish(&db, boot, pending).await?;
    crate::backup::pg::finish(&db, boot, pg_pending).await?;
    let booted = crate::database::serve_cutover(
        listener,
        db,
        boot,
        &boot.home,
        crate::database::LIMITS,
        &cancel,
    )
    .await
    .context("switching to PostgreSQL")?;
    let (listener, db) = (booted.listener, booted.db);
    if cancel.is_cancelled() {
        db.close().await;
        return Ok(Exit::Stopped);
    }
    // After a migration adds an index, SQLite analyses the whole table here and holds the
    // write lock. On a large library that outlasts `BUSY_TIMEOUT`, and a startup write
    // that times out ends the process. So nothing else may write until it is done.
    if let Err(error) = db.optimize().await {
        warn!(reason = %error, "could not refresh database statistics");
    }
    if cancel.is_cancelled() {
        db.close().await;
        return Ok(Exit::Stopped);
    }
    // Boxed: the import server is a second axum wiring future, and `serve` holds the whole
    // settings snapshot across its awaits. Keeping it inline pushed `serve` over clippy's
    // `large_futures` limit; the box costs one allocation per boot.
    let listener = Box::pin(crate::upgrade::serve_import(
        listener,
        &db,
        &boot.config_dir,
        &default_cache_dir,
        &cancel,
    ))
    .await
    .context("serving the C# import")?;
    if cancel.is_cancelled() {
        db.close().await;
        return Ok(Exit::Stopped);
    }
    crate::upgrade::fill_handoff_jobs_migrated(&db, &boot.config_dir).await;
    // Another TMDB, for tests and a self-run mirror (#1140). The user's key goes there.
    let from_env = |name: &str| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    let titles = Arc::new(crate::titles::Titles::from_bases(
        from_env("INFINIDYSK_TMDB_URL"),
        from_env("INFINIDYSK_TMDB_IMAGE_URL"),
    ));
    let mut store = ConfigStore::load_in(db.clone(), vars, default_cache_dir.clone())
        .await
        .context("loading settings")?;
    store
        .generate_missing_secrets()
        .await
        .context("storing generated secrets")?;
    crate::maintenance::schedule_dead_links(&db, &mut store).await;
    let settings = store.settings().clone();
    let mut switched_on = settings.experiments.clone();
    if settings.health.par2_repair {
        switched_on.push(config::PAR2_REPAIR.to_owned());
    }
    infinidysk_core::enable_experiments(&switched_on);
    let tuning = effective_tuning(&settings.performance, &default_cache_dir);
    crate::metrics::warn_memory_budget(&settings.performance);
    // Before any task can read or claim these jobs, also when repairs are off.
    db.resume_par2(infinidysk_db::now_ms())
        .await
        .context("settling interrupted repair jobs")?;

    let quotas = Arc::new(
        Quotas::load(db.clone())
            .await
            .context("loading provider usage")?,
    );
    quotas.configure(&settings.providers);
    let quota_task = {
        let quotas = Arc::clone(&quotas);
        let cancel = cancel.clone();
        spawn_named("quotas", async move { quotas.run(cancel).await })
    };
    let bandwidth = Arc::new(Bandwidth::new(download_limit(&settings)));
    let connections = Connections::new(settings.network.max_connections.map(usize::from));
    let accounts = Accounts::default();
    // NNTP I/O shards (#1042): connection dials and socket workers run on dedicated
    // `current_thread` runtimes, or — when the binary attached its single-threaded
    // primary runtime — on that primary as shard 0. Shards scale up lazily under
    // sustained saturation either way.
    let config = IoRuntimeConfig::default();
    let (io_runtime, mode) = match &primary {
        Some(hooks) => (
            IoRuntime::with_primary(hooks, tokio::runtime::Handle::current(), config)
                .context("starting the co-located NNTP I/O runtime")?,
            "primary-overflow",
        ),
        None => (
            IoRuntime::new(config).context("starting the dedicated NNTP I/O runtime")?,
            "dedicated-shards",
        ),
    };
    let io_runtime = Arc::new(io_runtime);
    info!(
        mode,
        min_shards = io_runtime.config().min_shards,
        max_shards = io_runtime.config().max_shards,
        "started NNTP I/O runtime"
    );
    let client = Arc::new(Client::with_io_runtime(
        providers(
            &settings.providers,
            &quotas,
            &bandwidth,
            &connections,
            &accounts,
        )?,
        Some(Arc::clone(&io_runtime)),
    ));
    let repairs = crate::repair::install(&client, db.clone(), boot.config_dir.join("repairs"));
    repairs
        .bucket()
        .start(&settings.par2_bucket, cancel.clone());
    spawn_named(
        "repair-bucket-copy",
        crate::repair::bucket::copy::follow(
            Arc::clone(&repairs),
            repairs.bucket().changes(),
            cancel.clone(),
        ),
    );
    repairs
        .restore_embedded()
        .await
        .context("restoring saved repair articles")?;
    let warm_task = {
        let client = Arc::clone(&client);
        let cancel = cancel.clone();
        spawn_named("provider-warm", async move {
            let mut tick = tokio::time::interval(IDLE_TIMEOUT / 2);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = tick.tick() => client.warm().await,
                }
            }
        })
    };
    let optimize_task = {
        let db = db.clone();
        let cancel = cancel.clone();
        spawn_named("db-optimize", async move {
            // Startup has just refreshed them, so the first time is later.
            let first = tokio::time::Instant::now() + OPTIMIZE_EVERY;
            let mut tick = tokio::time::interval_at(first, OPTIMIZE_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = tick.tick() => {
                        let _writing = db.write_permit().await;
                        if let Err(error) = db.optimize().await {
                            warn!(reason = %error, "could not refresh database statistics");
                        }
                    }
                }
            }
        })
    };
    let cache = Arc::new(Cache::new(
        tuning.memory_cache_enabled,
        u64::from(tuning.memory_cache_mb) * MB,
    ));
    cache
        .configure(&cache_config(&tuning, &settings.imports))
        .await;
    // Re-apply the pinned files' articles to the disk tier the cache just opened.
    crate::pin::apply_pinned(&db, &cache).await;
    cache.set_bandwidth_limit(download_limit(&settings));
    {
        // Imports read a release's first segments; playback usually starts there. A
        // stream's abandoned read-ahead arrives anyway, and seeks often come back to it.
        let cache = Arc::clone(&cache);
        client.set_sink(Box::new(move |id, workload, body, drained| {
            if workload == Workload::Queue || (drained && workload == Workload::Stream) {
                cache.insert(id, body);
            }
        }));
    }
    let benchmark = infinidysk_core::gate::BenchmarkGate::new();
    let queue = Arc::new(Queue::new(db.clone(), Arc::clone(&client)));
    queue.set_benchmark_gate(benchmark.clone());
    queue.restore().await.context("loading the queue pause")?;
    queue.set_concurrency(settings.queue.concurrency.into());
    db.set_nzb_retention_days(settings.queue.nzb_retention_days);
    db.set_history_retention_days(settings.queue.history_retention_days);
    let cleanup = Arc::new(Notify::new());
    set_rules(&queue, &settings);
    // Subscribed before anything is added, so the first forget covers it.
    let remote = if settings.rclone_rc.enabled {
        Some((
            crate::rclone_rc::RcClient::new(&settings.rclone_rc)?,
            db.subscribe_listings(),
        ))
    } else {
        None
    };
    add_categories(&queue, &settings).await;

    let (arr_tx, arr_rx) = watch::channel(arr_instances(&settings.arr_instances));
    let (health_tx, health_rx) = watch::channel(health_settings(&settings.health));
    let (health_rules_tx, health_rules_rx) = watch::channel(settings.health.categories.clone());
    let (sab_fallback_tx, sab_fallback_rx) = watch::channel(settings.sab_fallback.clone());
    let (fault_tx, mut fault_rx) =
        mpsc::unbounded_channel::<(ItemId, Option<ReadVersion>, usize, Fault)>();
    let vfs = Vfs::new(
        db.clone(),
        Arc::clone(&client),
        Budget::new(
            usize::try_from(u64::from(tuning.read_ahead_memory_mb) * MB).unwrap_or(usize::MAX),
        ),
        read_ahead(&settings.performance).bytes(),
        &settings.mount.dir,
    );
    vfs.set_read_ahead_policy(read_ahead(&settings.performance));
    let vfs = vfs
        .with_cache(Arc::clone(&cache))
        .with_meta_cache(u64::from(tuning.meta_cache_mb) * MB)
        .with_read_ahead_hedges(tuning.read_ahead_hedges)
        .with_subtitle_cache(std::path::Path::new(&tuning.disk_cache_dir))
        .with_report(Arc::new(move |id, version, index, fault| {
            // Fails only at shutdown, when nobody records damage anymore.
            let _ = fault_tx.send((id, version, index, fault));
        }));
    // Repairs replace bytes under open readers, so every read must coordinate.
    let vfs = Arc::new(if infinidysk_core::experiment("par2-repair") {
        vfs.with_repair_publisher()
    } else {
        vfs
    });
    vfs.set_gap_tolerance(settings.health.degraded_tolerance);
    vfs.set_subtitles(settings.library.subtitles);
    vfs.set_external_root(external_root(&settings.sab_fallback));
    vfs.set_season_pack_split(settings.imports.season_pack_split);
    // Idle trim removes local repair copies the bucket verifiably holds.
    spawn_named(
        "repair-bucket-idle",
        crate::repair::bucket::idle::follow(
            Arc::clone(&repairs),
            Arc::clone(&vfs),
            repairs.bucket().changes(),
            cancel.clone(),
            crate::repair::bucket::trim::Room::STORE,
        ),
    );
    vfs.set_max_connections_per_stream(settings.play.max_connections_per_stream());
    vfs.set_geometry_ttl(Duration::from_secs(u64::from(
        settings.play.geometry_cache_ttl_seconds(),
    )));
    vfs.restore_deleted().await;
    // Read-ahead repair needs PAR2 repair (v1: `repair.par2-enabled`).
    vfs.set_read_ahead_repair(
        (settings.repair.readahead_enabled && infinidysk_core::experiment("par2-repair"))
            .then_some(settings.repair.readahead_window_seconds),
    );
    // External reads (WebDAV, FUSE) stamp the item's durable last-read, at most once a day.
    let (read_tx, mut read_rx) = mpsc::unbounded_channel::<ItemId>();
    vfs.set_read_hook(Arc::new(move |item| {
        // Fails only at shutdown, when nobody records reads anymore.
        let _ = read_tx.send(item);
    }));
    spawn_named("read-marks", {
        let db = db.clone();
        async move {
            while let Some(item) = read_rx.recv().await {
                if let Err(error) = db.mark_read(item).await {
                    warn!(reason = %error, "could not record a read");
                }
            }
        }
    });
    let handoff = Arc::new(crate::handoff::Writer::new(
        Arc::clone(&vfs),
        (boot.uid, boot.gid),
        &settings,
    ));
    queue.set_handoff(Arc::clone(&handoff) as _);
    queue.set_metadata_sink({
        let vfs = Arc::clone(&vfs);
        move |id, epoch, meta| vfs.cache_import(id, epoch, meta)
    });
    queue.set_strm_probe(strm_probe(&settings));
    let analyzes = crate::probe::available(&boot.ffprobe).await;
    queue.set_verifier(Arc::new(FirstCheck {
        settings: health_rx.clone(),
        analyzes,
    }));
    if infinidysk_core::experiment("par2-repair") {
        queue.enable_par2();
    }
    // While a file plays, import checks stay at their own limit instead of spreading over
    // the provider's connections.
    client.set_check_streaming({
        let sessions = Arc::clone(vfs.sessions());
        move || sessions.has_open()
    });
    let worker = {
        let queue = Arc::clone(&queue);
        spawn_named("queue", async move { queue.run().await })
    };
    let forwarder = Arc::new(crate::sab_forward::Forwarder::new(
        db.clone(),
        Arc::clone(&queue),
        sab_fallback_rx,
    ));
    let forwarder_task = spawn_named("sab-forwarder", {
        let forwarder = Arc::clone(&forwarder);
        let cancel = cancel.clone();
        async move { forwarder.run(cancel).await }
    });
    let importing = {
        let queue = Arc::clone(&queue);
        move || !queue.active().is_empty()
    };
    let streaming = {
        let vfs = Arc::clone(&vfs);
        move || vfs.sessions().has_open()
    };
    let playback = Arc::clone(vfs.sessions());
    // Health starts before the Arr discovery exists. Until it is set, a Sportarr download
    // answers "pending" instead of being taken for an unowned one.
    let category_owner: Arc<std::sync::OnceLock<Arc<Discovery>>> = Arc::default();
    let mut health = Health::new(db.clone(), Arc::clone(&client), arr_rx, health_rx)
        .context("setting up health checks")?
        .with_category_rules(move |folder| category_rule(&health_rules_rx.borrow(), folder))
        .with_category_owner({
            let cell = Arc::clone(&category_owner);
            move |arr, folder| {
                cell.get().map_or(CategoryMatch::Pending, |discovery| {
                    discovery.owns_folder(arr, folder)
                })
            }
        })
        .with_gates(importing.clone(), streaming.clone())
        .with_repair_delay(move |id, manual| playback.repair_delay(id, manual))
        .with_benchmark_gate(benchmark.clone());
    let busy = {
        let (importing, streaming) = (importing.clone(), streaming.clone());
        move || importing() || streaming()
    };
    if analyzes {
        health = health.with_analyzer(crate::probe::analyzer(
            Arc::clone(&vfs),
            boot.ffprobe.clone(),
            move || importing() || streaming(),
        ));
        health = health.with_sidecar(Arc::new({
            let handoff = Arc::clone(&handoff);
            let db = db.clone();
            move |item, info| {
                let (handoff, db) = (Arc::clone(&handoff), db.clone());
                Box::pin(async move {
                    // A version this build does not read writes no sidecar.
                    let Some(info) = crate::probe::MediaInfo::parse(&info) else {
                        return;
                    };
                    handoff.write_info(&db, &item, &info).await;
                })
            }
        }));
    }
    if infinidysk_core::experiment("par2-repair") {
        health = health.with_par2();
    }
    let health = Arc::new(health);
    let health_task = {
        let health = Arc::clone(&health);
        spawn_named("health", async move { health.run().await })
    };
    let experiments: Vec<&String> = infinidysk_core::experiments()
        .iter()
        .filter(|name| !config::promoted_experiment(name))
        .collect();
    if !experiments.is_empty() {
        tracing::warn!(?experiments, "experiments on");
    }
    if boot.trace_minutes > 0 {
        info!(minutes = boot.trace_minutes, "tracing new reads");
        vfs.sessions().set_tracing(Some(Tracing {
            until: Instant::now() + Duration::from_secs(u64::from(boot.trace_minutes) * 60),
            capacity: admin::TRACE_CAPACITY,
        }));
    }
    let unread = crate::metrics::unread::Unread::load(&db, replaced)
        .await
        .context("loading read recording")?;
    let fuse = fuse_enabled(settings.mount.fuse);
    // Read before `tuning` moves into the store below; the mount spawns after it.
    let (fuse_max_readahead_kb, fuse_max_background) =
        (tuning.fuse_max_readahead_kb, tuning.fuse_max_background);
    // Just before the first delivery path that serves reads: FUSE here, else `WebDAV`
    // below. A start that stops earlier read nothing, so its recording marker must not
    // cost the next start its floor.
    if fuse {
        unread
            .record(&db)
            .await
            .context("starting read recording")?;
    }
    let (mount_tx, mount_rx) = watch::channel(Err(if fuse {
        crate::healthcheck::MOUNTING.to_owned()
    } else {
        fuse_off_reason(settings.mount.fuse).to_owned()
    }));
    #[cfg(not(target_os = "linux"))]
    drop(mount_tx);
    #[cfg(target_os = "linux")]
    let invalidator = Arc::new(infinidysk_mount::Invalidator::default());
    let maintenance_live = Arc::new(crate::maintenance::Tracker::default());
    let healthcheck = Arc::new(crate::healthcheck::Healthcheck::new(
        db.clone(),
        mount_rx.clone(),
        fuse.then(|| settings.mount.dir.clone().into()),
        worker.abort_handle(),
    ));
    let unread_saver = crate::metrics::unread::UnreadSaver::start(
        db.clone(),
        Arc::clone(&unread),
        Arc::clone(vfs.sessions()),
    );
    // Kept for the stop: `vfs` moves into the routes below.
    let stop_sessions = Arc::clone(vfs.sessions());
    let play_counters = Arc::new(infinidysk_forkapi::play::PlayCounters::default());
    let metrics = Arc::new(Metrics::new(
        &boot.metrics_path,
        Sources {
            client: Arc::clone(&client),
            vfs: Arc::clone(&vfs),
            queue: Arc::clone(&queue),
            health: Arc::clone(&health),
            cache: Arc::clone(&cache),
            maintenance: Arc::clone(&maintenance_live),
            play: Arc::clone(&play_counters),
            mount: mount_rx.clone(),
        },
        Arc::clone(&unread),
    ));
    let metrics_task = {
        let metrics = Arc::clone(&metrics);
        let cancel = cancel.clone();
        spawn_named("metrics", async move { metrics.run(cancel).await })
    };

    let ip_blocker = Arc::new(infinidysk_db::IpBlocker::new(db.clone()));
    match ip_blocker.load().await {
        Ok(0) => {}
        Ok(blocks) => info!(blocks, "address blocks restored after start"),
        Err(error) => warn!(reason = %error, "could not read the address blocks"),
    }
    let (legacy_strm, legacy_strm_saver) = crate::upgrade::legacy_strm(&db).await.unzip();
    let (altmount_strm, altmount_strm_saver) = crate::upgrade::altmount_strm(&db).await.unzip();
    // Lookups read the flag per call, so installing it here still precedes the first request.
    let (path_source, paths) = crate::upgrade::imported_paths(&db).await?;
    let (imported_paths, imported_paths_saver) = paths.unzip();
    if imported_paths.is_some() {
        vfs.set_legacy_paths(imported_paths);
    }
    let dav = Arc::new(WebDav {
        vfs: Arc::clone(&vfs),
        queue: Arc::clone(&queue),
        access: std::sync::RwLock::new(Access {
            legacy_strm,
            altmount_strm,
            ..access(&settings)
        }),
        events: std::sync::RwLock::new(None),
        idle_timeout_secs: Arc::new(AtomicU64::new(u64::from(
            settings.webdav.idle_timeout_seconds,
        ))),
        subtitle_grace_secs: AtomicU64::new(infinidysk_webdav::SUBTITLE_GRACE_SECS),
        login_throttle: infinidysk_core::throttle::SharedThrottle::default(),
        ip_blocker: Arc::clone(&ip_blocker),
    });
    let idle_timeout = dav.idle_timeout_handle();
    let tls = crate::tls::Tls::new(&boot.config_dir, &settings).context("setting up TLS")?;
    let feeds = Arc::new(crate::feeds::Feeds::new(db.clone()));
    let watchlists = Arc::new(crate::watchlists::Watchlists::new(db.clone()));
    let live = Live {
        feeds: Arc::clone(&feeds),
        client: Arc::clone(&client),
        dav: Arc::clone(&dav),
        cache: Arc::clone(&cache),
        arr: arr_tx.clone(),
        health: health_tx,
        health_rules: health_rules_tx,
        sab_fallback: sab_fallback_tx,
        providers: Mutex::new(settings.providers.clone()),
        quotas,
        bandwidth,
        connections,
        accounts,
        cleanup,
        mount_dir: settings.mount.dir.clone(),
        fuse: settings.mount.fuse,
        epoch_times: settings.mount.epoch_times,
        tuning,
        default_cache_dir,
        experiments: settings.experiments.clone(),
        par2_repair: settings.health.par2_repair,
        rclone_rc: settings.rclone_rc.clone(),
        handoff: Arc::clone(&handoff),
        tls: tls.clone(),
        https: (settings.tls.https_enabled, settings.tls.https_port),
        nntp_listener: settings.nntp_listener.clone(),
    };
    let config = Arc::new(RwLock::new(store));
    spawn_named(
        "feeds",
        Arc::clone(&feeds).run(Arc::clone(&config), cancel.clone()),
    );
    let notifier = Arc::new(
        crate::notifications::Notifier::new(Arc::clone(&config), db.clone())
            .context("setting up notifications")?,
    );
    repairs.set_notifier(Arc::clone(&notifier));
    spawn_named(
        "provider-alerts",
        crate::provider_alerts::run(Arc::clone(&client), Arc::clone(&notifier), cancel.clone()),
    );
    spawn_named(
        "expiry-reminders",
        crate::expiry_reminders::run(
            db.clone(),
            Arc::clone(&config),
            Arc::clone(&notifier),
            cancel.clone(),
        ),
    );
    let (edge_tx, edge_rx) = tokio::sync::mpsc::unbounded_channel();
    spawn_named(
        "edge-cache",
        crate::edge::Filler {
            db: db.clone(),
            cache: Arc::clone(&cache),
            client: Arc::clone(&client),
            gate: benchmark.clone(),
            playing: {
                let vfs = Arc::clone(&vfs);
                Box::new(move || !vfs.sessions().open().is_empty())
            },
            cancel: cancel.clone(),
        }
        .run(edge_rx, db.subscribe_listings()),
    );
    queue.set_events({
        use crate::notifications::labels;
        let notifier = Arc::clone(&notifier);
        let forwarder = Arc::clone(&forwarder);
        Arc::new(move |event| match event {
            QueueEvent::ImportCompleted {
                files,
                job,
                storage,
                details,
            } => {
                // Noted first, so the scan the event starts already knows the folder (#801).
                if let Some(storage) = storage {
                    notifier.note_scan_path(&storage);
                }
                notifier.emit_import(labels::import_line(&details), Some(job.to_string()));
                // Closed only while shutting down.
                edge_tx.send(files).ok();
            }
            QueueEvent::ImportFailed {
                job,
                reason,
                details,
            } => notifier.emit(
                crate::notifications::EventKind::QueueImportFailed,
                format!("Import failed: {reason}\n{}", labels::import_line(&details)),
                Some(job.to_string()),
            ),
            QueueEvent::Forwarded { job, reason, name } => {
                forwarder.wake();
                notifier.emit(
                    crate::notifications::EventKind::QueueForwarded,
                    format!(
                        "Forwarded to SABnzbd: {reason}\n{}",
                        labels::job_label(name.as_deref())
                    ),
                    Some(job.to_string()),
                );
            }
            QueueEvent::ForwardFinished {
                job,
                ok: false,
                name,
            } => notifier.emit(
                crate::notifications::EventKind::QueueImportFailed,
                format!(
                    "SABnzbd did not complete the forwarded download.\n{}",
                    labels::job_label(name.as_deref())
                ),
                Some(job.to_string()),
            ),
            QueueEvent::ForwardFinished { ok: true, .. } => {}
        })
    });
    health.set_events({
        let notifier = Arc::clone(&notifier);
        // Weak: the queue keeps its health verifier alive, not the other way round.
        let queue = Arc::downgrade(&queue);
        Arc::new(move |event| {
            use crate::notifications::labels;
            use infinidysk_health::HealthEvent;
            let file_name = |file: &infinidysk_db::Item| {
                let queue = queue.upgrade();
                labels::file_label(queue.as_ref().and_then(|q| q.file_report_name(file)))
            };
            match event {
                HealthEvent::Failed { file, reason } => notifier.emit(
                    crate::notifications::EventKind::HealthFailed,
                    format!("Health check failed: {reason}\n{}", file_name(&file)),
                    Some(file.id.to_string()),
                ),
                HealthEvent::Repaired { file } => notifier.emit(
                    crate::notifications::EventKind::HealthRepaired,
                    format!("A broken file was replaced.\n{}", file_name(&file)),
                    Some(file.id.to_string()),
                ),
            }
        })
    });
    dav.set_events({
        let notifier = Arc::clone(&notifier);
        Arc::new(move |event: infinidysk_webdav::WriteRejected| {
            notifier.reject_write("WebDAV share", &event.path, &event.client);
        })
    });
    ip_blocker.set_events({
        let notifier = Arc::clone(&notifier);
        Arc::new(move |event| match event {
            infinidysk_db::IpBlockEvent::Blocked(row) => notifier.emit(
                crate::notifications::EventKind::IpBlocked,
                format!(
                    "{} was blocked: {}. {}",
                    row.address,
                    row.reason,
                    if row.blocked_until == 0 {
                        "The block lasts until an admin lifts it.".to_owned()
                    } else {
                        "The block ends by itself.".to_owned()
                    }
                ),
                None,
            ),
            infinidysk_db::IpBlockEvent::Unblocked { address } => notifier.emit(
                crate::notifications::EventKind::IpUnblocked,
                format!("{address} was unblocked."),
                None,
            ),
        })
    });
    let auth = Arc::new(
        Auth::load_with(db.clone(), Arc::clone(&config), Arc::clone(&ip_blocker))
            .await
            .context("loading the admin account")?,
    );
    auth.set_login_events({
        let notifier = Arc::clone(&notifier);
        Arc::new(move |message| {
            notifier.emit(
                crate::notifications::EventKind::LoginNewDevice,
                message,
                None,
            );
        })
    });
    let search_service = Arc::new(crate::search::service_from_settings(&settings));
    // #63: persist the search hit tracker and the play-token cache; hydrate both from the
    // database so hit counters and play URLs survive a restart.
    search_service.install_db(
        db.clone(),
        Span::new().hours(i64::from(settings.play.resolution_cache_ttl_hours())),
    );
    let (hits, groups, selections) = search_service.hydrate_persistence().await;
    let link_usage = Arc::clone(&search_service);
    // Reads under an access link count against its limits, on `/view` too (#1383).
    vfs.set_link_meter(Arc::clone(search_service.access().meter()));
    record_link_refusals(&db, search_service.access().meter());
    let usage_task = {
        let search = Arc::clone(&search_service);
        let cancel = cancel.clone();
        spawn_named("link-usage", async move {
            let mut tick = tokio::time::interval(LINK_USAGE_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = tick.tick() => search.access().flush_usage().await,
                }
            }
        })
    };
    info!(
        hits,
        groups, selections, "hydrated persisted search state after start"
    );
    spawn_named(
        "indexer-alerts",
        crate::indexer_alerts::run(
            Arc::clone(&search_service),
            Arc::clone(&config),
            Arc::clone(&notifier),
            cancel.clone(),
        ),
    );
    // Fork-API seam: one context backs the forkapi services (SAB API, warden, watchdog,
    // prowlarr sync).
    let fork_ctx_impl = Arc::new(crate::forkctx::AppForkContext::new(
        Arc::clone(&config),
        Arc::clone(&auth),
        Arc::clone(&search_service),
        Arc::new(crate::nzb_fetch::NzbFetchCoalescer::new()),
        Arc::clone(&notifier),
    ));
    fork_ctx_impl
        .warm_nzb_fetcher()
        .map_err(|reason| anyhow::anyhow!("building the NZB fetcher: {reason}"))?;
    // Arr discovery probes arrive through the SAB API, which marks the ones that came
    // with our API key.
    let arr_probes = Arc::new(crate::arr::Probes::default());
    fork_ctx_impl.set_arr_probes(Arc::clone(&arr_probes));
    fork_ctx_impl.set_metrics(Arc::clone(&metrics));
    fork_ctx_impl.set_titles(Arc::clone(&titles));
    let (scrobbling, opened) = crate::scrobble::Scrobbling::channel();
    fork_ctx_impl.set_scrobbling(scrobbling);
    let scrobble_task = spawn_named("scrobble", {
        let parts = crate::scrobble::Parts {
            db: db.clone(),
            config: Arc::clone(&config),
            search: Arc::clone(&search_service),
            vfs: Arc::clone(&vfs),
            bases: crate::scrobble::service::Bases::default(),
        };
        let cancel = cancel.clone();
        async move { crate::scrobble::run(parts, opened, cancel).await }
    });
    let fork_ctx = fork_ctx_impl.clone() as Arc<dyn infinidysk_forkapi::ForkContext>;
    let sab = Sab::new(sab::Parts {
        queue: Arc::clone(&queue),
        client: Arc::clone(&client),
        search: Arc::clone(&search_service),
        ctx: Arc::clone(&fork_ctx),
    });
    // Phase 3: Warden dead-list + preflight orchestrator, wired as search hooks.
    let warden = infinidysk_forkapi::warden::build(db.clone(), Arc::clone(&fork_ctx));
    fork_ctx_impl.set_warden(Arc::clone(&warden));
    // v1 seeds the 'local' warden source at store init, not in a migration.
    if let Err(e) = db.warden_ensure_local_source().await {
        warn!(error = %e, "warden: seeding the local source failed");
    }
    // Phase 3: play watchdog read/clear routes (the watchdog page).
    let watchdog = infinidysk_forkapi::watchdog::build(db.clone(), Arc::clone(&fork_ctx));
    let warden_task = spawn_named("warden", {
        let warden = Arc::clone(&warden);
        let cancel = cancel.clone();
        async move { warden.run(cancel).await }
    });
    let preflight = crate::preflight::Orchestrator::new(crate::preflight::Parts {
        config: Arc::clone(&config),
        cache: Arc::new(crate::preflight::PreflightCache::new()),
        sessions: Arc::new(crate::preflight::SessionRegistry::new()),
        verifier: Arc::new(
            crate::preflight::FastVerifier::new(Arc::clone(&client)).with_cache(Arc::clone(&cache)),
        ),
        coalescer: Arc::new(crate::nzb_fetch::NzbFetchCoalescer::new()),
        warden: Arc::clone(&warden),
        negative: Arc::new(crate::preflight::CandidateNegativeCache::new()),
        search: Arc::clone(&search_service),
    });
    {
        let warden = Arc::clone(&warden);
        let preflight = Arc::clone(&preflight);
        let is_dead: infinidysk_profiles::IsDeadHook = Arc::new(move |size, poster, date| {
            let fp = infinidysk_profiles::preferred::warden_fingerprint(size, poster, date);
            warden.is_dead_cached(fp.as_deref())
        });
        let on_preflight: infinidysk_profiles::PreflightHook =
            Arc::new(move |token, ty, id, cands| {
                preflight.start(token, ty, id, cands);
            });
        search_service.install_hooks(Some(is_dead), Some(on_preflight));
        let db_warm = db.clone();
        let warmer: infinidysk_profiles::WarmerHook = Arc::new(move |key, ct| {
            let db = db_warm.clone();
            let key = key.to_owned();
            let ct = ct.clone();
            Box::pin(
                async move { infinidysk_forkapi::watchtower::verified_picks(&db, &key, &ct).await },
            )
        });
        search_service.install_warmer(Some(warmer));
    }
    let search = infinidysk_forkapi::search::build_with_service(
        Arc::clone(&fork_ctx),
        Arc::clone(&search_service),
    );
    // Phase 3: Watchtower service (list sources -> wanted items -> resolve/keep-fresh).
    fork_ctx_impl.set_preflight(Arc::clone(&preflight));
    let watchtower = infinidysk_forkapi::watchtower::build(
        Arc::clone(&fork_ctx),
        db.clone(),
        Arc::clone(&search),
        Arc::clone(vfs.geometry()),
        Arc::clone(&warden),
        benchmark.clone(),
    )
    .await;
    watchtower.set_vfs(Arc::clone(&vfs));
    let watchtower_task = spawn_named("watchtower", {
        let watchtower = Arc::clone(&watchtower);
        let cancel = cancel.clone();
        async move { watchtower.run(cancel).await }
    });
    let play = infinidysk_forkapi::play::build(
        Arc::clone(&fork_ctx),
        Arc::clone(&search),
        Arc::clone(&queue),
        db.clone(),
        Arc::clone(&vfs),
        Some(Arc::clone(&watchtower)),
        play_counters,
    );
    // Mid-stream release failover (#61): watches playback damage for open streams.
    let failover =
        infinidysk_forkapi::failover::build(Arc::clone(&play), Arc::clone(&vfs), db.clone());
    play.set_failover(Arc::clone(&failover));
    spawn_named("play-geometry", {
        let play = Arc::clone(&play);
        let cancel = cancel.clone();
        async move { play.keep_geometry(cancel).await }
    });
    // Playback damage, batched per file so a broken stretch costs one blob rewrite.
    spawn_named("playback-damage", {
        let health = Arc::clone(&health);
        let db = db.clone();
        let failover = Arc::clone(&failover);
        async move {
            while let Some(first) = fault_rx.recv().await {
                let current =
                    |v: &Option<ReadVersion>| v.as_ref().is_none_or(ReadVersion::is_current);
                let mut files = HashMap::new();
                let mut next = Some(first);
                while let Some((id, version, index, fault)) = next {
                    if current(&version) {
                        let entry = files
                            .entry(id)
                            .or_insert_with(|| (version.clone(), Vec::new(), Vec::new()));
                        if !current(&entry.0) {
                            *entry = (version, Vec::new(), Vec::new());
                        }
                        match fault {
                            Fault::Missing => entry.1.push(index),
                            Fault::Corrupt => entry.2.push(index),
                        }
                    }
                    next = fault_rx.try_recv().ok();
                }
                for (id, (version, missing, corrupt)) in files {
                    failover.observe(id, &missing, &corrupt);
                    // Publication pauses background work before taking item writers, so
                    // the lease is awaited without the permit and taken under it without
                    // waiting; a waiting pause never sits behind an item writer.
                    let admitted = match &version {
                        None => Some(None),
                        Some(version) => loop {
                            let Some(waited) = version.read().await else {
                                break None;
                            };
                            drop(waited);
                            let writing = db.write_permit().await;
                            if let Some(lease) = version.try_read() {
                                break Some(Some((writing, lease)));
                            }
                        },
                    };
                    let Some(_admitted) = admitted else {
                        continue;
                    };
                    if let Err(error) = health.report(id, &missing, &corrupt).await {
                        warn!(item = %id, reason = %error, "could not record playback damage");
                    }
                }
            }
        }
    });
    let prowlarr_sync = infinidysk_forkapi::prowlarr_sync::build(Arc::clone(&fork_ctx));
    let prowlarr_sync_task = spawn_named("prowlarr-sync", {
        let sync = Arc::clone(&prowlarr_sync);
        let cancel = cancel.clone();
        async move { sync.run(cancel).await }
    });
    let discovery = Arc::new(
        Discovery::new(
            Arc::clone(&config),
            Arc::clone(&arr_probes),
            Arc::clone(&queue),
            boot.arr_timing,
        )
        .context("building the Arr client")?,
    );
    // The set only fails when it was set before, and nothing else sets it.
    let _ = category_owner.set(Arc::clone(&discovery));
    {
        // A file an Arr imported is in the library now: let `paths` media servers look at it (#801).
        let notifier = Arc::clone(&notifier);
        discovery.set_import_hook(move |folder| notifier.note_scan_path(folder));
    }
    if settings.webdav.client_delete {
        vfs.set_remover(crate::client_delete::remover(crate::client_delete::Parts {
            db: db.clone(),
            config: Arc::clone(&config),
            discovery: Arc::clone(&discovery),
        }));
    }
    // Spawned after the remover is installed, so the first FUSE lookup and delete see the
    // remover (writable folder modes included).
    #[cfg(target_os = "linux")]
    let mount = fuse.then(|| {
        spawn_named(
            "mount",
            infinidysk_mount::run(
                Arc::clone(&vfs),
                Arc::clone(&invalidator),
                infinidysk_mount::Config {
                    mount_dir: settings.mount.dir.clone().into(),
                    uid: boot.uid,
                    gid: boot.gid,
                    max_read: 1 << 20,
                    max_readahead: fuse_max_readahead_kb * 1000,
                    max_background: fuse_max_background,
                    epoch_times: settings.mount.epoch_times,
                    events: Some({
                        let notifier = Arc::clone(&notifier);
                        Arc::new(move |event: infinidysk_mount::WriteRejected| {
                            notifier.reject_write("FUSE mount", &event.path, &event.caller);
                        })
                    }),
                },
                mount_tx,
                cancel.clone(),
            ),
        )
    });
    let cleanup_task = spawn_named(
        "cleanup",
        crate::cleanup::run(
            db.clone(),
            Arc::clone(&live.cleanup),
            Arc::clone(&discovery),
            arr_tx.subscribe(),
            Arc::clone(&handoff),
        ),
    );
    let library = Arc::new(
        crate::library::Library::load(crate::library::Parts {
            path_source,
            db: db.clone(),
            vfs: Arc::clone(&vfs),
            handoff: Arc::clone(&handoff),
            dav: Arc::clone(&dav),
            config: Arc::clone(&config),
            discovery: Arc::clone(&discovery),
            mount_dir: settings.mount.dir.clone(),
            busy: Box::new(busy),
        })
        .await,
    );
    let library_task = spawn_named("library", Arc::clone(&library).run());
    let repair_task = if infinidysk_core::experiment("par2-repair") {
        let publisher = crate::repair::Publisher::new(Arc::clone(&repairs), Arc::clone(&vfs))?;
        #[cfg(target_os = "linux")]
        let publisher = if fuse {
            publisher.with_mount(invalidator)
        } else {
            publisher
        };
        Some(spawn_named(
            "repair",
            Arc::clone(&repairs).run(
                Arc::clone(&client),
                publisher,
                Arc::clone(&health),
                cancel.clone(),
            ),
        ))
    } else {
        None
    };
    let restart = Arc::new(AtomicBool::new(false));
    let backups = Arc::new(
        crate::backup::Backups::new(crate::backup::Parts {
            db: db.clone(),
            repairs: Arc::clone(&repairs),
            config: Arc::clone(&config),
            // After a cutover the database is PostgreSQL, whatever the boot URL says.
            live: if db.is_postgres() {
                None
            } else {
                sqlite_path(&boot.database_url)
            },
            config_dir: boot.config_dir.clone(),
            owner: (boot.uid, boot.gid),
            tracker: Arc::clone(&maintenance_live),
            notifier: Arc::clone(&notifier),
        })
        .await,
    );
    let maintenance = crate::maintenance::Maintenance::load(crate::maintenance::Parts {
        db: db.clone(),
        repairs: Arc::clone(&repairs),
        client: Arc::clone(&client),
        health: Arc::clone(&health),
        vfs: Arc::clone(&vfs),
        handoff,
        config: Arc::clone(&config),
        library: Arc::clone(&library),
        discovery: Arc::clone(&discovery),
        queue: Arc::clone(&queue),
        metrics: Arc::clone(&metrics),
        mount_dir: settings.mount.dir.clone(),
        live: maintenance_live,
        backups: Arc::clone(&backups),
    })
    .await;
    let maintenance_task = spawn_named("maintenance", Arc::clone(&maintenance).run());
    let discovery_task = {
        let discovery = Arc::clone(&discovery);
        let instances = arr_tx.subscribe();
        let events = arr_tx.subscribe();
        spawn_named("arr-discovery", async move {
            tokio::join!(
                discovery.run(instances),
                async {
                    match remote {
                        None => discovery.notify().await,
                        Some((rc, listings)) => discovery.notify_remote(rc, listings).await,
                    }
                },
                discovery.apply_events(events),
                discovery.manage_queues()
            )
        })
    };
    let updates = Arc::new(crate::update::Updates::default());
    let update_task = {
        let updates = Arc::clone(&updates);
        let cancel = cancel.clone();
        spawn_named("updates", async move { updates.run(cancel).await })
    };
    let notifier_task = {
        let notifier = Arc::clone(&notifier);
        let cancel = cancel.clone();
        spawn_named("notifier", async move { notifier.run(cancel).await })
    };
    let database = crate::database::Migrator::new(
        db.clone(),
        boot,
        &boot.home,
        booted.file,
        crate::database::LIMITS,
        booted.error,
    );
    database.resume().await;
    let admin = Arc::new(Admin {
        config: Arc::clone(&config),
        queue: Arc::clone(&queue),
        client: Arc::clone(&client),
        vfs,
        play: Arc::clone(&play),
        health: Arc::clone(&health),
        scanner: Arc::new(crate::health_scan::Scanner::new(Arc::clone(&health))),
        search: Arc::clone(&search.service),
        repairs,
        live,
        space_preview: admin::SpacePreview::default(),
        metrics,
        arr: discovery,
        tests: crate::provider_test::Tests::load(db.clone())
            .await
            .context("loading provider speeds")?,
        benchmark,
        mount: mount_rx,
        library,
        maintenance,
        backups,
        updates,
        notifier,
        feeds: Arc::clone(&feeds),
        watchlists: Arc::clone(&watchlists),
        scrobble: Arc::new(crate::scrobble::accounts::Accounts::new(
            db.clone(),
            &crate::scrobble::service::Bases::default(),
        )),
        titles,
        database: Arc::clone(&database),
        api_docs: boot.api_docs,
        leftovers: Arc::new(crate::upgrade::leftovers::Leftovers::new(
            boot.config_dir.clone(),
            sqlite_path(&boot.database_url).as_deref(),
            &boot.metrics_path,
            boot.log_dir.clone(),
        )),
        cancel: cancel.clone(),
        restart: Arc::clone(&restart),
    });
    spawn_named(
        "recommendations",
        admin::watch_recommendation_warnings(Arc::clone(&admin)),
    );
    spawn_named(
        "watchlists",
        Arc::clone(&watchlists).run(
            Arc::clone(&config),
            Arc::new(crate::watchlists::AdminHandler(Arc::clone(&admin))),
            cancel.clone(),
        ),
    );
    let hooks = crate::arr::router(Arc::clone(&admin.arr))
        .merge(crate::watchlists::hook_router(Arc::clone(&admin)));
    let adoption = Arc::new(crate::upgrade::WebDavAdoption::load(Arc::clone(&admin)).await);
    let webdav_stop = infinidysk_webdav::Shutdown::new();
    let app = sab::router(Arc::new(sab))
        .merge(infinidysk_forkapi::search::router(Arc::clone(&search)))
        .merge(infinidysk_forkapi::play::router(Arc::clone(&play)))
        .merge(infinidysk_forkapi::prowlarr_sync::router(prowlarr_sync))
        .merge(infinidysk_forkapi::warden::router(warden))
        .merge(infinidysk_forkapi::watchdog::router(watchdog))
        .merge(infinidysk_forkapi::watchtower::router(watchtower))
        .merge(hooks)
        .merge(infinidysk_forkapi::healthcheck::router(healthcheck))
        .merge(admin::router(admin, Arc::clone(&auth)))
        .merge(auth::router(auth))
        .merge(
            infinidysk_webdav::router_with_shutdown(dav, webdav_stop.clone())
                .layer(axum::middleware::from_fn(mark_playback))
                .layer(axum::middleware::from_fn_with_state(
                    adoption,
                    crate::upgrade::adopt_webdav,
                )),
        )
        .layer(axum::middleware::from_fn(ui::serve));
    // Before routing, so probe calls reach the SAB route.
    let app = axum::middleware::map_request(probe_path).layer(app);
    let app = axum::middleware::map_request(crate::listener::refuse_http2).layer(app);
    // Outermost: a request below `network.url_base` moves onto the path the routes know.
    let app = axum::middleware::from_fn_with_state(
        crate::url_base::Base::new(&settings.network.url_base),
        crate::url_base::strip,
    )
    .layer(app);
    // The very outside, so answers of the layers above carry the headers too. Read per
    // request from the settings: a change applies at once.
    let app =
        axum::middleware::from_fn_with_state(Arc::clone(&config), crate::security_headers::apply)
            .layer(app);

    if !fuse {
        unread
            .record(&db)
            .await
            .context("starting read recording")?;
    }
    drop(unread);
    info!(addr = %listener.local_addr()?, "listening");
    let write_cutoff = crate::listener::WriteCutoff::new();
    let https_task = serve_https(
        &settings,
        &tls,
        &app,
        &idle_timeout,
        &write_cutoff,
        &cancel,
        boot.listen,
    )
    .await;
    let nntp_tasks = crate::nntp_listener::start(
        &settings,
        &tls,
        db.clone(),
        Arc::clone(&client),
        &cancel,
        boot.listen,
    )
    .await;
    let listener =
        crate::listener::Listener::new(listener, idle_timeout).with_cutoff(write_cutoff.clone());
    let server = axum::serve(listener, crate::listener::WithPeer(app))
        .with_graceful_shutdown(cancel.clone().cancelled_owned());
    let served = tokio::select! {
        served = server.into_future() => {
            served.context("serving HTTP")
        }
        () = async {
            cancel.cancelled().await;
            // A streaming response never ends on its own: end the HTTP reads so the
            // server can drain inside the window and the unread recording stays valid.
            let closed = stop_sessions.close_for_shutdown(&[Delivery::WebDav, Delivery::Play]);
            info!(closed, "ending open streams for shutdown");
            // End active WebDAV playback right away and refuse late opens, so connections
            // drain inside `DRAIN` while normal API replies (an update's 202) still flush.
            webdav_stop.trigger();
            tokio::time::sleep(SHUTDOWN_WRITE_GRACE).await;
            // Then cut stalled or trickling playback socket writes, so their bodies and
            // tracked read sessions drop before the final unread accounting runs, without
            // truncating unrelated HTTP responses.
            write_cutoff.trigger();
            tokio::time::sleep(DRAIN.saturating_sub(SHUTDOWN_WRITE_GRACE)).await;
        } => {
            warn!(reason = "open responses did not finish in time", "closing open connections");
            Ok(())
        }
    };
    cancel.cancel();
    webdav_stop.trigger();
    write_cutoff.trigger();
    if let Some(mut task) = repair_task
        && tokio::time::timeout(DRAIN, &mut task).await.is_err()
    {
        task.abort();
        warn!(
            reason = "repair finalization is still pending",
            "repair will reconcile after restart"
        );
    }
    if let Some(task) = https_task {
        task.abort();
    }
    for task in nntp_tasks {
        task.abort();
    }
    worker.abort();
    forwarder_task.abort();
    health_task.abort();
    discovery_task.abort();
    cleanup_task.abort();
    library_task.abort();
    maintenance_task.abort();
    update_task.abort();
    notifier_task.abort();
    warm_task.abort();
    optimize_task.abort();
    prowlarr_sync_task.abort();
    warden_task.abort();
    watchtower_task.abort();
    database.stop().await;
    // The server has stopped, so no request counts another use.
    if let Some(saver) = legacy_strm_saver {
        saver.finish(DRAIN).await;
    }
    if let Some(saver) = altmount_strm_saver {
        saver.finish(DRAIN).await;
    }
    let _ = scrobble_task.await;
    let _ = usage_task.await;
    // The server has stopped: what the access links used since the last tick.
    link_usage.access().flush_usage().await;
    let _ = metrics_task.await;
    let _ = quota_task.await;
    #[cfg(target_os = "linux")]
    if let Some(mount) = mount {
        let _ = mount.await;
    }
    // The mount has stopped, so no lookup counts another use of the old paths.
    if let Some(saver) = imported_paths_saver {
        saver.finish(DRAIN).await;
    }
    // Nothing reads files anymore: save the last read times before the database closes.
    unread_saver.finish(DRAIN, served.is_ok()).await;
    client.close(DRAIN).await;
    io_runtime.shutdown();
    db.close().await;
    info!("stopped");
    served.map(|()| {
        if restart.load(Ordering::Relaxed) {
            Exit::Restart
        } else {
            Exit::Stopped
        }
    })
}

/// Serves an Arr's probe calls, `…/infinidysk-probe-<nonce>/api`, as the SAB API.
async fn probe_path(mut req: Request) -> Request {
    if let Some(nonce) = crate::arr::nonce(req.uri().path()).map(str::to_owned) {
        let uri = req
            .uri()
            .query()
            .map_or_else(|| "/api".to_owned(), |q| format!("/api?{q}"));
        if let Ok(uri) = uri.parse() {
            *req.uri_mut() = uri;
            req.extensions_mut().insert(Probe(nonce));
        }
    }
    req
}

/// The external SABnzbd's completed folder the `/forwarded` tree serves, when forwarding is on.
fn external_root(fallback: &config::SabFallback) -> Option<std::path::PathBuf> {
    (fallback.enabled() && !fallback.completed_dir_local.is_empty())
        .then(|| std::path::PathBuf::from(&fallback.completed_dir_local))
}

fn set_rules(queue: &Queue, settings: &Settings) {
    queue.update_rules(|r| {
        r.check_percent = settings.health.import_check_percent;
        r.verify_article_offsets = settings.queue.verify_article_offsets;
        r.blocklist.clone_from(&settings.queue.extra_blocklist);
        r.stream_compressed = settings.archives.stream_compressed();
    });
    // Without a URL nothing can be forwarded, so no category opts in.
    queue.set_forward_categories(if settings.sab_fallback.enabled() {
        settings.sab_fallback.categories.clone()
    } else {
        Vec::new()
    });
}

/// Arr apps flag the SAB category folders as missing until something lands in them.
async fn add_categories(queue: &Queue, settings: &Settings) {
    let categories: Vec<&str> = settings.sab.categories().filter(|c| *c != "*").collect();
    if let Err(error) = queue.add_categories(&categories).await {
        warn!(reason = %error, "could not create the category folders");
    }
}

/// Enabled instances; health repairs through those whose profile supports it.
pub(crate) fn arr_instances(instances: &[config::ArrInstance]) -> Vec<Arr> {
    instances.iter().filter(|a| a.enabled).map(to_arr).collect()
}

pub(crate) fn to_arr(a: &config::ArrInstance) -> Arr {
    Arr {
        id: a.id,
        name: a.name.clone(),
        profile: match a.profile {
            config::ArrProfile::Sonarr => Profile::Sonarr,
            config::ArrProfile::Radarr => Profile::Radarr,
            config::ArrProfile::Lidarr => Profile::Lidarr,
            config::ArrProfile::Chaptarr => Profile::Chaptarr,
            config::ArrProfile::Whisparr => Profile::Whisparr,
            config::ArrProfile::Sportarr => Profile::Sportarr,
            config::ArrProfile::HolyArrs => Profile::HolyArrs,
        },
        url: a.url.clone(),
        api_key: a.api_key.0.clone(),
    }
}

/// Whether imports analyze their STRM files: the setting applies to STRM mode only.
fn strm_probe(s: &Settings) -> bool {
    s.imports.strategy.writes_strm() && s.imports.strm_probe
}

/// The rule of the category folder `folder`, if one is set.
fn category_rule(rules: &[config::CategoryHealth], folder: &str) -> Option<CategoryRule> {
    let rule = rules
        .iter()
        .find(|r| r.category.eq_ignore_ascii_case(folder))?;
    Some(CategoryRule {
        sample_percent: rule.check_percent.map(|p| p.clamp(5, 100)),
        auto_repair: rule.auto_repair,
        par2_repair: rule.par2_repair,
        unowned_action: rule.unowned_action.map(unowned_action),
        recheck_days: rule.recheck_days,
    })
}

const fn unowned_action(action: config::UnownedAction) -> UnownedAction {
    match action {
        config::UnownedAction::Delete => UnownedAction::Delete,
        config::UnownedAction::ActionNeeded => UnownedAction::ActionNeeded,
    }
}

fn health_settings(h: &config::Health) -> HealthSettings {
    HealthSettings {
        enabled: h.enabled,
        sample_percent: h.check_percent,
        auto_repair: h.auto_repair,
        degraded_tolerance: h.degraded_tolerance,
        unowned_action: unowned_action(h.unowned_action),
        media_probe: h.media_probe,
        recheck_days: None,
    }
}

/// Counts an import at a 100 % sample as its files' first health check.
struct FirstCheck {
    settings: watch::Receiver<HealthSettings>,
    /// ffprobe is there to analyze good files.
    analyzes: bool,
}

impl Verifier for FirstCheck {
    fn verify<'a>(
        &'a self,
        articles: &'a dyn Articles,
        output: &'a Output,
        posted: Option<i64>,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<infinidysk_db::FirstCheck>, import::Error>>
                + Send
                + 'a,
        >,
    > {
        let analyze = self.analyzes && self.settings.borrow().media_probe;
        Box::pin(async move {
            let name = output.path.last().map_or("", String::as_str);
            infinidysk_health::first_check(articles, &output.meta, name, posted, analyze)
                .await
                .map_err(|error| match error {
                    Unverified::Damaged(message) => import::Error::Missing(message),
                    Unverified::Inconclusive(error) => import::Error::Retry(error),
                })
        })
    }
}

/// Starts the HTTPS server next to the HTTP one when `tls.https_enabled` is on. It serves
/// the same application with the shared certificate, on `tls.https_port` and the address
/// HTTP listens on. A port that cannot be bound is logged and leaves HTTP running: the web
/// interface must stay reachable to fix the setting.
async fn serve_https<S>(
    settings: &Settings,
    tls: &crate::tls::Tls,
    app: &S,
    idle_timeout: &crate::listener::SharedTimeout,
    cutoff: &crate::listener::WriteCutoff,
    cancel: &CancellationToken,
    http: SocketAddr,
) -> Option<tokio::task::JoinHandle<()>>
where
    S: tower::Service<
            axum::extract::Request,
            Response = axum::response::Response,
            Error = std::convert::Infallible,
        > + Clone
        + Send
        + Sync
        + 'static,
    S::Future: Send,
{
    if !settings.tls.https_enabled {
        return None;
    }
    let addr = SocketAddr::new(http.ip(), settings.tls.https_port);
    let started = async {
        let tcp = TcpListener::bind(addr)
            .await
            .with_context(|| format!("binding {addr}"))?;
        let config = tls.server_config(&[b"http/1.1"])?;
        let listener = crate::listener::TlsListener::new(
            tcp,
            config,
            Arc::clone(idle_timeout),
            cutoff.clone(),
        )?;
        anyhow::Ok(listener)
    }
    .await;
    match started {
        Ok(listener) => {
            info!(%addr, "listening for HTTPS");
            let app = app.clone();
            let cancel = cancel.clone();
            Some(spawn_named("https-server", async move {
                let served = axum::serve(listener, crate::listener::WithTlsPeer(app))
                    .with_graceful_shutdown(cancel.cancelled_owned())
                    .await;
                if let Err(error) = served {
                    warn!(reason = %error, "the HTTPS server stopped");
                }
            }))
        }
        Err(error) => {
            warn!(reason = %format!("{error:#}"), "HTTPS is switched on but could not start; HTTP keeps serving");
            None
        }
    }
}

/// Tags connections whose `WebDAV` `GET` returns a playback body, so the shutdown write
/// cutoff ends stalled or trickling playback without cutting unrelated HTTP responses
/// early. It marks after the handler returns and before any byte is written, so a shutdown
/// `503` or a queued NZB download keeps the normal drain.
async fn mark_playback(request: Request, next: axum::middleware::Next) -> axum::response::Response {
    let mark = request
        .extensions()
        .get::<crate::listener::PlaybackMark>()
        .cloned();
    let response = next.run(request).await;
    if let Some(mark) = mark
        && response
            .extensions()
            .get::<infinidysk_webdav::PlaybackBody>()
            .is_some()
    {
        mark.mark();
    }
    response
}

/// Settings a save applies without a restart.
pub struct Live {
    /// Polls a feed a save added without waiting for the next tick.
    feeds: Arc<crate::feeds::Feeds>,
    client: Arc<Client>,
    dav: Arc<WebDav>,
    cache: Arc<Cache>,
    arr: watch::Sender<Vec<Arr>>,
    health: watch::Sender<HealthSettings>,
    health_rules: watch::Sender<Vec<config::CategoryHealth>>,
    /// The external SABnzbd that unstreamable NZBs are forwarded to.
    sab_fallback: watch::Sender<config::SabFallback>,
    /// Last applied, so saves that leave providers alone keep warm connections.
    providers: Mutex<Vec<config::Provider>>,
    quotas: Arc<Quotas>,
    pub(crate) bandwidth: Arc<Bandwidth>,
    pub(crate) connections: Arc<Connections>,
    /// The connection limit of each provider account.
    pub(crate) accounts: Accounts,
    /// Wakes the cleanup after a retention change.
    cleanup: Arc<Notify>,
    /// What FUSE mounted; changing it needs a restart.
    mount_dir: String,
    /// `mount.fuse` as saved at startup.
    fuse: bool,
    epoch_times: bool,
    /// Tuning at startup, for the parts that need a restart.
    tuning: Tuning,
    /// The disk cache folder when none is saved: `cache` in the config folder.
    default_cache_dir: String,
    experiments: Vec<String>,
    par2_repair: bool,
    /// The rclone RC client is built at startup.
    rclone_rc: config::RcloneRc,
    handoff: Arc<crate::handoff::Writer>,
    /// The certificate shared by HTTPS and the NNTP listener; a save reloads it live.
    tls: crate::tls::Tls,
    /// `tls.https_enabled` and `tls.https_port` as saved at startup: the HTTPS server binds
    /// once.
    https: (bool, u16),
    /// `nntp_listener` as saved at startup: its ports and limits apply after a restart.
    nntp_listener: config::NntpListener,
}

impl Live {
    pub async fn apply(&self, settings: &Settings) -> anyhow::Result<()> {
        self.quotas.configure(&settings.providers);
        self.bandwidth.set_limit(download_limit(settings));
        self.connections
            .set_cap(settings.network.max_connections.map(usize::from));
        self.cache.set_bandwidth_limit(download_limit(settings));
        {
            // Quota edits apply through the shared usage counters, without new pools.
            let pools = |providers: &[config::Provider]| -> Vec<config::Provider> {
                providers
                    .iter()
                    .map(|p| config::Provider {
                        quota: None,
                        ..p.clone()
                    })
                    .collect()
            };
            let mut current = self
                .providers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if pools(&current) != pools(&settings.providers) {
                self.client.replace(providers(
                    &settings.providers,
                    &self.quotas,
                    &self.bandwidth,
                    &self.connections,
                    &self.accounts,
                )?);
                current.clone_from(&settings.providers);
                drop(current);
                let client = Arc::clone(&self.client);
                spawn_named(
                    "provider-warm",
                    async move { client.warm_after_retire().await },
                );
            }
        }
        {
            // Replaced STRM keys and C#'s earlier form are the library converter's.
            let mut current = self
                .dav
                .access
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *current = Access {
                previous_strm: std::mem::take(&mut current.previous_strm),
                legacy_strm: current.legacy_strm.take(),
                altmount_strm: current.altmount_strm.take(),
                ..access(settings)
            };
        }
        self.dav
            .set_idle_timeout(u64::from(settings.webdav.idle_timeout_seconds));
        self.arr
            .send_replace(arr_instances(&settings.arr_instances));
        self.health.send_replace(health_settings(&settings.health));
        self.health_rules
            .send_replace(settings.health.categories.clone());
        self.feeds.wake();
        self.sab_fallback.send_if_modified(|current| {
            let changed = *current != settings.sab_fallback;
            if changed {
                current.clone_from(&settings.sab_fallback);
            }
            changed
        });
        self.dav
            .queue
            .set_concurrency(settings.queue.concurrency.into());
        self.dav
            .queue
            .db()
            .set_nzb_retention_days(settings.queue.nzb_retention_days);
        self.dav
            .queue
            .db()
            .set_history_retention_days(settings.queue.history_retention_days);
        self.cleanup.notify_one();
        set_rules(&self.dav.queue, settings);
        self.dav.queue.set_strm_probe(strm_probe(settings));
        self.handoff.configure(settings);
        add_categories(&self.dav.queue, settings).await;
        let tuning = effective_tuning(&settings.performance, &self.default_cache_dir);
        crate::metrics::warn_memory_budget(&settings.performance);
        self.dav
            .vfs
            .set_read_ahead_policy(read_ahead(&settings.performance));
        self.dav.vfs.set_budget(
            usize::try_from(u64::from(tuning.read_ahead_memory_mb) * MB).unwrap_or(usize::MAX),
        );
        if let Err(error) = self.tls.configure(settings) {
            tracing::warn!(reason = %format!("{error:#}"), "could not apply the TLS settings");
        }
        self.dav.vfs.set_read_ahead_hedges(tuning.read_ahead_hedges);
        self.dav.vfs.set_read_ahead_repair(
            (settings.repair.readahead_enabled && infinidysk_core::experiment("par2-repair"))
                .then_some(settings.repair.readahead_window_seconds),
        );
        self.dav
            .vfs
            .set_gap_tolerance(settings.health.degraded_tolerance);
        self.dav.vfs.set_subtitles(settings.library.subtitles);
        self.dav
            .vfs
            .set_external_root(external_root(&settings.sab_fallback));
        self.dav
            .vfs
            .set_season_pack_split(settings.imports.season_pack_split);
        self.dav
            .vfs
            .set_max_connections_per_stream(settings.play.max_connections_per_stream());
        self.dav.vfs.set_geometry_ttl(Duration::from_secs(u64::from(
            settings.play.geometry_cache_ttl_seconds(),
        )));
        self.cache
            .configure(&cache_config(&tuning, &settings.imports))
            .await;
        // A new cache directory starts without the pinned set; re-apply it from the db.
        crate::pin::apply_pinned(self.dav.vfs.db(), &self.cache).await;
        Ok(())
    }

    /// Whether applying `settings` needs a restart. The per-file read-ahead, the shared
    /// read-ahead budget, the repair read-ahead window, the read-ahead races and the gap
    /// tolerance resize live; the metadata cache capacity and the FUSE knobs are fixed at
    /// startup.
    pub fn restart_required(&self, settings: &Settings) -> bool {
        let tuning = settings.performance.effective();
        settings.mount.dir != self.mount_dir
            || settings.mount.fuse != self.fuse
            || settings.mount.epoch_times != self.epoch_times
            || settings.webdav.client_delete != self.dav.vfs.can_remove()
            || tuning.meta_cache_mb != self.tuning.meta_cache_mb
            || tuning.fuse_max_readahead_kb != self.tuning.fuse_max_readahead_kb
            || tuning.fuse_max_background != self.tuning.fuse_max_background
            || settings.experiments != self.experiments
            || settings.health.par2_repair != self.par2_repair
            || (settings.tls.https_enabled, settings.tls.https_port) != self.https
            || settings.nntp_listener != self.nntp_listener
            || ((settings.rclone_rc.enabled || self.rclone_rc.enabled)
                && settings.rclone_rc != self.rclone_rc)
    }

    pub const fn cache(&self) -> &Arc<Cache> {
        &self.cache
    }

    /// The certificate shared by the HTTPS web interface and the NNTP listener.
    pub const fn tls(&self) -> &crate::tls::Tls {
        &self.tls
    }

    pub fn quotas(&self) -> &Quotas {
        &self.quotas
    }

    pub fn mount_dir(&self) -> &str {
        &self.mount_dir
    }

    /// The disk cache folder when none is saved.
    pub fn default_cache_dir(&self) -> &str {
        &self.default_cache_dir
    }

    /// Whether this process serves the built-in FUSE mount; not whether it is mounted.
    pub const fn fuse_enabled(&self) -> bool {
        fuse_enabled(self.fuse)
    }

    /// Checks that STRM files can be written in `dir` under `imports`, the settings being
    /// saved.
    pub async fn probe_strm_dir(&self, dir: &str, imports: &config::Imports) -> Result<(), String> {
        self.handoff.probe(dir, imports).await
    }
}

const fn fuse_enabled(setting: bool) -> bool {
    setting && cfg!(target_os = "linux")
}

/// Why the built-in mount is not served.
const fn fuse_off_reason(setting: bool) -> &'static str {
    if setting {
        "FUSE mounts need Linux; use WebDAV"
    } else {
        "turned off in Settings → Mount"
    }
}

fn read_ahead(performance: &config::Performance) -> ReadAhead {
    if let Some(mb) = performance.read_ahead_mb {
        return ReadAhead::Fixed(u64::from(mb) * MB);
    }
    let bytes = u64::from(performance.preset.tuning().read_ahead_mb) * MB;
    match performance.preset {
        config::Preset::LowResources => ReadAhead::Fixed(bytes),
        config::Preset::Balanced | config::Preset::MaxPlayback => ReadAhead::Adaptive(bytes),
    }
}

/// [`config::Performance::effective`], with the disk cache in `default_cache_dir` unless a
/// folder is saved.
pub(crate) fn effective_tuning(
    performance: &config::Performance,
    default_cache_dir: &str,
) -> Tuning {
    let mut tuning = performance.effective();
    if performance.disk_cache_dir.is_none() {
        default_cache_dir.clone_into(&mut tuning.disk_cache_dir);
    }
    tuning
}

fn cache_config(tuning: &Tuning, imports: &config::Imports) -> CacheConfig {
    CacheConfig {
        memory_enabled: tuning.memory_cache_enabled,
        memory_bytes: u64::from(tuning.memory_cache_mb) * MB,
        disk: tuning.disk_cache_enabled.then(|| DiskConfig {
            dir: tuning.disk_cache_dir.clone().into(),
            max_bytes: u64::from(tuning.disk_cache_gb) * 1000 * MB,
            max_age: Duration::from_secs(u64::from(tuning.disk_cache_max_age_hours) * 3600),
            file_mode: imports.cache_mode(),
            edge_bytes: u64::from(tuning.edge_cache_gb.min(tuning.disk_cache_gb)) * 1000 * MB,
        }),
    }
}

pub(crate) fn access(settings: &Settings) -> Access {
    let webdav = &settings.webdav;
    let read_only = (!webdav.read_only_user.trim().is_empty()
        && !webdav.read_only_password.0.is_empty())
    .then(|| Credential {
        user: webdav.read_only_user.clone(),
        password: webdav.read_only_password.0.clone(),
        hash_key: webdav.hash_key.0.clone(),
    });
    Access {
        auth: DavAuth::Basic(Basic {
            admin: Credential {
                user: webdav.user.clone(),
                password: webdav.password.0.clone(),
                hash_key: webdav.hash_key.0.clone(),
            },
            read_only,
        }),
        download_key: Some(webdav.download_key.0.clone()),
        link_key: Some(settings.auth.session_key.0.clone()).filter(|k| !k.is_empty()),
        strm_key: Some(settings.imports.strm_key.0.clone()).filter(|k| !k.is_empty()),
        previous_strm: Vec::new(),
        legacy_strm: None,
        altmount_strm: None,
        trusted_proxies: settings
            .network
            .trusted_proxies
            .iter()
            .filter_map(|p| infinidysk_core::proxy::parse_proxy(p))
            .collect(),
        ip_block: crate::auth::ip_block_policy(settings),
    }
}

/// Bytes per second.
pub(crate) fn download_limit(settings: &Settings) -> Option<u64> {
    settings
        .network
        .download_limit_mb_per_s
        .map(|mb| u64::from(mb) * MB)
}

pub(crate) fn providers(
    providers: &[config::Provider],
    quotas: &Quotas,
    bandwidth: &Arc<Bandwidth>,
    connections: &Arc<Connections>,
    accounts: &Accounts,
) -> anyhow::Result<Vec<Provider>> {
    accounts.configure(providers);
    let enabled: Vec<_> = providers.iter().filter(|p| p.enabled).collect();
    let primary = enabled.iter().map(|p| p.priority).min();
    if enabled.is_empty() {
        warn!(
            reason = "no Usenet provider is enabled",
            "imports and playback stay unavailable until a provider is added"
        );
    }
    let downloads = Downloads::new(
        enabled
            .iter()
            .map(|p| usize::from(p.max_connections) * pipeline_depth(p))
            .sum(),
    );
    let weight_large = infinidysk_core::experiment("weight-large");
    enabled
        .into_iter()
        .map(|p| {
            let config = PoolConfig {
                max_connections: p.max_connections.into(),
                pipeline_depth: pipeline_depth(p),
                idle_timeout: IDLE_TIMEOUT,
                min_connections: if Some(p.priority) == primary {
                    WARM_FLOOR.min(p.max_connections.into())
                } else {
                    0
                },
            };
            Ok(Provider {
                pool: Pool::new(
                    endpoint(p)?
                        .with_usage(quotas.usage(p.id))
                        .with_bandwidth(Arc::clone(bandwidth)),
                    config,
                    Arc::clone(&downloads),
                )?
                .with_weight_large(weight_large)
                .with_connections(Arc::clone(connections))
                .with_account(accounts.of(p)),
                key: p.id.to_string(),
                name: if p.name.is_empty() {
                    p.hostname.clone()
                } else {
                    p.name.clone()
                },
                priority: p.priority,
                backbone: p.backbone.clone(),
            })
        })
        .collect::<Result<Vec<_>, infinidysk_nntp::Error>>()
        .context("configuring Usenet providers")
}

/// BODY requests in flight per connection; a `pipe<N>` experiment overrides it.
pub(crate) fn pipeline_depth(p: &config::Provider) -> usize {
    infinidysk_core::experiments()
        .iter()
        .find_map(|e| e.strip_prefix("pipe")?.parse().ok())
        .unwrap_or_else(|| p.pipeline_depth.into())
}

pub(crate) fn endpoint(p: &config::Provider) -> Result<Endpoint, infinidysk_nntp::Error> {
    let credentials = (!p.username.is_empty()).then(|| Credentials {
        username: p.username.clone(),
        password: p.password.0.clone(),
    });
    let tls = if p.tls {
        TlsMode::Verified
    } else {
        TlsMode::Plain
    };
    Endpoint::new(
        p.hostname.clone(),
        p.port,
        tls,
        credentials,
        PROVIDER_TIMEOUT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_read_ahead_respects_explicit_limits_and_low_resources() {
        let mut performance = config::Performance::default();
        assert_eq!(read_ahead(&performance), ReadAhead::Adaptive(60 * MB));
        performance.read_ahead_mb = Some(60);
        assert_eq!(read_ahead(&performance), ReadAhead::Fixed(60 * MB));
        performance.read_ahead_mb = None;
        performance.preset = config::Preset::LowResources;
        assert_eq!(read_ahead(&performance), ReadAhead::Fixed(20 * MB));
        performance.preset = config::Preset::MaxPlayback;
        assert_eq!(read_ahead(&performance), ReadAhead::Adaptive(150 * MB));
    }

    const PG: &str = "postgres://u:p@127.0.0.1:1/x";

    /// A saved `WebDAV` password is stored as an HMAC, and Basic auth still accepts the
    /// password that was typed, for the admin and the read-only login.
    #[tokio::test]
    async fn webdav_access_accepts_the_typed_password_of_a_stored_hash() {
        use base64::Engine as _;
        use infinidysk_config::{ConfigStore, Secret};

        let path = std::env::temp_dir().join(format!("infinidysk-dav-{}.sqlite", ItemId::new()));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("connect");
        let mut store = ConfigStore::load(db, []).await.expect("load");
        let mut next = store.settings().clone();
        next.webdav.password = Secret("typed-admin-pass".to_owned());
        next.webdav.read_only_user = "reader".to_owned();
        next.webdav.read_only_password = Secret("typed-reader-pass".to_owned());
        store.save(next).await.expect("save");
        assert_ne!(store.settings().webdav.password.0, "typed-admin-pass");

        let Access { auth, .. } = access(store.settings());
        let sign_in = |user: &str, password: &str| {
            let token =
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                axum::http::header::AUTHORIZATION,
                axum::http::HeaderValue::from_str(&format!("Basic {token}")).expect("ASCII"),
            );
            infinidysk_webdav::authorized(&auth, &headers)
        };
        let admin = Some(infinidysk_webdav::Clearance::Admin);
        let read_only = Some(infinidysk_webdav::Clearance::ReadOnly);
        assert_eq!(sign_in("admin", "typed-admin-pass"), admin);
        assert_eq!(sign_in("reader", "typed-reader-pass"), read_only);
        assert_eq!(sign_in("admin", "typed-reader-pass"), None);
        assert_eq!(sign_in("admin", &store.settings().webdav.password.0), None);
    }

    #[tokio::test]
    async fn import_and_health_samples_are_routed_independently() {
        let path =
            std::env::temp_dir().join(format!("infinidysk-samples-{}.sqlite", ItemId::new()));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("connect");
        let queue = Queue::new(db.clone(), Arc::new(Client::new([])));

        for (health_percent, import_percent, verify) in [(5, 100, false), (100, 5, true)] {
            let settings = Settings {
                queue: config::Queue {
                    verify_article_offsets: verify,
                    ..config::Queue::default()
                },
                health: config::Health {
                    check_percent: health_percent,
                    import_check_percent: import_percent,
                    ..config::Health::default()
                },
                ..Settings::default()
            };
            set_rules(&queue, &settings);
            queue.update_rules(|rules| {
                assert_eq!(rules.check_percent, import_percent);
                assert_eq!(rules.verify_article_offsets, verify);
            });
            assert_eq!(
                health_settings(&settings.health).sample_percent,
                health_percent
            );
        }

        drop(queue);
        db.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn the_base_folder_follows_the_setting_then_the_sqlite_file() {
        let setting = Some(Path::new("/srv/infinidysk"));
        assert_eq!(
            base_dir(None, "sqlite:/config/infinidysk.sqlite"),
            Path::new("/config")
        );
        assert_eq!(
            base_dir(None, "sqlite:/data/infinidysk.sqlite"),
            Path::new("/data")
        );
        assert_eq!(base_dir(None, PG), Path::new("/config"));
        assert_eq!(base_dir(setting, PG), Path::new("/srv/infinidysk"));
        assert_eq!(
            base_dir(setting, "sqlite:/data/infinidysk.sqlite"),
            Path::new("/srv/infinidysk")
        );
    }

    #[test]
    fn the_setting_must_be_an_absolute_path() {
        assert!(config_dir_setting(None).expect("unset").is_none());
        assert_eq!(
            config_dir_setting(Some("/srv/infinidysk")).expect("absolute"),
            Some(PathBuf::from("/srv/infinidysk"))
        );
        for value in ["", "config", "./config"] {
            let error = config_dir_setting(Some(value)).expect_err(value);
            assert!(
                error.to_string().contains("INFINIDYSK_CONFIG_DIR"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn prepare_creates_the_folder_and_leaves_nothing_behind() {
        let root = std::env::temp_dir().join(format!("infinidysk-home-{}", ItemId::new()));
        let dir = root.join("data");
        prepare(&dir).expect("prepared");
        assert_eq!(std::fs::read_dir(&dir).expect("created").count(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_saved_disk_cache_folder_wins_over_the_config_folder() {
        let saved = config::Performance {
            disk_cache_dir: Some("/fast/cache".to_owned()),
            ..config::Performance::default()
        };
        assert_eq!(
            effective_tuning(&saved, "/srv/infinidysk/cache").disk_cache_dir,
            "/fast/cache"
        );
        assert_eq!(
            effective_tuning(&config::Performance::default(), "/srv/infinidysk/cache")
                .disk_cache_dir,
            "/srv/infinidysk/cache"
        );
    }
}
