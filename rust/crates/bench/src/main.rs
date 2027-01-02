//! Streaming benchmarks against an impaired loopback provider. Scenario and metric
//! names match the original suite so results compare against its baselines.
//!
//! `cargo run -p infinidysk-bench --release -- [--scenario <substring>] [--json <path>] [--trace] [--io dedicated|primary]`
//!
//! `--trace` traces each timed read and prints where the last one stalled.
//! `--scenario disk-` selects the disk-cache workloads documented in `disk_bench.rs`.
//! `--io` selects the client's NNTP I/O wiring, mirroring the app: `primary` (default)
//! co-locates shard 0 on a single-threaded client runtime, `dedicated` runs NNTP I/O on
//! separate shard threads beside a multi-threaded client runtime.

#![allow(clippy::cast_precision_loss)] // Byte counts stay far below 2^52.

mod archive_bench;
mod disk_bench;
mod repair_bench;
mod usage;

use std::error::Error;
use std::fmt::Write as _;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use infinidysk_core::ItemId;
use infinidysk_core::trace::{Summary, Trace};
use infinidysk_nntp::{
    Client, Credentials, Downloads, Endpoint, IoRuntime, IoRuntimeConfig, Pool, PoolConfig,
    PrimaryHooks, Provider, TlsMode,
};
use infinidysk_stream::{Cache, CacheConfig, DiskConfig, Layout, Segment, SegmentReader};
use infinidysk_testkit::{Corpus, Impairment, LoopbackServer};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::runtime::{Builder, Runtime};
use tokio::time;

const SEED: u64 = 1025;
const READ_SIZE: usize = 64 * 1024;
const WINDOW: Duration = Duration::from_millis(250);
const REPETITIONS: u32 = 3;
const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// A benchmark's own directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn create(parent: &Path, label: &str) -> std::io::Result<Self> {
        let dir = parent.join(format!("infinidysk-{label}-bench-{}", ItemId::new()));
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!(
                "could not remove benchmark directory {}: {error}",
                self.0.display()
            );
        }
    }
}

/// How the benchmark client wires its NNTP I/O runtime, mirroring the app (see
/// `serve_with_primary`). The paired gate runs both modes interleaved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum IoMode {
    /// NNTP I/O on dedicated shard threads beside a multi-threaded client runtime.
    Dedicated,
    /// Shard 0 co-located on a single-threaded client runtime, overflow shards lazy.
    Primary,
}

/// A remote provider: slow handshakes, per-response latency, per-connection bandwidth.
const REMOTE: Impairment = Impairment {
    handshake_delay: Duration::from_millis(150),
    response_delay: Duration::from_millis(40),
    bandwidth: Some(6_000_000),
};
/// Like [`REMOTE`] with handshakes already done by the warmup.
const PACED: Impairment = Impairment {
    handshake_delay: Duration::ZERO,
    ..REMOTE
};
const PLAIN: Impairment = Impairment {
    handshake_delay: Duration::ZERO,
    response_delay: Duration::ZERO,
    bandwidth: None,
};

fn write_report(path: &str, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = std::path::Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, contents)
}

#[allow(clippy::struct_excessive_bools)] // Flat flags keep every constructor explicit.
struct Scenario {
    name: &'static str,
    articles: usize,
    article_size: usize,
    connections: usize,
    width: usize,
    /// Reader window in segments; 0 derives it from read-ahead like the app does.
    prefetch: usize,
    impairment: Impairment,
    /// Timed runs reuse the warmup's open connections.
    warm: bool,
    /// The reader opens connections for its window alongside the first read.
    prewarm: bool,
    /// Original suite's throughput baseline in MB/s.
    baseline_mbps: Option<f64>,
    /// Serve every segment as a disk hit: memory cache off, the warmup fills the disk tier.
    disk: bool,
    /// Use TLS on the loopback server to include real TLS 1.3 decryption cost.
    tls: bool,
    /// Concurrent readers sharing one client pool (models multi-viewer contention).
    viewers: usize,
    bodies: BodyCount,
}

/// Uncached readers each fetch the full corpus. Pacing and contention can trigger hedges.
enum BodyCount {
    Exact,
    AtLeast,
}

const fn cold(name: &'static str, prewarm: bool, baseline_mbps: f64) -> Scenario {
    Scenario {
        name,
        articles: 342,
        article_size: 768 * KIB,
        connections: 20,
        width: 4,
        prefetch: 40,
        impairment: REMOTE,
        warm: false,
        prewarm,
        baseline_mbps: Some(baseline_mbps),
        disk: false,
        tls: false,
        viewers: 1,
        bodies: BodyCount::AtLeast,
    }
}

const fn paced(name: &'static str, width: usize, connections: usize) -> Scenario {
    Scenario {
        impairment: PACED,
        warm: true,
        prewarm: true,
        connections,
        width,
        baseline_mbps: None,
        ..cold(name, true, 0.0)
    }
}

/// Unimpaired loopback: measures client CPU cost rather than provider pacing.
const fn plain(
    name: &'static str,
    articles: usize,
    article_size: usize,
    connections: usize,
    width: usize,
    prefetch: usize,
    baseline_mbps: Option<f64>,
) -> Scenario {
    Scenario {
        name,
        articles,
        article_size,
        connections,
        width,
        prefetch,
        impairment: PLAIN,
        warm: true,
        prewarm: true,
        baseline_mbps,
        disk: false,
        tls: false,
        viewers: 1,
        bodies: BodyCount::Exact,
    }
}

