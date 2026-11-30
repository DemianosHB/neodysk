# Performance figures

This page publishes the measured performance of infinidysk 2.x (this branch) against the
published 1.x (C#) baselines. It is refreshed once per release; each refresh is a pull
request whose title lands in the release notes, so every release carries a line pointing
here.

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
```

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
- 1.x baselines come from `backend.Benchmarks/Baselines/*.json` on branch `v1`, matched
  by scenario and metric name. The 1.x sustained-suite numbers are placeholders
  (30 MB/s), so they are not used as baselines here.

## Published figures

Measured 2026-11-30 on the v2.0.0-beta.11 line (commit `69c2203b`), corpus seed 1025.
Hardware class: shared cloud VM, 5 vCPU (Intel Xeon 6985P-C @ 2.30 GHz), 4 GiB memory
limit, x86_64, Debian 13 (kernel 6.18.35). Playback figures are the mean of 3 timed
repetitions; repair figures are the median of 3 runs.

### Playback — loopback NNTP whole path

| Scenario | 2.x MB/s | 1.x baseline MB/s | to 8 MB ms | to 64 MB ms | longest gap ms | CPU ms/MB | peak RSS MB | BODYs | match |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| prod-4mib | 58.5 | — | 764 | 1532 | 41 | 1.55 | 1253 | 64 | true |
| prod-722kib | 83.5 | — | 170 | 847 | 48 | 1.23 | 1253 | 363 | true |
| cold-ramp-256mib-w4 | 76.9 | 36.263 | 479 | 1188 | 45 | 1.32 | 1144 | 342 | true |
| cold-ramp-256mib-w4-prewarm | 76.9 | 60.231 | 479 | 1189 | 45 | 1.20 | 1144 | 342 | true |
| paced-256mib-w1 | 84.2 | — | 178 | 885 | 45 | 1.21 | 1139 | 342 | true |
| paced-256mib-w4 | 84.2 | — | 178 | 885 | 45 | 1.28 | 1145 | 342 | true |
| paced-256mib-w8 | 84.2 | — | 178 | 888 | 104 | 1.30 | 1149 | 342 | true |
| paced-256mib-w4-4conn | 17.6 | — | 717 | 3728 | 580 | 1.97 | 1149 | 342 | true |
| paced-256mib-w4-40conn | 151.5 | — | 178 | 533 | 44 | 1.14 | 1161 | 342 | true |
| plain-http-like-w4 | 2103.9 | 359.673 | 0¹ | 0¹ | 0 | 1.18 | 20 | 8 | true |
| profile-plain-http-like-w4 | 4666.3 | — | 6 | 29 | 9 | 0.82 | 1247 | 64 | true |
| sustained-plain-buffered-w1/w2/w4/w8 | not run on this hardware class² | placeholder only | — | — | — | — | — | — | — |

¹ The scenario file is 2 MB, so the 8 MB and 64 MB marks are never reached and read 0.
² The 1 GiB corpus does not fit in this VM's 4 GiB memory limit; 1.x publishes only
placeholder baselines (30 MB/s) for these scenarios, so nothing is lost by skipping
them here. Run them on a machine with more free memory to add the rows.

Seek (`seek-8mb-w4`, 6 seek points at 10/100/250/500/750/950 permille, 3 repetitions):
open-ended reads time to first byte p50 = 288 ms (max 344 ms) and to 8 MB p50 = 355 ms
(max 529 ms); reads bounded to 8 MB: first byte p50 = 109 ms (max 166 ms), 8 MB p50 =
177 ms (max 179 ms).

### Repair — playback through the shared pool while a PAR2 repair runs

| Mode | playback MB/s | to 8 MB ms | longest gap ms | repair ms | repair provider MB | source-pass equiv. | seek repair | permits |
|---|---:|---:|---:|---:|---:|---:|---|---|
| par2-idle | 904.7 | 20.7 | 7.6 | — | 0 | 0 | none | restored |
| par2-active | 845.5 | 23.6 | 11.7 | 661.8 | 101.7 | 3.03 | throughout | restored |
| par2-cancelled | 866.8 | 19.8 | 3.9 | 53.2 | 2.6 | 0.08 | after | restored |
| par2-failing | 821.5 | 18.1 | 4.8 | 250.9 | 34.1 | 1.02 | throughout | restored |

par2-active recovered the one lost article (verified bytes 33.6 MB, retained patch
0.5 MB). "source-pass equiv." is repair provider bytes divided by the 33.6 MB source.

### Verify and availability checks

| Mode | Result |
|---|---|
| par2-verify | 33.6 MB verified in 700.8 ms (47.9 MB/s), 35.1 MB provider bytes (1.05 source-pass), permits restored |
| par2-availability | check answered in 343.0 ms, 3 BODY + 61 STAT commands, 1.6 MB provider bytes, 0 preemptions, permits restored |
| par2-availability-active | check answered in 711.4 ms while playing at 184.7 MB/s (to 8 MB 66.1 ms), 132 BODY + 63 STAT commands, 2.1 MB provider bytes, 1 preemption, permits restored |
| par2-availability-idle | check skipped (0 ms) while playing at 193.1 MB/s (to 8 MB 88.1 ms), 128 BODY + 0 STAT commands, 0 provider bytes, permits restored |

## Reading the figures

- Compare rows only within the same hardware class, corpus seed and metric names. The
  1.x baselines were recorded on the maintainer's local machine (`"runner": "local"` in
  the v1 baseline files), so on this VM the baseline column is a reference point, not a
  like-for-like measurement: 2.x exceeds all three real 1.x baselines here
  (76.9 vs 36.263 and 60.231 MB/s on the cold ramp, 2103.9 vs 359.673 MB/s on the
  unimpaired whole path).
- 1.x published no PAR2 repair baseline, so the repair tables list 2.x figures only.
- Quote a figure only together with its hardware class and seed. No absolute claims are
  made beyond what was measured above.
- A loopback-only smoke run of the suite (playback and `par2-verify`) runs weekly and on
  demand in `.github/workflows/rust-bench.yml`; it keeps the benchmark compiling and its
  deterministic checks green, and stores the JSON reports as artifacts.
