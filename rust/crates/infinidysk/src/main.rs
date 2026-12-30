use std::os::unix::process::CommandExt as _;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context as _;
use infinidysk::app::{self, Boot, Exit};
use infinidysk::instance::{Attempt, Error as LockError, InstanceLock};
use infinidysk::logs::{self, Capture};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

#[cfg(feature = "tokio-console")]
mod console;

fn main() -> anyhow::Result<()> {
    // Tune glibc arenas and thresholds before Tokio spawns worker threads.
    let allocator = infinidysk_allocator::configure();
    // Run the primary Tokio runtime on one `current_thread` reactor wired as shard 0 of
    // `IoRuntime` so NNTP I/O, streaming, cache, and WebDAV/FUSE stay cache-hot without
    // cross-core work-stealing contention; overflow shards spill onto dedicated OS
    // threads if shard 0 saturates, while blocking work still uses `spawn_blocking`.
    let config = infinidysk_nntp::IoRuntimeConfig::default();
    let hooks = infinidysk_nntp::PrimaryHooks::new(config);
    let park = hooks.clone();
    let unpark = hooks.clone();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_park(move || park.on_park())
        .on_thread_unpark(move || unpark.on_unpark())
        .build()?
        .block_on(run(allocator, hooks))
}

async fn run(
    allocator: infinidysk_allocator::Applied,
    primary: infinidysk_nntp::PrimaryHooks,
) -> anyhow::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("reset-password")) {
        if std::env::args_os().nth(2).is_some() {
            eprintln!("usage: infinidysk reset-password");
            std::process::exit(2);
        }
        if let Err(reason) = app::reset_password().await {
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .init();
            tracing::warn!(%reason, "could not reset the admin password");
            std::process::exit(1);
        }
        println!("Admin password reset. Start infinidysk and sign in again.");
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("openapi") {
        println!("{}", infinidysk::admin::openapi_json()?);
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("import-report") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        if args.first().is_some_and(|a| a == "--from") {
            let lines = infinidysk::upgrade::ReportProgress::default();
            let progress = |p| {
                if let Some(line) = lines.line(p, std::time::Instant::now()) {
                    eprintln!("{line}");
                }
            };
            print!(
                "{}",
                infinidysk::upgrade::source_report(&args[1..], progress).await?
            );
            return Ok(());
        }
        let home = app::home_from_env()?;
        let config = std::env::args()
            .nth(2)
            .map_or_else(|| home.clone(), std::path::PathBuf::from);
        let default_cache_dir = home.join("cache").display().to_string();
        eprintln!(
            "Reading the 1.x install in {}. A large install takes a few minutes; the report prints when done.",
            config.display()
        );
        let lines = infinidysk::upgrade::ReportProgress::default();
        let progress = |p| {
            if let Some(line) = lines.line(p, std::time::Instant::now()) {
                eprintln!("{line}");
            }
        };
        let report = infinidysk::upgrade::report(&config, &default_cache_dir, progress).await?;
        print!("{report}");
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("import-rollback") {
        let _stderr = tracing_subscriber::registry()
            .with(logs::filter(std::env::var("RUST_LOG").ok().as_deref()))
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .set_default();
        let args: Vec<String> = std::env::args().skip(2).collect();
        print!("{}", infinidysk::upgrade::source_rollback(&args).await?);
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        let listen = infinidysk::app::listen_from_env()?;
        match infinidysk::healthcheck::probe(listen).await {
            Ok(body) => println!("{body}"),
            // An expected answer, not a crash: one line, no backtrace.
            Err(error) => {
                eprintln!("unhealthy: {error:#}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    // Checked before anything reads it, so a folder infinidysk cannot use stops with one line.
    let setting = match app::config_dir_from_env() {
        Ok(setting) => setting,
        Err(error) => {
            tracing_subscriber::fmt().init();
            let reason = format!("{error:#}");
            tracing::warn!(
                %reason,
                "cannot use INFINIDYSK_CONFIG_DIR; fix the setting or the folder's permissions, then restart"
            );
            std::process::exit(1);
        }
    };
    // Taken before anything reads the folder, so the selection, the logs and the database
    // are those the previous owner left once it exited. Held until `main` returns, after
    // `serve` has stopped the workers and unmounted.
    let _instance = {
        // Logs only to stderr while waiting: the persisted logs belong to the owner.
        let _stderr = tracing_subscriber::registry()
            .with(logs::filter(std::env::var("RUST_LOG").ok().as_deref()))
            .with(
                tracing_subscriber::fmt::layer().with_writer(logs::Redacting::new(std::io::stderr)),
            )
            .set_default();
        own_config_folder(&app::home(setting.as_deref())).await?
    };
    // Declared after `_instance`. Locals drop in reverse order, so on every return and
    // unwind the log queue is closed first, and only then may a waiting server take the
    // config folder. A close that ran out of time on a stalled log folder leaves the writer
    // thread running: it may write its queued lines after that, for as long as this process
    // lives.
    let _logs = logs::CloseOnDrop;
    let boot = Boot::from_env(setting.as_deref())?;
    let (capture, unkept) = match Capture::persisted(&boot.log_dir, (boot.uid, boot.gid)) {
        Ok(capture) => (capture, None),
        Err(error) => (Capture::MEMORY, Some(error)),
    };
    let filter = logs::filter(std::env::var("RUST_LOG").ok().as_deref());
    #[cfg(not(feature = "tokio-console"))]
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(logs::Redacting::new(std::io::stdout)))
        .with(capture)
        .init();
    #[cfg(feature = "tokio-console")]
    console::init(filter, capture);
    tracing::info!(dir = %boot.home.display(), "using the config folder");
    if infinidysk_allocator::SUPPORTED {
        tracing::info!(
            arena_max_applied = allocator.arena_max,
            mmap_threshold_applied = allocator.mmap_threshold,
            trim_threshold_applied = allocator.trim_threshold,
            "configured glibc allocator defaults"
        );
    }
    if let Some(error) = unkept {
        tracing::warn!(
            dir = %boot.log_dir.display(),
            reason = %error,
            "logs are not kept across restarts: directory is not writable"
        );
    }
    let listener = TcpListener::bind(boot.listen)
        .await
        .with_context(|| format!("listening on {}", boot.listen))?;
    let cancel = CancellationToken::new();
    let mut term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let stop = cancel.clone();
    let signalled = Arc::new(AtomicBool::new(false));
    let signal_seen = Arc::clone(&signalled);
    infinidysk_nntp::spawn_named("shutdown-signal", async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        tracing::info!("shutting down");
        signal_seen.store(true, Ordering::Relaxed);
        stop.cancel();
    });
    let serve_fut =
        app::serve_with_primary(listener, &boot, std::env::vars(), cancel, Some(primary));
    #[expect(
        clippy::large_futures,
        reason = "serve is one large wiring future; Box::pin would require a 'static boot"
    )]
    let exit = match serve_fut.await {
        Ok(exit) => exit,
        // Invalid saved settings are a known failure: one line, no backtrace.
        Err(error)
            if matches!(
                error.downcast_ref::<infinidysk::config::Error>(),
                Some(infinidysk::config::Error::Invalid { .. })
            ) =>
        {
            let reason = format!("{error:#}");
            let message = "the saved settings are invalid; fix them or override them with INFINIDYSK__ variables, then restart";
            // A stricter RUST_LOG must not hide why startup stopped.
            if tracing::enabled!(tracing::Level::WARN) {
                tracing::warn!(%reason, "{message}");
            } else {
                eprintln!("{message}: {reason}");
            }
            // `exit` runs no destructors: the queued lines, the warning above among them, are
            // written here, on a best effort.
            logs::close();
            std::process::exit(1);
        }
        Err(error) => return Err(error),
    };
    // A stop signal during a restart wins: the container is being stopped.
    if exit == Exit::Restart && !signalled.load(Ordering::Relaxed) {
        let exe = std::env::current_exe().context("finding the binary to restart")?;
        tracing::info!("starting again");
        // `exec` runs no destructors: the queued lines are written here, on a best effort.
        logs::close();
        let error = Command::new(exe).args(std::env::args_os().skip(1)).exec();
        return Err(error).context("restarting");
    }
    Ok(())
}

/// Waits until no other infinidysk runs on `home`, then holds it. A lock file that cannot
/// be opened stops startup, because the owner may still be running. A missing folder or a
/// filesystem without file locks leaves the folder unlocked, with one warning.
async fn own_config_folder(home: &std::path::Path) -> anyhow::Result<Option<InstanceLock>> {
    match InstanceLock::try_acquire(home) {
        Ok(Attempt::Acquired(lock)) => Ok(Some(lock)),
        Ok(Attempt::Busy(busy)) => {
            tracing::warn!(
                path = %busy.path().display(),
                reason = "another infinidysk is using this config folder",
                "waiting for the other server to stop before starting; it may still be shutting down"
            );
            let lock = tokio::task::spawn_blocking(move || busy.wait())
                .await
                .context("waiting for the config folder")?
                .context("locking the config folder")?;
            tracing::info!("the other server stopped; starting");
            Ok(Some(lock))
        }
        Err(LockError::Open { source, .. })
            if source.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            tracing::warn!(
                dir = %home.display(),
                reason = %source,
                "cannot open infinidysk.lock in the config folder; give it to PUID/PGID while infinidysk is stopped, then restart"
            );
            std::process::exit(1);
        }
        // No server can own a folder that does not exist yet.
        Err(LockError::Open { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!(
                dir = %home.display(),
                reason = %source,
                "cannot lock the config folder: it does not exist; a second server on it would not be stopped"
            );
            Ok(None)
        }
        Err(error @ LockError::Open { .. }) => {
            tracing::warn!(
                dir = %home.display(),
                reason = %error,
                "cannot open infinidysk.lock in the config folder; replace it with an empty file while infinidysk is stopped, then restart"
            );
            std::process::exit(1);
        }
        Err(error @ LockError::Lock { .. }) => {
            tracing::warn!(
                dir = %home.display(),
                reason = %error,
                "cannot lock the config folder; a second server on it would not be stopped"
            );
            Ok(None)
        }
    }
}