/// Unimpaired TLS loopback for single-core saturation and multi-viewer sweeps.
const fn sat_tls(
    name: &'static str,
    articles: usize,
    article_size: usize,
    connections: usize,
    viewers: usize,
) -> Scenario {
    Scenario {
        name,
        articles,
        article_size,
        connections,
        width: 4,
        prefetch: 48,
        impairment: PLAIN,
        warm: true,
        prewarm: true,
        baseline_mbps: None,
        disk: false,
        tls: true,
        viewers,
        bodies: if viewers == 1 {
            BodyCount::Exact
        } else {
            BodyCount::AtLeast
        },
    }
}

/// Every segment served as a disk hit: memory cache off, the warmup fills the disk tier.
/// Paced so the warmup does not overrun the writer's queue and drop cache writes; the
/// timed runs make no BODY commands, so pacing only slows the warmup.
const fn disk_hit(name: &'static str) -> Scenario {
    Scenario {
        disk: true,
        ..paced(name, 4, 20)
    }
}

/// Paced provider with the app's window: `BENCH_READ_AHEAD_MB` (default 60) / article.
const fn prod(name: &'static str, articles: usize, article_size: usize) -> Scenario {
    Scenario {
        articles,
        article_size,
        prefetch: 0,
        ..paced(name, 4, 20)
    }
}

impl Scenario {
    fn prefetch(&self) -> usize {
        if self.prefetch > 0 {
            return self.prefetch;
        }
        let mb: usize = std::env::var("BENCH_READ_AHEAD_MB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        (mb * 1_000_000 / self.article_size).max(2)
    }
}

// The original suite's sustained baselines are unrunnable placeholders, so only the
// quick scenario carries one.
const SCENARIOS: &[Scenario] = &[
    prod("prod-4mib", 64, 4 * MIB),
    prod("prod-722kib", 363, 722 * KIB),
    cold("cold-ramp-256mib-w4", false, 36.263),
    cold("cold-ramp-256mib-w4-prewarm", true, 60.231),
    paced("paced-256mib-w1", 1, 20),
    paced("paced-256mib-w4", 4, 20),
    paced("paced-256mib-w8", 8, 20),
    paced("paced-256mib-w4-4conn", 4, 4),
    paced("paced-256mib-w4-40conn", 4, 40),
    disk_hit("disk-hit-256mib-w4"),
    plain("plain-http-like-w4", 8, 256 * KIB, 4, 4, 32, Some(359.673)),
    plain("profile-plain-http-like-w4", 64, 4 * MIB, 20, 4, 32, None),
    plain("sustained-plain-buffered-w1", 256, 4 * MIB, 20, 1, 16, None),
    plain("sustained-plain-buffered-w2", 256, 4 * MIB, 20, 2, 32, None),
    plain("sustained-plain-buffered-w4", 256, 4 * MIB, 20, 4, 64, None),
    plain(
        "sustained-plain-buffered-w8",
        256,
        4 * MIB,
        20,
        8,
        128,
        None,
    ),
    sat_tls("sat-tls-1v-20c", 512, MIB, 20, 1),
    sat_tls("sat-tls-1v-40c", 512, MIB, 40, 1),
    sat_tls("sat-tls-2v-40c", 512, MIB, 40, 2),
    sat_tls("sat-tls-4v-40c", 256, MIB, 40, 4),
];

fn main() -> Result<(), Box<dyn Error>> {
    let (mut filter, mut json_path, mut trace) = (String::new(), None, false);
    let mut io_mode = IoMode::Primary;
    let usage =
        "usage: [--scenario <substring>] [--json <path>] [--trace] [--io dedicated|primary]";
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--trace" {
            trace = true;
            continue;
        }
        match (arg.as_str(), args.next()) {
            ("--scenario", Some(value)) => filter = value,
            ("--json", Some(value)) => json_path = Some(value),
            ("--io", Some(value)) => {
                io_mode = match value.as_str() {
                    "dedicated" => IoMode::Dedicated,
                    "primary" => IoMode::Primary,
                    _ => return Err(usage.into()),
                };
            }
            _ => return Err(usage.into()),
        }
    }

    let mut selected = SCENARIOS
        .iter()
        .filter(|s| s.name.contains(&filter))
        .peekable();
    let seek = SEEK_SCENARIO.contains(filter.as_str());
    let archive = filter.starts_with("archive-") && archive_bench::matches(&filter);
    let playback = selected.peek().is_some() || seek;
    let repair = !playback && !archive && repair_bench::scenarios(&filter).next().is_some();
    // `disk-` also matches the playback suite's `disk-hit-256mib-w4`, so the prefix decides.
    let disk = filter.starts_with("disk-") && disk_bench::matches(&filter);
    let edge = filter == disk_bench::EDGE_SCENARIO;
    if !playback && !archive && !repair && !disk && !edge {
        return Err(format!("no scenario matches {filter:?}").into());
    }

    // Separate runtimes so server pacing never competes with client tasks for workers.
    let server_rt = Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    // The client runtime mirrors the app's NNTP I/O wiring: `primary` co-locates shard 0
    // on a single-threaded client runtime, `dedicated` runs NNTP I/O on separate shard
    // threads beside a multi-threaded client runtime.
    let io_config = IoRuntimeConfig::default();
    let primary = (io_mode == IoMode::Primary).then(|| PrimaryHooks::new(io_config));
    let client_rt = match &primary {
        Some(hooks) => {
            let park = hooks.clone();
            let unpark = hooks.clone();
            Builder::new_current_thread()
                .enable_all()
                .on_thread_park(move || park.on_park())
                .on_thread_unpark(move || unpark.on_unpark())
                .build()?
        }
        None => Builder::new_multi_thread().enable_all().build()?,
    };
    if edge {
        return disk_bench::edge_open(&server_rt, &client_rt, primary.as_ref());
    }
    if disk {
        if trace {
            return Err("--trace is not supported by the disk-cache scenarios".into());
        }
        return disk_bench::run(
            &filter,
            json_path.as_deref(),
            &server_rt,
            &client_rt,
            primary.as_ref(),
        );
    }
    if archive {
        if trace {
            return Err("--trace is not supported by the archive scenarios".into());
        }
        return archive_bench::run(
            &filter,
            json_path.as_deref(),
            &server_rt,
            &client_rt,
            primary.as_ref(),
        );
    }
    if repair {
        if trace {
            return Err("--trace is not supported by the PAR2 scenarios".into());
        }
        return repair_bench::run(
            &filter,
            json_path.as_deref(),
            &server_rt,
            &client_rt,
            primary.as_ref(),
        );
    }

    let mut json = String::new();
    let mut shape = None;
    let mut validation = Ok(());
    for scenario in selected {
        // Scenarios sharing a shape share one corpus; they are listed together.
        let key = (scenario.articles, scenario.article_size);
        let (corpus, layout) = match &shape {
            Some((cached, corpus, layout)) if *cached == key => (corpus, layout),
            _ => {
                let (corpus, layout) = generate(scenario);
                let (_, corpus, layout) = shape.insert((key, corpus, layout));
                (&*corpus, &*layout)
            }
        };
        let result = run(
            scenario,
            &server_rt,
            &client_rt,
            primary.as_ref(),
            corpus,
            layout,
            trace,
        )?;
        print_line(scenario, &result);
        for (index, summary) in result.traces.iter().enumerate() {
            let label = if result.traces.len() > 1 {
                format!("{} viewer{}", scenario.name, index + 1)
            } else {
                "  trace".to_owned()
            };
            print_trace(&label, summary);
        }
        if !json.is_empty() {
            json.push(',');
        }
        // Keep the failing scenario's metrics and traces available for diagnosis.
        validation = result.validate(scenario);
        result.write_json(scenario.name, &mut json, &validation);
        if validation.is_err() {
            break;
        }
    }
    if let Some(path) = json_path {
        let report =
            format!(r#"{{"schemaVersion":1,"report":"nntp-whole-path","scenarios":{{{json}}}}}"#);
        write_report(&path, (report + "\n").as_bytes())?;
    }
    validation?;
    if seek {
        seeks(&server_rt, &client_rt, primary.as_ref())?;
    }
    Ok(())
}

