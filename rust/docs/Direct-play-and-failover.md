# Direct play and failover

How a play click becomes a stream: `play.stream_mode=direct` (the default) serves the verified winner straight from Usenet — range-capable, with stall failover — instead of queueing a download first. This page is the detail behind the [Features](Features) row; the addon-facing view is [Stremio addons](Stremio‐Addons).

## The stream

- The play route serves the verified winning candidate directly from your providers, with `Range` support (`206` with an exact `Content-Range`, and `416` past the end).
- **Stall failover:** a stalled read swaps the running stream to the next candidate of the content group mid-stream; a swapped-to release that stalls too fails over again — one hop per stall, all within `play.total_budget_seconds` (default 30).
- Archive-packed releases get their RAR/7z headers inspected on the fly. The inspection cap is `play.archive_inspect_timeout_seconds` (default 20, clamp 5–600) plus `play.archive_inspect_timeout_seconds_per_gb` (default 2, clamp 0–60) per declared GB, never outliving `play.total_budget_seconds`.
- An encrypted archive is opened with the same password resolution the queue import uses: the `{{password}}` in the candidate's NZB file name wins, then the NZB's own `<meta type="password">`. A password the inspection validates means the stream starts instead of falling back; with no password anywhere the members stay hidden and the click falls back.
- An inspection that times out or fails, or finds no video member, is negative-cached per NZB (`play.candidate-negative-cache-ttl-minutes`), so repeat clicks (player probes, followers, retries) skip the re-inspection and fall straight to the queue path.

## Healed geometry

Releases whose NZB segment sizes are wrong ("untrusted layout") are healed once per file: a provider quorum measures the posted geometry (parallel probe, no sequential provider sweep) and caches it per content hash — a plain video file by its own segment ids, a stored archive member by the ids covering its volumes, so members of the same volumes share the measurement (`play.geometry-cache-ttl-seconds`, default 3600, clamp 60–86400, env `INFINIDYSK__PLAY__GEOMETRY_CACHE_TTL_SECONDS`). Every later direct play of the same file starts with the first byte immediately; Watchtower pre-measures it in the background when it warms a verified release.

## Validators and resume

Direct-play responses carry `ETag` (content hash of the streamed segments), `Last-Modified` (release date) and `Content-Disposition: inline` with the release name, so a player can validate and resume. An `If-Range` whose validator no longer matches the served release is ignored and the whole file served. A click resolves a finished or running job by its play content group as well as by release file name, so a re-import under another name still plays from what you have — and every click, the coalesced follower too, lands in the watchdog trail with its own click id.

## Metrics

`infinidysk_play_direct_total{outcome}` and `infinidysk_geometry_cache_total{result}` in `/metrics` measure how often a play body was served and how often a play started from a healed geometry ([Metrics and dashboards](Metrics-and-Dashboards)).
