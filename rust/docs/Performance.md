# Performance figures

This page publishes the measured performance of the Rust line (this branch, built on the infinidysk 2.x base; "2.x" in the tables) against the
published 1.x (C#) baselines. The figures below were
measured on v2.0.0; newer releases have not been measured for this page yet. Each refresh is
a pull request whose title lands in the release notes.

## Reproduce a run

From `rust/`, no live Usenet provider is involved — an in-process loopback NNTP server
stands in for one:

```sh
# Whole playback suite, JSON report written to nntp-whole-path.json:
cargo run --release --locked -p infinidysk-bench -- --json nntp-whole-path.json

# One scenario by name substring:
cargo run --release --locked -p infinidysk-bench -- --scenario cold-ramp-256mib-w4

# Seek behavior (median and worst time to first byte and to 8 MB over seek points):
cargo run --release --locked -p infinidysk-bench -- --scenario seek-8mb-w4

# Repair scenarios: playback through the shared pool with idle, active, cancelled and
# failed repairs, plus verify and availability. Needs `par2` on PATH; the benchmark
# uses it to generate the fixture before timing:
cargo run --release --locked -p infinidysk-bench -- --scenario par2- --json par2.json

# Archive member decoding vs a plain file (same vfs reader, unimpaired loopback, so the
# numbers isolate decode cost; `plain` is the unpacked comparison, `rar` uses a small
# fixture so compare its cpuMsPerMb, not throughput):
cargo run --release --locked -p infinidysk-bench -- --scenario archive- --json archive.json

# Select the client's NNTP I/O wiring (default `primary`, matching the app since the
# #1042 phase-4 port): `primary` co-locates shard 0 on a single-threaded client runtime
# with lazy overflow shards, `dedicated` runs NNTP I/O on separate shard threads beside
# a multi-threaded client runtime. The loopback server keeps its own runtime either way:
cargo run --release --locked -p infinidysk-bench -- --io dedicated --scenario plain-http-like-w4

# Unimpaired TLS 1.3 loopback saturation, single- and multi-viewer, sharing one pool:
cargo run --release --locked -p infinidysk-bench -- --scenario sat-tls

# Disk-cache hits (memory tier off): sequential and parallel playback, per-segment latency,
# seeks and a mixed load, each from hot, aged and (Linux only) cold files. BENCH_PASSES
# (default 20), BENCH_IDLE_SECS and BENCH_DISK_DIR adjust the run:
cargo run --release --locked -p infinidysk-bench -- --scenario disk- --json disk.json
```

A run fails instead of publishing timings when playback was not correct: the bytes of every
read must match the corpus, the BODY commands must add up (a disk hit makes none), and all
download permits must be free again afterwards. The JSON report keeps the failed sample and
says why in `validationError` (`permitsRestored` for the repair scenarios). An unknown
`--scenario` filter is an error too.

The `sustained-plain-buffered-*` scenarios read a 1 GiB corpus and need roughly 4 GiB of
free memory. On a smaller machine, run them one at a time
(`--scenario sustained-plain-buffered-w4`, …) or skip them.

## What makes runs comparable

- Corpus: deterministic generated yEnc articles, seed **1025**, shared by every scenario.
- Provider impairment is fixed in `crates/bench/src/main.rs`: `REMOTE` (150 ms handshake,
  40 ms per response, 6 MB/s per connection), `PACED` (handshakes done by the warmup),
  `PLAIN` (unimpaired loopback, measures client CPU cost).
- Metric names match the 1.x suite and are the JSON keys: `throughputMbps`,
  `wallSeconds`, `timeTo8MbMs`, `timeTo64MbMs`, `longestReadGapMs`,
  `p05WindowThroughputMbps`, `p50WindowThroughputMbps` (250 ms windows), `cpuMsPerMb`,
  `maxRssBytes`; the repair scenarios add `repairMs`, `repairProviderBytes`,
  `sourcePassEquivalent`, `verifiedBytes`, `verificationMs`, `verifiedMbPerS`,
  `availabilityMs`, `permitsRestored`. Speeds are decimal MB/s (10⁶ bytes/s).
- 1.x baselines come from `backend.Benchmarks/Baselines/*.json` on the archived `v1` line (tag `v1-archive`), matched
  by scenario and metric name. The 1.x sustained-suite numbers are placeholders
  (30 MB/s), so they are not used as baselines here.
- Since the #1042 phase-4 port the bench client mirrors the app's NNTP I/O wiring
  (`--io primary` by default, `--io dedicated` for the previous wiring), where earlier
  runs used a client with no I/O runtime at all — older published figures are therefore
  not like-for-like with newer ones. Every run also prints shard telemetry next to the
  metrics: active/max shards, socket migrations, per-shard connections and busy %.
- Since #1043 the read-ahead window ramps progressively with delivered bytes (2.5× from an
  8 MB / 16 MiB opening floor, full read-ahead at 24 MB delivered; see
  [Architecture](Architecture#read-ahead-window)) instead of stepping to the full window
  after the first segment. Sustained direct reads of large articles can grow beyond that
  window on Balanced and Max playback; Low Resources and explicit limits do not. WebDAV and
  direct-play bounded ranges use the same ramp up to the configured window, and consecutive
  ranges retain their progress, so a player that drops a range early downloads less
  speculative data; other bounded readers keep the full opening window. Cold-ramp and seek figures reflect
  these curves: short seeks queue less speculative traffic, and the first seconds of a cold
  open may show a lower p05 window throughput on some traces while the ramp climbs.

## Presets and your own values

Choosing a preset on **Settings → Platform → Performance** puts the values the preset sets back to
its own. The disk cache size, its age limit, the pinned-file space and the space for starts and ends of files are not part of any preset, so
they stay as you set them. Values set by an environment variable stay too.

## FUSE background requests

`performance.fuse_max_background` limits the requests the kernel may queue on the FUSE mount.
Balanced uses 256, Max playback 128 and Low resources 32; an explicit setting overrides the
preset. The change takes effect after a restart. See the
[settings reference](Settings-Reference) for the environment variable.

On Balanced, 256 requests keep kernel read-ahead active for 16 concurrent full-speed streams.
The previous value of 64 could make the kernel skip read-ahead and read the skipped parts later
and out of order. Playback throughput did not change in the upstream measurements; the benefit
is for concurrent full-speed reads such as copies. The kernel's queued-request warning also
scales with this limit. See upstream
[infinidysk#2403](https://github.com/infinidysk/infinidysk/issues/2403) for the measurements.

When the kernel drops read-ahead pages under memory pressure and asks again a little behind
the player, a step back within the opening byte floor extends the existing window instead of
restarting it. Articles already in flight stay queued. This avoids duplicate provider requests
in the loopback regression tests; no reduction in real traffic has been measured under memory
pressure on a FUSE mount.

## Published figures

Measured 2026-11-30 on the v2.0.0 line (commit `6b0abb70`), corpus seed 1025.
Hardware class: WSL2 VM on AMD Ryzen 7 5800X, 16 vCPU, 15 GiB memory, x86_64,
Ubuntu 26.04.1 (kernel 6.18.58.1-microsoft-standard-WSL2). Playback figures are the
mean of 3 timed repetitions; repair figures are the median of 3 runs.

### Playback — loopback NNTP whole path

| Scenario | 2.x MB/s | 1.x baseline MB/s | to 8 MB ms | to 64 MB ms | longest gap ms | CPU ms/MB | peak RSS MB | BODYs | match |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| prod-4mib | 58.5 | — | 764 | 1531 | 41 | 1.71 | 1281 | 64 | true |
| prod-722kib | 83.5 | — | 170 | 847 | 103 | 1.43 | 1281 | 363 | true |
| cold-ramp-256mib-w4 | 76.9 | 36.263 | 480 | 1189 | 45 | 1.52 | 1281 | 342 | true |
| cold-ramp-256mib-w4-prewarm | 77.0 | 60.231 | 477 | 1187 | 45 | 1.43 | 1281 | 342 | true |
| paced-256mib-w1 | 84.2 | — | 178 | 884 | 45 | 1.42 | 1281 | 342 | true |
| paced-256mib-w4 | 84.2 | — | 177 | 885 | 45 | 1.45 | 1285 | 342 | true |
| paced-256mib-w8 | 84.3 | — | 178 | 884 | 44 | 1.42 | 1285 | 342 | true |
| paced-256mib-w4-4conn | 17.6 | — | 553 | 3723 | 577 | 2.43 | 1285 | 342 | true |
| paced-256mib-w4-40conn | 151.4 | — | 178 | 534 | 45 | 1.32 | 1299 | 342 | true |
| plain-http-like-w4 | 3559.9 | 359.673 | 0¹ | 0¹ | 0 | 0.88 | 1299 | 8 | true |
| profile-plain-http-like-w4 | 5582.5 | — | 6 | 25 | 2 | 1.60 | 1393 | 64 | true |
| sustained-plain-buffered-w1 | 7374.2 | placeholder only | 5 | 20 | 3 | 1.06 | 4672 | 256 | true |
| sustained-plain-buffered-w2 | 6814.0 | placeholder only | 5 | 27 | 3 | 1.21 | 4723 | 256 | true |
| sustained-plain-buffered-w4 | 6729.3 | placeholder only | 6 | 22 | 3 | 1.34 | 4824 | 256 | true |
| sustained-plain-buffered-w8 | 6111.0 | placeholder only | 5 | 24 | 3 | 1.62 | 4972 | 256 | true |

¹ The scenario file is 2 MB, so the 8 MB and 64 MB marks are never reached and read 0.
The 1.x sustained-suite numbers are placeholders (30 MB/s), so they are not used as
baselines here.

Seek (`seek-8mb-w4`, 6 seek points at 10/100/250/500/750/950 permille, 3 repetitions):
open-ended reads time to first byte p50 = 287 ms (max 345 ms) and to 8 MB p50 = 355 ms
(max 357 ms); reads bounded to 8 MB: first byte p50 = 108 ms (max 167 ms), 8 MB p50 =
178 ms (max 179 ms).

### Repair — playback through the shared pool while a PAR2 repair runs

| Mode | playback MB/s | to 8 MB ms | longest gap ms | repair ms | repair provider MB | source-pass equiv. | seek repair | permits |
|---|---:|---:|---:|---:|---:|---:|---|---|
| par2-idle | 939.9 | 17.3 | 5.2 | — | 0 | 0 | none | restored |
| par2-active | 866.2 | 14.5 | 4.4 | 604.5 | 101.7 | 3.03 | throughout | restored |
| par2-cancelled | 870.7 | 15.7 | 3.7 | 53.3 | 2.6 | 0.08 | after | restored |
| par2-failing | 852.6 | 15.4 | 3.1 | 232.6 | 34.1 | 1.02 | throughout | restored |

par2-active recovered the one lost article (verified bytes 33.6 MB, retained patch
0.5 MB). "source-pass equiv." is repair provider bytes divided by the 33.6 MB source.

### Verify and availability checks

| Mode | Result |
|---|---|
| par2-verify | 33.6 MB verified in 686.3 ms (48.9 MB/s), 35.1 MB provider bytes (1.05 source-pass), permits restored |
| par2-availability | check answered in 342.6 ms, 3 BODY + 61 STAT commands, 1.6 MB provider bytes, 0 preemptions, permits restored |
| par2-availability-active | check answered in 709.1 ms while playing at 183.9 MB/s (to 8 MB 86.0 ms), 132 BODY + 63 STAT commands, 2.1 MB provider bytes, 1 preemption, permits restored |
| par2-availability-idle | check skipped (0 ms) while playing at 192.4 MB/s (to 8 MB 67.2 ms), 128 BODY + 0 STAT commands, 0 provider bytes, permits restored |

### Phase-4 paired gate (#1042, co-located primary runtime)

Measured 2026-12-20 on the same hardware class as the tables above (WSL2, 16 vCPU,
15 GiB), corpus seed 1025, loopback only. Two interleaved rounds (AB, then BA) of
`--io dedicated` (NNTP I/O on dedicated shard threads beside a multi-threaded client
runtime — the wiring before the phase-4 port) versus `--io primary` (shard 0 co-located
on a single-threaded client runtime — the wiring after it). Every scenario averages 3
timed repetitions internally; `cpuMsPerMb` is process-wide and includes the loopback
server, which both modes share.

| Scenario | dedicated MB/s | primary MB/s | Δ MB/s | dedicated CPU ms/MB | primary CPU ms/MB | Δ CPU |
|---|---:|---:|---:|---:|---:|---:|
| paced-256mib-w4 | 84.2 | 84.2 | −0.0% | 1.25 | 1.17 | −7.1% |
| paced-256mib-w4-40conn | 151.6 | 151.6 | +0.0% | 1.23 | 1.14 | −7.7% |
| paced-256mib-w4-4conn | 17.6 | 17.6 | −0.0% | 2.18 | 1.86 | −14.4% |
| sat-tls-1v-20c | 1775 | 2163 | +21.9% | 1.34 | 1.22 | −8.5% |
| sat-tls-1v-40c | 1656 | 3247 | +96.1% | 1.39 | 1.31 | −5.5% |
| sat-tls-2v-40c | 2221 | 3335 | +50.2% | 1.45 | 1.43 | −1.3% |
| sat-tls-4v-40c | 2139 | 2878 | +34.6% | 1.52 | 1.56 | +2.5% |

Byte agreement held in every run (`sha256Match` true everywhere; `par2-verify` provider
bytes identical at 35,132,428 with permits restored). Seek latency was unchanged within
noise (bounded reads: ttfb p50 107–111 ms in both modes). `par2-verify` verified in
695–700 ms in both modes at ~3% lower CPU on primary.

Reading these figures:

- Provider-paced scenarios are impairment-limited, so throughput is identical by
  construction; CPU per MB drops 7–14% with the co-located primary, repeatable across
  both rounds and all three paced variants.
- The unimpaired TLS scenarios saturate a single core, so both modes scale overflow
  shards (dedicated reached 2/4, primary up to 4/4); primary still delivers +22–96%
  throughput at equal or lower CPU, with longest read gaps roughly halved.
- Two unimpaired scenarios were too noisy to read on this virtualized host:
  `plain-http-like-w4` is a 2 MB file (wall ≈ 1 ms, startup-dominated; its reversed
  repeat favored primary), and `profile-plain-http-like-w4` swung ±11% CPU between
  rounds. They are not evidence of a regression either way.
- Not covered by this quick gate: cold-ramp, disk-hit, the 1 GiB sustained scenarios,
  the full PAR2 suite (only `par2-verify` ran), archive decoding, and a WebDAV/FUSE
  live smoke. No live-provider runs — those need maintainer approval and a quota
  budget. CI runs the full workspace suite and the weekly loopback smoke.

### Paired gate (#1043, progressive read-ahead ramp)

Measured 2026-12-21 on the same hardware class as the tables above (WSL2, 16 vCPU),
corpus seed 1025, loopback only, default `--io primary`. Two interleaved rounds (AB, then
BA) of the baseline (`a5ad861a`) versus this PR, each binary built with the same release
profile; every scenario averages 3 timed repetitions internally. Byte agreement held in
every run (`sha256Match` true, identical BODY counts).

| Scenario | baseline | branch | reading |
|---|---|---|---|
| seek-8mb-w4 open ttfb p50 / max | 112–222 / 344 ms | 108–110 / 283–335 ms | seeks unchanged to better |
| seek-8mb-w4 open 8 MB p50 / max | 179–355 / 532–535 ms | 178–184 / 358–391 ms | seeks unchanged to better |
| seek-8mb-w4-bounded ttfb / 8 MB p50 | 107–110 / 177–178 ms | 107–109 / 178 ms | bounded reads unchanged |
| paced-256mib-w4 MB/s, gap, to 8 MB | 84.2, 45 ms, 177 ms | 84.2, 45 ms, 176 ms | steady state unchanged |
| paced-256mib-w4-4conn / -40conn MB/s | 17.6 / 151.5 | 17.6 / 151.5 | connection counts unchanged |
| cold-ramp-256mib-w4-prewarm MB/s, gap | 76.9, 45 ms | 76.9, 45 ms | prewarmed cold open unchanged |
| cold-ramp-256mib-w4 MB/s, gap, to 64 MB | 76.9, 45 ms, 1187 ms | 73.2, 166 ms, 1310 ms | early-ramp trade-off, see below |

The one regression is the cold open **without** prewarm on the impaired provider: the
shallower opening window (8 MB floor instead of the old step to the full window) costs
about 5% throughput and one article round trip (40 ms response + transfer) as the longest
read gap, 45 → 166 ms, repeatable across both rounds; time to 64 MB grows ~120 ms. With
prewarm, and everywhere in steady state, the numbers are identical. The p05 250 ms window
throughput during the first seconds also dips (35 vs 63 MB/s on the paced scenarios) while
the ramp climbs — the same early-ramp dip upstream #2272 reports. 166 ms is one article
round trip on the impaired link, far below a player's buffer, but it is a real trade-off:
it is published here for maintainer review rather than tuned away unilaterally, since the
opening floor and ramp constants come from the upstream port.


### Transport gate (#1054, unbuffered TLS transport)

Measured 2026-12-21 on the same hardware class as the tables above (WSL2, 16 vCPU),
corpus seed 1025, loopback only, default `--io primary`, `--scenario sat-tls`. Two
interleaved rounds of the baseline (`07569964`, tokio-rustls + `BufReader`) versus this
PR (new `transport.rs` driving rustls' `UnbufferedClientConnection`), each binary built
with the same release profile; every scenario averages 3 timed repetitions internally.
`cpuMsPerMb` is process-wide and includes the loopback server, which both builds share.
Byte agreement held in every run (`match=true`, identical BODY counts).

| Scenario | baseline MB/s (R1/R2) | branch MB/s (R1/R2) | baseline CPU ms/MB (R1/R2) | branch CPU ms/MB (R1/R2) | reading |
|---|---|---|---|---|---|
| sat-tls-1v-20c | 2007 / 2153 | 2044 / 1977 | 1.20 / 1.30 | 1.27 / 1.26 | within noise |
| sat-tls-1v-40c | 3259 / 3189 | 3709 / 3771 | 1.30 / 1.31 | 1.20 / 1.25 | +16% MB/s, −6% CPU |
| sat-tls-2v-40c | 3296 / 3544 | 3625 / 3571 | 1.45 / 1.47 | 1.36 / 1.34 | +5% MB/s, −7% CPU |
| sat-tls-4v-40c | 2991 / 2942 | 3232 / 3176 | 1.41 / 1.46 | 1.31 / 1.27 | +8% MB/s, −10% CPU |

CPU per MB falls in the three 40-connection scenarios (−6 to −10%, repeatable across
both rounds) and throughput rises there (+5 to +16%). The single-viewer 20-connection
scenario is within run-to-run noise on this virtualized host — the baseline itself swung
1.20 → 1.30 ms/MB between its own rounds — so it shows neither a win nor a regression.
Shard migration counts vary between runs (mig 0–4) and move these numbers more than the
transport does. Not covered by this gate: paced/impaired scenarios (impairment-limited,
the transport cost hides behind the provider), cold-ramp, disk-hit, the 1 GiB sustained
scenarios, PAR2 and archive — the change touches only the provider socket path, which
the sat-tls scenarios saturate.


## Reading the figures

- Compare rows only within the same hardware class, corpus seed and metric names. The
  1.x baselines were recorded on the maintainer's local machine (`"runner": "local"` in
  the v1 baseline files), so on this hardware class the baseline column is a reference
  point, not a like-for-like measurement: 2.x exceeds all three real 1.x baselines here
  (76.9 vs 36.263 and 77.0 vs 60.231 MB/s on the cold ramp, 3559.9 vs 359.673 MB/s on
  the unimpaired whole path).
- 1.x published no PAR2 repair baseline, so the repair tables list 2.x figures only.
- Quote a figure only together with its hardware class and seed. No absolute claims are
  made beyond what was measured above.
- A loopback-only smoke run of the suite (playback and `par2-verify`) runs weekly and on
  demand in `.github/workflows/rust-bench.yml`; it keeps the benchmark compiling and its
  deterministic checks green, and stores the JSON reports as artifacts.