const SEEK_SCENARIO: &str = "seek-8mb-w4";
/// The streaming harness's seek points, in permille of the file, each read on a fresh
/// reader that is dropped with its window still in flight.
const SEEK_POINTS: [u64; 6] = [10, 250, 500, 750, 950, 100];
const SEEK_BYTES: u64 = 8_000_000;

/// Prints median and worst time to first byte and to [`SEEK_BYTES`] across seeks, for
/// open-ended reads and for reads bounded to [`SEEK_BYTES`].
fn seeks(
    server_rt: &Runtime,
    client_rt: &Runtime,
    primary: Option<&PrimaryHooks>,
) -> Result<(), Box<dyn Error>> {
    // 32 MiB read-ahead over 768 KiB segments, as the default preset gives.
    let scenario = Scenario {
        prefetch: 42,
        ..paced(SEEK_SCENARIO, 4, 20)
    };
    let (corpus, layout) = generate(&scenario);
    let server = server_rt.block_on(LoopbackServer::start_impaired(
        corpus.articles.clone(),
        scenario.impairment,
    ))?;
    let client = client(&scenario, server.addr().port(), primary, client_rt)?;
    for bounded in [false, true] {
        let (mut first, mut full) = (Vec::new(), Vec::new());
        client_rt.block_on(async {
            seek_read(&client, &layout, scenario.prefetch(), 0, bounded).await?;
            for _ in 0..REPETITIONS {
                for permille in SEEK_POINTS {
                    let offset = layout.len() * permille / 1000;
                    let (a, b) =
                        seek_read(&client, &layout, scenario.prefetch(), offset, bounded).await?;
                    first.push(a);
                    full.push(b);
                }
            }
            Ok::<_, std::io::Error>(())
        })?;
        let stat = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[v.len() - 1])
        };
        let ((first_p50, first_max), (full_p50, full_max)) = (stat(&mut first), stat(&mut full));
        let name = format!("{SEEK_SCENARIO}{}", if bounded { "-bounded" } else { "" });
        println!(
            "{name:<24} ttfb p50={first_p50:.0}ms max={first_max:.0}ms  8MB p50={full_p50:.0}ms max={full_max:.0}ms"
        );
    }
    Ok(())
}

