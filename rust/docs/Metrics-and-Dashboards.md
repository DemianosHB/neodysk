# Metrics and dashboards

neodysk can expose [Prometheus](https://prometheus.io/) metrics at `GET /metrics` on
the same port as the UI and the admin API. The endpoint is **off by default**; turn it on
with `metrics.prometheus` (env `INFINIDYSK__METRICS__PROMETHEUS=true`). Scrapers
authenticate with the admin API key as a bearer token:

```
Authorization: Bearer <admin api key>
```

For a small JSON status payload with a stable shape (Home Assistant sensors, uptime monitors), see [Monitoring API](Monitoring-API).

The response is Prometheus text format (`text/plain; version=0.0.4`). All series are
prefixed `infinidysk_`. Counters are since process start; gauges are current values.

The hot-path series (segment outcomes, hedges, read latency, in-flight reads, disk cache)
are snapshotted by the built-in 2-second sampler, so scraping never adds work to the
playback path.

## Scrape configuration

```yaml
# prometheus.yml
scrape_configs:
  - job_name: infinidysk
    metrics_path: /metrics
    scheme: http            # or https, matching your neodysk URL
    authorization:
      type: Bearer
      credentials: <admin api key>
    static_configs:
      - targets: ["neodysk.local:3000"]
```

Keep the API key out of the file where possible: reference it with an environment
substitution (`credentials: ${INFINIDYSK_ADMIN_KEY}`) or a secrets manager.

## Series reference

### Reads and delivery

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `infinidysk_served_bytes_total` | counter | `delivery` (`fuse`, `webdav`, `play`) | Bytes returned to readers |
| `infinidysk_open_reads` | gauge | — | Files being read right now |
| `infinidysk_waiting_reads` | gauge | — | Open reads whose current stream read waits for data. Short waits are normal; waits before the stream read starts, such as FUSE ordering, are not counted. This does not identify the cause of a wait or measure playback stalls |
| `infinidysk_inflight_reads` | gauge | `delivery` | Open reads per delivery (from the 2 s sampler) |
| `infinidysk_read_latency_seconds` | histogram | `delivery` | First-byte wait of finished reads (click-to-play), with `_bucket`, `_sum`, `_count` |
| `infinidysk_read_permit_wait_seconds` | histogram | `delivery` | Time a finished read's fetches spent waiting for a download permit behind other readers' bulk, with `_bucket`, `_sum`, `_count` |
| `infinidysk_play_direct_total` | counter | `outcome` (`streamed`, `head`, `unservable`, `range_unsatisfiable`) | Direct-play responses by how they ended: a served body (200/206), a `HEAD`, a retryable 503 when nothing could be read, a 416 for a range past the end |

### Segments and the cache

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `infinidysk_segment_requests_total` | counter | `outcome` (`hit`, `miss`, `hedge`, `failover`, `repair`) | Segments by how they were served: cache hit, provider fetch (hedged ones included), hedge race started, failover that served (a won hedge or a later provider after a miss), local repair |
| `infinidysk_hedge_failovers_total` | counter | `result` (`started`, `won`) | Hedge races started, and how many beat the original fetch. Races of the segment being read (no reply yet, or a body that went silent mid-article) and of stalled segments further ahead in the read-ahead window all count. A race asks a different provider of the same priority level than the one that stalled |
| `infinidysk_cache_hits_total` | counter | `tier` (`memory`, `disk`, `shared`) | Segments served from a cache tier without a provider request of their own |
| `infinidysk_cache_misses_total` | counter | — | Segments fetched from providers |
| `infinidysk_cache_bytes_served_total` | counter | — | Bytes served from the cache |
| `infinidysk_disk_cache_bytes` | gauge | `state` (`used`, `pinned`, `edge`) | Bytes the disk cache tier holds; only present while the disk tier runs. `pinned` are entries kept on disk via "keep on disk", `edge` the starts and ends of files (`performance.edge_cache_gb`) |
| `infinidysk_geometry_cache_total` | counter | `result` (`hit`, `miss`, `store`) | Healed-geometry cache lookups: a live entry served, no entry (absent or expired), or a quorum measurement stored |
| `infinidysk_layout_adoption_seconds` | summary (`_sum`, `_count`) | — | Time from a file's first read of an untrusted layout until a provider quorum's posted layout was adopted, summed over files; `_count` is the number of files. Each adoption also logs one unthrottled `the posted layout was adopted` line with `took_ms` |

### Providers

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `infinidysk_provider_bytes_total` | counter | `provider`, `workload` (`stream`, `queue`, `health`) | Decoded bytes received |
| `infinidysk_provider_requests_total` | counter | `provider`, `workload`, `outcome` | Requests by outcome (`retrieved`, `cancelled`, `not_found`, `not_retrieved.<reason>`) |
| `infinidysk_provider_failed_requests_total` | counter | `provider`, `workload` | Requests that failed for the caller after every retry and fallback; missing articles are not counted |
| `infinidysk_provider_latency_seconds` | histogram | `provider`, `workload` | Request latency, cancelled requests left out; with `_bucket`, `_sum`, `_count` |
| `infinidysk_provider_rescues_total` | counter | `from`, `to`, `reason` | Segments a later provider served after an earlier one missed or failed |
| `infinidysk_client_skipped_requests_total` | counter | `workload` | Requests that never reached a provider (open circuit, used-up quota, no download slot) |
| `infinidysk_provider_connections` | gauge | `provider` | Open connections |
| `infinidysk_provider_busy` | gauge | `provider` | Requests in flight or queued |
| `infinidysk_provider_max_connections` | gauge | `provider` | Connection limit |
| `infinidysk_provider_circuit_open` | gauge | `provider` | 1 while the circuit breaker is open |
| `infinidysk_provider_circuit_trips_total` | counter | `provider` | Times the circuit breaker opened |
| `infinidysk_provider_hedge_rescued_total` | counter | `provider` | Fetches that stalled on this provider and were answered first by a hedge on another one. A provider that keeps climbing here only keeps up because it is raced; five rescues within two minutes open its circuit breaker |
| `infinidysk_provider_connect_failures_total` | counter | `provider` | Failed connection attempts |
| `infinidysk_download_permits_free` | gauge | — | Global download permits not in use |

### Queue, health and imports

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `infinidysk_imports_total` | counter | `result` (`completed`, `failed`, `retried`) | Finished import attempts |
| `infinidysk_health_checks_total` | counter | `result` (`healthy`, `unhealthy`, `inconclusive`) | Health checks by result |
| `infinidysk_health_repairs_total` | counter | — | Unhealthy files an Arr is replacing |

### Memory

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `infinidysk_memory_article_budget_bytes` | gauge | — | Read-ahead budget bytes held by completed leases of open readers |
| `infinidysk_memory_article_budget_capacity_bytes` | gauge | — | Configured read-ahead budget across all open readers |
| `infinidysk_memory_decoding_articles_bytes` | gauge | — | Backing heap bytes of in-flight yEnc decode buffers |
| `infinidysk_memory_segment_cache_bytes` | gauge | — | Logical bytes stored in the in-memory segment cache |
| `infinidysk_memory_segment_cache_capacity_bytes` | gauge | — | Configured capacity of the in-memory segment cache |
| `infinidysk_memory_vfs_meta_bytes` | gauge | — | Estimated bytes stored in the VFS decoded metadata cache |
| `infinidysk_memory_vfs_meta_capacity_bytes` | gauge | — | Configured capacity of the VFS decoded metadata cache |
| `infinidysk_process_resident_memory_bytes` | gauge | — | Process resident set size (`VmRSS`) |
| `infinidysk_process_anon_memory_bytes` | gauge | — | Process anonymous resident memory (`RssAnon`) |
| `infinidysk_process_file_memory_bytes` | gauge | — | Process file-backed resident memory (`RssFile`) |
| `infinidysk_process_anon_huge_pages_bytes` | gauge | — | Anonymous memory backed by transparent huge pages |
| `infinidysk_process_swap_bytes` | gauge | — | Process swapped-out memory (`VmSwap`) |
| `infinidysk_process_threads` | gauge | — | OS threads in the process |
| `infinidysk_cgroup_memory_bytes` | gauge | — | cgroup memory in use (`memory.current`) |
| `infinidysk_cgroup_anon_memory_bytes` | gauge | — | Anonymous memory in the cgroup (`memory.stat anon`) |
| `infinidysk_cgroup_memory_limit_bytes` | gauge | — | The cgroup's own `memory.max`, also when it is at or above host RAM |
| `infinidysk_allocator_in_use_bytes` | gauge | — | Live heap bytes (`mallinfo2` `uordblks + hblkhd`) |
| `infinidysk_allocator_arena_bytes` | gauge | — | Bytes glibc obtained for arenas |
| `infinidysk_allocator_mmapped_bytes` | gauge | — | Bytes in active direct `mmap` regions |
| `infinidysk_allocator_trim_total` | counter | — | Idle allocator trims completed |
| `infinidysk_allocator_trim_released_bytes_total` | counter | — | Cumulative RSS drop observed across idle trims |

The `process_*` and `allocator_*` series come from a once-a-minute blocking read of
`/proc/self/status`, `/proc/self/smaps_rollup` and `mallinfo2`, so they exist on hosts
without a readable cgroup v2 as well. They overlap: never add them together or to the
`memory_*` series.

### Runtime

| Series | Type | Labels | Meaning |
|---|---|---|---|
| `infinidysk_runtime_workers` | gauge | — | Worker threads of the primary Tokio runtime; one thread in the release build, NNTP shards on their own threads are not counted |
| `infinidysk_runtime_alive_tasks` | gauge | — | Async tasks of the primary runtime, spawned and not finished |
| `infinidysk_runtime_global_queue_depth` | gauge | — | Ready tasks in the shared queue; on the `current_thread` scheduler these are the tasks another thread woke or spawned (the blocking pool, NNTP shards) |
| `infinidysk_runtime_worker_busy_seconds_total` | counter | `worker` | Wall time each worker spent running tasks; time off the CPU in the middle of that work counts, so CPU throttling reads as busy |
| `infinidysk_runtime_scheduler_lag_seconds` | histogram | — | How late a task woken by a 250 ms timer ran, with `_bucket`, `_sum`, `_count`. High: a task blocked the runtime thread, many ready tasks ran ahead of it, or the process was short of CPU. On the `current_thread` scheduler the timer task queues behind the other ready tasks, so the lag is close to what a task woken on that thread waits |

## Grafana queries and alert rules

Provider error rate (alert when it climbs):

```promql
# Error rate per provider over 5 minutes
sum by (provider) (rate(infinidysk_provider_failed_requests_total[5m]))

# Alert: any provider failing more than 0.1 requests/s for 10 minutes
sum by (provider) (rate(infinidysk_provider_failed_requests_total[5m])) > 0.1
```

Read latency, p95 first-byte wait per delivery (click-to-play health):

```promql
histogram_quantile(0.95, sum by (le, delivery) (rate(infinidysk_read_latency_seconds_bucket[5m])))

# Alert: p95 first-byte wait above 5 s for 5 minutes on FUSE playback
histogram_quantile(0.95, sum by (le) (rate(infinidysk_read_latency_seconds_bucket{delivery="fuse"}[5m]))) > 5
```

Permit fairness (a read blocked on a fetch outranks read-ahead bulk):

```promql
histogram_quantile(0.95, sum by (le, delivery) (rate(infinidysk_read_permit_wait_seconds_bucket[5m])))
```

Cache hit rate:

```promql
sum(rate(infinidysk_segment_requests_total{outcome="hit"}[5m]))
  / sum(rate(infinidysk_segment_requests_total[5m]))
```

Direct-play health (the acceptance signals of the geometry pre-heal, #358/#362): first-byte
wait on the play URL, the share of opens that started from a healed geometry, and how
often a play response could not serve a body at all:

```promql
histogram_quantile(0.95, sum by (le) (rate(infinidysk_read_latency_seconds_bucket{delivery="play"}[5m])))

sum(rate(infinidysk_geometry_cache_total{result="hit"}[5m]))
  / sum(rate(infinidysk_geometry_cache_total{result="hit"}[5m]) + rate(infinidysk_geometry_cache_total{result="miss"}[5m]))

sum by (outcome) (rate(infinidysk_play_direct_total[5m]))
```

Hedge activity (how often slow segments get raced, and how often the race wins):

```promql
sum by (result) (rate(infinidysk_hedge_failovers_total[5m]))
```

Scheduler lag (the server itself could not run ready work on time; distinguishes "playback
waits on Usenet" from "Tokio cannot run the work"):

```promql
histogram_quantile(0.95, sum by (le) (rate(infinidysk_runtime_scheduler_lag_seconds_bucket[5m])))

# Alert: scheduler lag above 1 s for 5 minutes
histogram_quantile(0.95, sum by (le) (rate(infinidysk_runtime_scheduler_lag_seconds_bucket[5m]))) > 1
```

Disk cache fill (only while the disk tier runs):

```promql
infinidysk_disk_cache_bytes{state="used"}
infinidysk_disk_cache_bytes{state="pinned"}   # kept on disk via "keep on disk"
```

## Recent reads and probes (Overview)

The **Recent reads** table on the Overview page groups the reopens of one playback into one
row: the same file, delivery and client, at most two minutes apart. Players reopen the file
on every seek, so one film is not twenty rows.

A **probe** is a short read: it served less than 10 MB, or less than 1 % of a file smaller
than 1 GB. Players often fetch the container header or index with such a read, sometimes
with another user agent or over another URL, before the playback starts. The decision is
made by bytes, never by user agent, so a player that streams a whole file under any name is
a playback. Remove unread downloads uses the same rule to ignore a read.

A probe joins the playback of the same file that is nearest in time (within two minutes),
whatever its delivery or client, and shows in the expanded rows with a **probe** label. It
is not counted in "opens", but its bytes are in the row's **Read** total and its first byte
counts in the first-byte median, because it is part of the start the player waited for. A
probe with no playback nearby is its own dimmed row: a player that only probes and never
plays is what a start problem looks like. The Stats page still counts probes as reads.

## Read sessions (System → Sessions)

The panel lists the open reads plus the newest 100 finished reads of the last 24 hours.
They are kept in memory only, so a restart empties the list. The remove-unread recorder
reads finished reads from its own list, so the panel never competes with it. The direct-play
summary on the Library health page uses the same list.

The list shows ten playbacks per page; use **Previous** and **Next** to move through the rest.
A playback is the reads of one file by one program, plus the short reads that belong to it.
The list refreshes every few seconds and stays on the page you are reading.

The short reads of a playback are folded away. Its probe count (for example **7 probes**)
opens them under the playback, with the same **probe** label, dimmed, each with its own
details button. A probe with no playback nearby is always shown. An open read is never a
probe: every playback starts small.

On a phone, and on any window narrower than 1280 px, each playback is a card: the file name
(wrapping), the delivery, the client on one line, how many opens and probes it has, and
whether a read is still open. Under it, every read and opened probe is a line with its time,
bytes and stalls and its own **Details** button. **Details** shows the whole path, the whole
client string (a long user agent wraps there), the exact time and the counters below.
Wider windows show a table with a details row per session.

`/system#sessions` opens System at this list and moves the keyboard focus to it. The
**All sessions** link next to **Recent reads** on Overview goes there.

The sessions panel shows counters of one read, next to a details row per session. They
come from the read's own trace, not from `/metrics`, and cover that one read only:

| Counter | Meaning |
|---|---|
| Attempts | Provider requests the read made, one per attempt on one provider, failovers and races included. A segment served from a cache needs none |
| Failed | Attempts that ended without the article. A cancelled attempt (the read moved on, or the race lost) is not a failure |
| Hedge races | Duplicate requests started for a segment that stalled. `won` are the ones that arrived first, `lost` the ones that ended unused: the first request answered first, or the duplicate failed |
| Won after | The average time a won race took, from its start to its bytes. A race that wins after seconds did not save the stall it was started for |

A trace keeps the first half and the newest half of its events, 100,000 by default. In a
busy session the middle drops out, and a note under the details row says so: `Attempts`,
`Failed` and the race counters then cover the kept events only, so they stop growing while
the read continues. A larger trace (`POST /api/v1/tracing`, 1,000 to 1,000,000 events per
trace) records a long contested start whole; the trace has to run before the read opens.

## Notes

- `read_latency_seconds` measures the wait from a read reaching the stream to its first
  bytes — not the whole open-to-close session, and not kernel/player time before that.
- Histogram buckets for `read_latency_seconds` are powers of two milliseconds; provider
  latency buckets are powers of two microseconds. `read_permit_wait_seconds` uses the
  same read buckets.
- A read blocked on its next fetch flags that fetch's permit request as gating, so the
  permit queue serves it before other connections' read-ahead bulk; waits spent gating
  land in `read_permit_wait_seconds`.
- When the disk cache tier is off, `infinidysk_disk_cache_bytes` is absent rather than 0.
- `geometry_cache_total` counts every lookup of the healed-geometry cache, so watchtower's
  background pre-measurement shows up as a `store` before the player's open counts a `hit`:
  it measures how often a direct play could start healed, not only what the play route did.
- `play_direct_total` counts play responses, not clicks: a player that probes a URL with
  `HEAD` and then streams produces one `head` and one `streamed`.