/// Milliseconds to the first byte and to [`SEEK_BYTES`] read from `offset`.
async fn seek_read(
    client: &Arc<Client>,
    layout: &Arc<Layout>,
    prefetch: usize,
    offset: u64,
    bounded: bool,
) -> std::io::Result<(f64, f64)> {
    let mut reader = SegmentReader::new(Arc::clone(client), Arc::clone(layout), prefetch);
    if bounded {
        reader.set_end(offset + SEEK_BYTES);
    }
    reader.seek(SeekFrom::Start(offset)).await?;
    let start = Instant::now();
    let (mut buf, mut total, mut first) = (vec![0; READ_SIZE], 0, None);
    while total < SEEK_BYTES {
        // Never past the target, so the timer stops at exactly SEEK_BYTES.
        let want =
            usize::try_from(SEEK_BYTES - total).map_or(buf.len(), |left| left.min(buf.len()));
        let n = reader.read(&mut buf[..want]).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "seek ended before the timing sample was complete",
            ));
        }
        first.get_or_insert_with(|| start.elapsed());
        total += n as u64;
    }
    drop(reader);
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    Ok((ms(first.unwrap_or_default()), ms(start.elapsed())))
}

#[derive(Clone, Copy, Default)]
struct ReadCheck {
    matched: bool,
    bodies: usize,
    /// False when requests were still busy at the drain timeout, so `bodies` is unsettled.
    settled: bool,
}

#[derive(Default)]
struct Outcome {
    expected_bytes: usize,
    actual_bytes: usize,
    warmup: ReadCheck,
    /// Completed repetitions; a drain timeout stops the run early.
    repetitions: Vec<ReadCheck>,
    /// Why the last recorded read did not become idle.
    drain_error: Option<String>,
    timing: Timing,
    /// Process peak so far: compare it only across single-scenario runs.
    max_rss_bytes: u64,
    /// NNTP I/O runtime stats from the last timed repetition.
    io_stats: Option<infinidysk_nntp::IoRuntimeStats>,
    /// The last timed read's per-viewer trace summaries, with `--trace`.
    traces: Vec<Summary>,
}

fn generate(scenario: &Scenario) -> (Arc<Corpus>, Arc<Layout>) {
    let corpus = Arc::new(Corpus::generate(
        SEED,
        scenario.articles,
        scenario.article_size,
    ));
    let layout = Layout::new(
        corpus
            .articles
            .iter()
            .map(|a| Segment {
                message_id: a.message_id.clone(),
                size: scenario.article_size as u64,
                expect: None,
                trusted: false,
            })
            .collect(),
    );
    (corpus, Arc::new(layout))
}

/// A losing hedge may still be draining after the reader returns. Take BODY
/// snapshots only after all requests settle, outside the measured read.
async fn wait_for_idle(client: &Client, expected: usize, mode: &str) -> Result<(), Box<dyn Error>> {
    time::timeout(Duration::from_secs(5), async {
        while client.free_permits() != Some(expected) || client.stats().iter().any(|s| s.busy != 0) {
            time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .map_err(|_| {
        format!(
            "{mode} did not become idle within 5s (expected {expected} free permits, observed {:?}, {} requests busy)",
            client.free_permits(), client.stats().iter().map(|s| s.busy).sum::<usize>()
        )
    })?;
    Ok(())
}

#[allow(clippy::significant_drop_tightening)] // False positive: the client Arcs move into `read`.
fn run(
    scenario: &Scenario,
    server_rt: &Runtime,
    client_rt: &Runtime,
    primary: Option<&PrimaryHooks>,
    corpus: &Arc<Corpus>,
    layout: &Arc<Layout>,
    trace: bool,
) -> Result<Outcome, Box<dyn Error>> {
    let server = if scenario.tls {
        server_rt.block_on(LoopbackServer::start_tls(corpus.articles.clone()))?
    } else {
        server_rt.block_on(LoopbackServer::start_impaired(
            corpus.articles.clone(),
            scenario.impairment,
        ))?
    };
    let port = server.addr().port();
    client_rt.block_on(async {
        let cache = if scenario.disk {
            let cache = Arc::new(Cache::new(false, 0));
            let dir = std::env::temp_dir().join(format!(
                "infinidysk-bench-disk-{}-{}",
                std::process::id(),
                scenario.name
            ));
            cache
                .configure(&CacheConfig {
                    memory_enabled: false,
                    memory_bytes: 0,
                    disk: Some(DiskConfig {
                        dir,
                        max_bytes: 2 * corpus.data.len() as u64,
                        max_age: Duration::from_secs(3600),
                        file_mode: None,
                        edge_bytes: 0,
                    }),
                })
                .await;
            Some(cache)
        } else {
            None
        };
        // Warmup doubles as the correctness run.
        let warm = client(scenario, port, primary, client_rt)?;
        let permits = warm.free_permits().ok_or("no provider for permit check")?;
        let (data, _) = read(
            scenario,
            Arc::clone(&warm),
            Arc::clone(layout),
            cache.clone(),
            true,
            true,
            None,
        )
        .await?;
        if let Some(cache) = &cache {
            // The timed runs must hit the disk tier, so wait for the warmup's writes to land.
            let want = corpus.articles.len() as u64;
            tokio::time::timeout(Duration::from_secs(120), async {
                while cache.stats().disk.is_none_or(|d| d.items < want) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .map_err(|_| "the disk tier did not fill during the warmup")?;
        }
        // A drain timeout is a failed sample: keep it for the report instead of returning early.
        let mut drain_error = wait_for_idle(&warm, permits, scenario.name)
            .await
            .err()
            .map(|e| e.to_string());
        let warm = scenario.warm.then_some(warm);
        let mut bodies_before = server.body_commands();
        let warmup = ReadCheck {
            matched: data == corpus.data,
            bodies: bodies_before,
            settled: drain_error.is_none(),
        };
        let mut repetitions = Vec::with_capacity(REPETITIONS as usize);
        let mut total = Timing::default();
        let mut traces = Vec::new();
        let mut io_stats = None;
        while drain_error.is_none() && repetitions.len() < REPETITIONS as usize {
            let client = warm.as_ref().map_or_else(
                || client(scenario, port, primary, client_rt),
                |c| Ok(Arc::clone(c)),
            )?;
            let mig_before = client.io_runtime_stats().map_or(0, |s| s.migrations);
            let cpu = usage::cpu();
            let (matched, mut timing, rep_traces) = if scenario.viewers <= 1 {
                // Room for every event, so the summary covers the whole read.
                let traced = trace.then(|| Arc::new(Trace::new(scenario.articles * 16 + 64)));
                let (matched, timing) = read_checked(
                    scenario,
                    Arc::clone(&client),
                    Arc::clone(layout),
                    cache.clone(),
                    &corpus.data,
                    traced.clone(),
                )
                .await?;
                (matched, timing, traced.into_iter().collect::<Vec<_>>())
            } else {
                read_concurrent(
                    scenario,
                    Arc::clone(&client),
                    Arc::clone(layout),
                    Arc::clone(corpus),
                    trace,
                )
                .await?
            };
            let delivered_bytes = corpus.data.len() * scenario.viewers.max(1);
            timing.cpu_ms_per_mb = usage::cpu_ms_since(cpu) / (delivered_bytes as f64 / 1e6);
            total.add(&timing);
            io_stats = client.io_runtime_stats().map(|mut s| {
                s.migrations = s.migrations.saturating_sub(mig_before);
                s
            });
            traces = rep_traces.into_iter().map(|t| t.summary()).collect();
            drain_error = wait_for_idle(&client, permits, scenario.name)
                .await
                .err()
                .map(|e| e.to_string());
            let bodies = server.body_commands();
            repetitions.push(ReadCheck {
                matched,
                bodies: bodies - bodies_before,
                settled: drain_error.is_none(),
            });
            bodies_before = bodies;
        }
        if let Ok(count @ 1..) = u32::try_from(repetitions.len()) {
            total.divide(count);
        }
        Ok::<_, Box<dyn Error>>(Outcome {
            expected_bytes: corpus.data.len(),
            actual_bytes: data.len(),
            warmup,
            repetitions,
            drain_error,
            timing: total,
            max_rss_bytes: usage::max_rss_bytes(),
            io_stats,
            traces,
        })
    })
}

fn client(
    scenario: &Scenario,
    port: u16,
    primary: Option<&PrimaryHooks>,
    client_rt: &Runtime,
) -> Result<Arc<Client>, infinidysk_nntp::Error> {
    let credentials = Credentials {
        username: "benchmark".to_owned(),
        password: "benchmark".to_owned(),
    };
    let tls = if scenario.tls {
        TlsMode::Unverified
    } else {
        TlsMode::Plain
    };
    let endpoint = Endpoint::new(
        "127.0.0.1",
        port,
        tls,
        Some(credentials),
        Duration::from_secs(30),
    )?;
    let config = PoolConfig {
        max_connections: scenario.connections,
        pipeline_depth: scenario.width,
        idle_timeout: Duration::from_secs(60),
        min_connections: 0,
    };
    let downloads = Downloads::new(scenario.connections * scenario.width);
    let pool = Pool::new(endpoint, config, downloads)?;
    let provider = Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    };
    // Mirror the app's wiring: shard 0 co-located on the client runtime when primary
    // hooks are attached, dedicated shard threads otherwise.
    let io_config = IoRuntimeConfig::default();
    let io_runtime = Arc::new(match primary {
        Some(hooks) => IoRuntime::with_primary(hooks, client_rt.handle().clone(), io_config)?,
        None => IoRuntime::new(io_config)?,
    });
    let client = Client::with_io_runtime([provider], Some(io_runtime));
    // Clones every body like the app's cache-warming sink does for queue and drained bodies.
    if std::env::var_os("BENCH_SINK").is_some() {
        client.set_sink(Box::new(|_, _, body, _| {
            std::hint::black_box(body.data.clone());
        }));
    }
    Ok(Arc::new(client))
}

/// Reads the whole file in player-sized chunks, recording when each chunk arrived.
#[allow(clippy::significant_drop_tightening)] // False positive: the reader is used until EOF.
async fn read(
    scenario: &Scenario,
    client: Arc<Client>,
    layout: Arc<Layout>,
    cache: Option<Arc<Cache>>,
    prewarm: bool,
    keep: bool,
    trace: Option<Arc<Trace>>,
) -> std::io::Result<(Vec<u8>, Timing)> {
    let start = Instant::now();
    let reader = SegmentReader::new(client, layout, scenario.prefetch()).with_prewarm(prewarm);
    let reader = match cache {
        Some(cache) => reader.with_cache(cache),
        None => reader,
    };
    let mut reader = match trace {
        Some(trace) => reader.with_trace(trace),
        None => reader,
    };
    let mut buf = vec![0; READ_SIZE];
    let (mut kept, mut points, mut total) = (Vec::new(), Vec::new(), 0_u64);
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        total += n as u64;
        points.push((start.elapsed(), total));
        if keep {
            kept.extend_from_slice(&buf[..n]);
        }
    }
    Ok((kept, Timing::from_points(&points, start.elapsed())))
}

/// Reads the whole file like [`read`], checking every chunk against `expected` without
/// keeping it. Returns whether the bytes matched.
#[allow(clippy::significant_drop_tightening)] // False positive: the reader is used until EOF.
async fn read_checked(
    scenario: &Scenario,
    client: Arc<Client>,
    layout: Arc<Layout>,
    cache: Option<Arc<Cache>>,
    expected: &[u8],
    trace: Option<Arc<Trace>>,
) -> std::io::Result<(bool, Timing)> {
    let start = Instant::now();
    let reader =
        SegmentReader::new(client, layout, scenario.prefetch()).with_prewarm(scenario.prewarm);
    let reader = match cache {
        Some(cache) => reader.with_cache(cache),
        None => reader,
    };
    let mut reader = match trace {
        Some(trace) => reader.with_trace(trace),
        None => reader,
    };
    let mut buf = vec![0; READ_SIZE];
    let (mut points, mut offset, mut matched) = (Vec::new(), 0_usize, true);
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let end = offset.saturating_add(n);
        matched &= expected.get(offset..end) == Some(&buf[..n]);
        offset = end;
        points.push((start.elapsed(), offset as u64));
    }
    matched &= offset == expected.len();
    Ok((matched, Timing::from_points(&points, start.elapsed())))
}

/// Reads the whole file from `scenario.viewers` concurrent readers sharing one client
/// pool, checking every chunk against the corpus, and merges the arrival points.
async fn read_concurrent(
    scenario: &Scenario,
    client: Arc<Client>,
    layout: Arc<Layout>,
    corpus: Arc<Corpus>,
    trace: bool,
) -> std::io::Result<(bool, Timing, Vec<Arc<Trace>>)> {
    let start = Instant::now();
    let mut handles = Vec::with_capacity(scenario.viewers);
    for _ in 0..scenario.viewers {
        let client = Arc::clone(&client);
        let layout = Arc::clone(&layout);
        let corpus = Arc::clone(&corpus);
        let prefetch = scenario.prefetch();
        let prewarm = scenario.prewarm;
        // Each viewer gets its own Trace so `(segment, hedge)` keys never collide across viewers.
        let viewer_trace = trace.then(|| Arc::new(Trace::new(scenario.articles * 16 + 64)));
        handles.push(tokio::spawn(async move {
            let reader = SegmentReader::new(client, layout, prefetch).with_prewarm(prewarm);
            let mut reader = match viewer_trace.clone() {
                Some(trace) => reader.with_trace(trace),
                None => reader,
            };
            let mut buf = vec![0; READ_SIZE];
            let mut chunks = Vec::new();
            let (mut offset, mut matched) = (0_usize, true);
            loop {
                let n = reader.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                let end = offset.saturating_add(n);
                if corpus.data.get(offset..end) != Some(&buf[..n]) {
                    matched = false;
                }
                offset = end;
                chunks.push((start.elapsed(), n as u64));
            }
            matched &= offset == corpus.data.len();
            Ok::<(bool, Vec<(Duration, u64)>, Option<Arc<Trace>>), std::io::Error>((
                matched,
                chunks,
                viewer_trace,
            ))
        }));
    }
    let mut chunks = Vec::new();
    let mut traces = Vec::new();
    let mut all_matched = true;
    for handle in handles {
        let (matched, viewer_chunks, viewer_trace) = handle
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))??;
        all_matched &= matched;
        chunks.extend(viewer_chunks);
        if let Some(viewer_trace) = viewer_trace {
            traces.push(viewer_trace);
        }
    }
    let wall = start.elapsed();
    chunks.sort_by_key(|&(at, _)| at);
    let mut total = 0_u64;
    let points: Vec<(Duration, u64)> = chunks
        .into_iter()
        .map(|(at, n)| {
            total += n;
            (at, total)
        })
        .collect();
    Ok((all_matched, Timing::from_points(&points, wall), traces))
}

#[derive(Default, Clone, Copy)]
struct Timing {
    wall_seconds: f64,
    throughput_mbps: f64,
    time_to_8mb_ms: f64,
    time_to_64mb_ms: f64,
    longest_read_gap_ms: f64,
    p05_window_mbps: f64,
    p50_window_mbps: f64,
    /// Process CPU (user + system) per decimal MB delivered.
    cpu_ms_per_mb: f64,
}

impl Timing {
    /// `points` are `(since request, cumulative bytes)` per completed read.
    fn from_points(points: &[(Duration, u64)], wall: Duration) -> Self {
        let Some(&(end, bytes)) = points.last() else {
            return Self::default();
        };
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let time_to = |target| {
            points
                .iter()
                .find(|&&(_, cumulative)| cumulative >= target)
                .map_or(0.0, |&(at, _)| ms(at))
        };
        let longest_gap = points
            .windows(2)
            .map(|pair| pair[1].0.saturating_sub(pair[0].0))
            .max()
            .unwrap_or_default();

        // Windows start at the request, so time before the first byte counts as zero
        // rate; a trailing window under half length is dropped unless it is the only one.
        let mut rates = Vec::new();
        let (mut index, mut previous, mut window_end) = (0, 0, WINDOW);
        loop {
            let last = window_end >= end;
            let boundary = if last { end } else { window_end };
            let mut at = previous;
            while let Some(&(time, cumulative)) = points.get(index)
                && time <= boundary
            {
                at = cumulative;
                index += 1;
            }
            let span = boundary.saturating_sub(window_end.saturating_sub(WINDOW));
            if !last || span * 2 >= WINDOW || rates.is_empty() {
                let seconds = span.as_secs_f64().max(1e-9);
                rates.push((at - previous) as f64 / seconds / 1e6);
            }
            previous = at;
            if last {
                break;
            }
            window_end += WINDOW;
        }
        rates.sort_by(f64::total_cmp);
        let last = rates.len() - 1;

        Self {
            wall_seconds: wall.as_secs_f64(),
            throughput_mbps: bytes as f64 / wall.as_secs_f64() / 1e6,
            time_to_8mb_ms: time_to(8_000_000),
            time_to_64mb_ms: time_to(64_000_000),
            longest_read_gap_ms: ms(longest_gap),
            p05_window_mbps: rates[last * 5 / 100],
            p50_window_mbps: rates[last / 2],
            cpu_ms_per_mb: 0.0,
        }
    }

    fn fields(&mut self) -> [&mut f64; 8] {
        [
            &mut self.wall_seconds,
            &mut self.throughput_mbps,
            &mut self.time_to_8mb_ms,
            &mut self.time_to_64mb_ms,
            &mut self.longest_read_gap_ms,
            &mut self.p05_window_mbps,
            &mut self.p50_window_mbps,
            &mut self.cpu_ms_per_mb,
        ]
    }

    fn add(&mut self, other: &Self) {
        let mut other = *other;
        for (sum, value) in self.fields().into_iter().zip(other.fields()) {
            *sum += *value;
        }
    }

    fn divide(&mut self, count: u32) {
        for value in self.fields() {
            *value /= f64::from(count);
        }
    }
}

impl Outcome {
    fn data_match(&self) -> bool {
        self.warmup.matched && self.repetitions.iter().all(|check| check.matched)
    }

    // Only the report averages BODY counts. Validate each read before rounding can hide errors.
    fn body_commands(&self) -> usize {
        self.repetitions
            .iter()
            .map(|check| check.bodies)
            .sum::<usize>()
            .checked_div(self.repetitions.len())
            .unwrap_or_default()
    }

    fn validate(&self, scenario: &Scenario) -> Result<(), String> {
        for (index, check) in std::iter::once(&self.warmup)
            .chain(&self.repetitions)
            .enumerate()
        {
            // Warmup always uses a single reader, even in the concurrent scenarios.
            let readers = if index == 0 { 1 } else { scenario.viewers };
            let expected = scenario.articles * readers;
            // A disk-hit scenario serves every timed read from the disk tier.
            let (expected, bodies) = if scenario.disk && index > 0 {
                (0, &BodyCount::Exact)
            } else {
                (expected, &scenario.bodies)
            };
            let (valid, rule) = match bodies {
                BodyCount::Exact => (check.bodies == expected, "exactly"),
                BodyCount::AtLeast => (check.bodies >= expected, "at least"),
            };
            if !check.matched || !check.settled || !valid {
                let phase = if index == 0 {
                    "warmup".to_owned()
                } else {
                    format!("repetition {index}")
                };
                let mut error = format!(
                    "{} {phase}: byte match={}, {} BODY commands",
                    scenario.name, check.matched, check.bodies
                );
                if check.settled {
                    let _ = write!(error, " (expected {rule} {expected})");
                } else {
                    let drain = self.drain_error.as_deref().unwrap_or("requests still busy");
                    let _ = write!(error, " (unsettled; {drain})");
                }
                return Err(error);
            }
        }
        Ok(())
    }

    fn write_json(&self, name: &str, out: &mut String, validation: &Result<(), String>) {
        let _ = write!(out, r#""{name}":{{"#);
        if let Err(error) = validation {
            let _ = write!(out, r#""validationError":{},"#, serde_json::json!(error));
        }
        let t = &self.timing;
        // `sha256Match` keeps the original key; the bytes are compared directly.
        let _ = write!(
            out,
            r#""deterministic":{{"expectedBytes":{},"actualBytes":{},"sha256Match":{},"bodyCommands":{}}},"timing":{{"wallSeconds":{:.3},"throughputMbps":{:.3},"timeTo8MbMs":{:.1},"timeTo64MbMs":{:.1},"longestReadGapMs":{:.1},"p05WindowThroughputMbps":{:.3},"p50WindowThroughputMbps":{:.3},"cpuMsPerMb":{:.3},"maxRssBytes":{}}}}}"#,
            self.expected_bytes,
            self.actual_bytes,
            self.data_match(),
            self.body_commands(),
            t.wall_seconds,
            t.throughput_mbps,
            t.time_to_8mb_ms,
            t.time_to_64mb_ms,
            t.longest_read_gap_ms,
            t.p05_window_mbps,
            t.p50_window_mbps,
            t.cpu_ms_per_mb,
            self.max_rss_bytes,
        );
    }
}

fn print_line(scenario: &Scenario, result: &Outcome) {
    let t = &result.timing;
    let baseline = scenario
        .baseline_mbps
        .map_or_else(String::new, |b| format!(" (baseline {b:.1})"));
    let io = result.io_stats.as_ref().map_or_else(String::new, |s| {
        format!(
            " shards={}/{} mig={} conns={:?} busy={:?}",
            s.active_shards, s.max_shards, s.migrations, s.shard_connections, s.shard_busy_pct
        )
    });
    println!(
        "{:<24} {:>6.2} MB/s{baseline} wall={:.3}s to8MB={:.0}ms to64MB={:.0}ms gap={:.0}ms p05={:.1} p50={:.1} cpu={:.2}ms/MB rss={:.0}MB bodies={} match={}{io}",
        scenario.name,
        t.throughput_mbps,
        t.wall_seconds,
        t.time_to_8mb_ms,
        t.time_to_64mb_ms,
        t.longest_read_gap_ms,
        t.p05_window_mbps,
        t.p50_window_mbps,
        t.cpu_ms_per_mb,
        result.max_rss_bytes as f64 / 1e6,
        result.body_commands(),
        result.data_match(),
    );
}

fn print_trace(label: &str, s: &Summary) {
    let ms = |ns: u64| ns as f64 / 1e6;
    let share = |ns: u64| ns as f64 * 100.0 / s.stall_ns.max(1) as f64;
    let c = &s.causes;
    println!(
        "{:<24} first-byte={:.1}ms stalls={} stall={:.0}ms longest={:.1}ms budget={:.0}% permit={:.0}% connection={:.0}% pipeline={:.0}% latency={:.0}% transfer={:.0}% decode={:.0}% other={:.0}% client={:.0}ms attempts={} failed={} hedges={} dropped={}",
        label,
        ms(s.first_byte_ns.unwrap_or_default()),
        s.stalls,
        ms(s.stall_ns),
        ms(s.longest_stall_ns),
        share(c.budget),
        share(c.permit),
        share(c.connection),
        share(c.pipeline),
        share(c.latency),
        share(c.transfer),
        share(c.decode),
        share(c.other),
        ms(s.client_ns),
        s.attempts,
        s.failed,
        s.hedges,
        s.dropped,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_report_creates_missing_parent_dirs() {
        let dir =
            std::env::temp_dir().join(format!("infinidysk-bench-test-{}", std::process::id()));
        let path = dir.join("scrap").join("report.json");
        let path_str = path.to_str().unwrap().to_owned();
        write_report(&path_str, b"{}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn valid_read(scenario: &Scenario) -> Outcome {
        let bytes = scenario.articles * scenario.article_size;
        Outcome {
            expected_bytes: bytes,
            actual_bytes: bytes,
            warmup: ReadCheck {
                matched: true,
                bodies: scenario.articles,
                settled: true,
            },
            repetitions: vec![
                ReadCheck {
                    matched: true,
                    bodies: scenario.articles * scenario.viewers,
                    settled: true,
                };
                REPETITIONS as usize
            ],
            ..Outcome::default()
        }
    }

    #[test]
    fn an_extra_body_cannot_hide_in_the_reported_average() {
        let scenario = plain("plain", 8, KIB, 4, 4, 32, None);
        let mut result = valid_read(&scenario);
        result.validate(&scenario).unwrap();
        result.repetitions[1].bodies += 1;
        assert_eq!(result.body_commands(), 8);
        let validation = result.validate(&scenario);
        let mut json = String::new();
        result.write_json(scenario.name, &mut json, &validation);
        let report: serde_json::Value = serde_json::from_str(&format!("{{{json}}}")).unwrap();
        let error = report[scenario.name]["validationError"].as_str().unwrap();
        assert_eq!(error, validation.unwrap_err());
        assert!(
            error.contains("repetition 2") && error.contains("9 BODY"),
            "{error}"
        );
    }

    #[test]
    fn paced_and_concurrent_reads_allow_extras_but_require_each_viewers_articles() {
        for scenario in [paced("paced", 4, 20), sat_tls("concurrent", 8, KIB, 4, 2)] {
            let mut result = valid_read(&scenario);
            result.repetitions[0].bodies += 1;
            result.validate(&scenario).unwrap();
            result.repetitions[1].bodies -= 1;
            assert!(
                result
                    .validate(&scenario)
                    .unwrap_err()
                    .contains("repetition 2")
            );
        }
    }

    #[test]
    fn byte_mismatch_fails_warmup_or_any_concurrent_repetition() {
        let scenario = sat_tls("concurrent", 8, KIB, 4, 2);
        let mut result = valid_read(&scenario);
        result.warmup.matched = false;
        assert!(result.validate(&scenario).unwrap_err().contains("warmup"));
        result.warmup.matched = true;
        result.repetitions[1].matched = false;
        assert!(
            result
                .validate(&scenario)
                .unwrap_err()
                .contains("repetition 2")
        );
        assert!(!result.data_match());
    }

    #[test]
    fn a_drain_timeout_keeps_the_mismatched_read_in_the_report() {
        let scenario = plain("plain", 8, KIB, 4, 4, 32, None);
        let mut result = valid_read(&scenario);
        result.repetitions.truncate(1);
        result.repetitions[0] = ReadCheck {
            matched: false,
            bodies: 5,
            settled: false,
        };
        result.drain_error = Some("plain did not become idle within 5s".to_owned());
        assert_eq!(result.body_commands(), 5);
        let validation = result.validate(&scenario);
        let mut json = String::new();
        result.write_json(scenario.name, &mut json, &validation);
        let report: serde_json::Value = serde_json::from_str(&format!("{{{json}}}")).unwrap();
        let error = report[scenario.name]["validationError"].as_str().unwrap();
        assert!(
            error.contains("repetition 1")
                && error.contains("byte match=false")
                && error.contains("5 BODY commands (unsettled; plain did not become idle"),
            "{error}"
        );
        assert_eq!(report[scenario.name]["deterministic"]["sha256Match"], false);
    }

    #[test]
    fn a_disk_hit_repetition_must_not_ask_the_provider() {
        let scenario = disk_hit("disk");
        let mut result = valid_read(&scenario);
        for check in &mut result.repetitions {
            check.bodies = 0;
        }
        result.validate(&scenario).unwrap();
        result.repetitions[2].bodies = 1;
        assert!(
            result
                .validate(&scenario)
                .unwrap_err()
                .contains("expected exactly 0")
        );
    }
}
