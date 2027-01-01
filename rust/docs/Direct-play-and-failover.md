# Direct play and failover

How a play click becomes a stream: `play.stream_mode=direct` (the default) serves the verified winner straight from Usenet — range-capable, with stall failover — instead of queueing a download first. This page is the detail behind the [Features](Features) row; the addon-facing view is [Stremio addons](Stremio-Addons).

## The stream

- The play route serves the verified winning candidate directly from your providers, with `Range` support
  (`206` with an exact `Content-Range`, and `416` past the end). The URL ends in the container the
  release's NZB names, so a player that sniffs by extension picks the right demuxer. A `HEAD` probe is
  answered from the NZB alone: no read is opened, no stall watch is armed and no segment is fetched.
- **Stall failover:** a stalled read swaps the running stream to the next candidate of the content group mid-stream; a swapped-to release that stalls too fails over again — one hop per stall, for as long as the stream runs. The swap of a direct stream is itself direct: the next candidate is verified and its file is handed to the open reader from memory, so nothing is queued, imported or listed in the history, and the swap waits for a verification, not for an import (#660). `play.total_budget_seconds` (default 30) bounds the click's resolution work, not the watch: a stream that plays for an hour is watched for an hour.
  - A stall that ends before the backup is ready keeps the release, so a short hiccup does not cut the response. A release that stalls a second time is swapped even if it recovers again.
  - A failover that found no release to switch to is tried again 30 seconds later, as long as the stream keeps stalling.
  - A stall is only a slow release. It leaves the advisory stall mark (`play.stall_negative_marking_enabled`, default off) and nothing else: the next click may play it again, and a release with the same title from another indexer can take the running stream over. Missing or corrupt articles still rule the release out by its title.
  - A failover skips a release Warden lists as dead, as a click does.
  - **The backup is prepared while the stream plays.** A release of 256 MB or more that has played for 30 seconds gets the release it would fail over to resolved in the background: its NZB, its verification, its archive inspection and its measured length. A later swap then finds all of it in the caches. This runs behind every running stream, only while a provider connection is free, once per click, and its NZB download counts against the indexer's limits like any other. A `HEAD` or a player's short read in the middle of the file prepares nothing.
  - A swap checks the next two releases at once and takes the better ranked one that passes. With the next one not prepared this can cost one NZB download more than checking them in turn.
- The video inside a release is chosen the way the library chooses it: a sample next to the
  episode does not become the stream, and when an NZB holds both a small video and the packed
  release, the archive's member plays when it is the bigger one.
- **A season pack streams the episode you clicked**, whether its episodes are plain files or
  members of an archive. The episode is read from the file names (`S01E02`, `1x02`, ranges
  included, and absolute numbers such as `- 05` or `- 01-12`). When the videos are numbered and
  none is the clicked episode, no other episode plays: the click moves on to the next release.
  A release with one video, or with files that carry no number, plays its largest video. A pack keeps the episode tags of its
  files on import (also `S01 - E02` and `1x02`), even when their names would otherwise count as
  obfuscated. The inspection of a packed pack is kept for all its episodes, so the next episode
  does not read the archive again.
- A head of filler is not a stream: when the release's first segment is zero-filled at every provider, the play URL answers a retryable `503` with `Retry-After` instead of handing the player a poisoned container header, and the batch fires the next verified candidate — including the ones the hedge had not reached yet.
- **Hedged batches start the backups whenever the primary cannot play the click.** A batch starts only the best-ranked release and holds the others back for `play.hedge_delay_seconds`. If that release ends before the delay with nothing to play (its NZB could not be fetched, every article is missing, or it verified but its stream or queue commit failed), the held-back releases start at once instead of waiting for a timer that no longer matters. A release that verifies and streams starts no backup at all. A release counts as an attempt only after it has really been started.
- **A ready backup does not wait for a slow primary.** A better ranked release gets twice `play.hedge_delay_seconds` more once a backup is verified; after that the backup plays. The wait also ends 5 seconds before the click's budget, so the backup can still open its stream.
- A click whose budget ends while it waits for its queue job answers a retryable `503` with `Retry-After`, never an empty `200`.
- **The queue fallback gives up on a job only when something else can be tried.** With `grab.stall_failover_enabled`, a job the click queued is removed for the next release when it has made no progress for `grab.stall_failover_window_seconds` or has run longer than `grab.stall_failover_ceiling_seconds`. Both count from the moment the import runs, not while the job waits behind others. With no other release left, the job stays queued.
- A job the click queued and nobody asks for any more (the budget ran out, or the player hung up) is removed after 5 minutes without a request.
- The head read has a deadline of its own: if no provider delivers the first byte by the end of the click's `play.total_budget_seconds` (and at least 5 s after the read started), the play URL answers the same retryable `503` as for an unreadable head, so the batch moves on to the next candidate instead of leaving the player waiting.
- A streamed release's **sidecar subtitles** are listed by the addon's `subtitles` resource: read from the
  NZB the click verified and served through the play route itself (`…/play/{nzbToken}/<name>.srt`), so a
  release no player has downloaded yet still offers the languages it carries. The click keeps that NZB
  in memory for as long as the play token lives (`play.resolution_cache_ttl_hours`, default 168), so this
  works with the search-time preflight off; it is not the 5-minute fetch cache that serves it.
- Archive-packed releases get their RAR/7z headers inspected on the fly. The inspection cap is `play.archive_inspect_timeout_seconds` (default 20, clamp 5–600) plus `play.archive_inspect_timeout_seconds_per_gb` (default 2, clamp 0–60) per declared GB, never outliving `play.total_budget_seconds`.
- The play click fetches a candidate's NZB from the indexer within `play.nzb_fetch_timeout_seconds` (default 30, clamp 3–120; proxy hop, redirect and download together), capped at `play.total_budget_seconds` minus a 5 s reserve for verify and opening the stream. Raise the total budget together with this setting. Large releases (remuxes, UHD, packs) can take over 10 s to download, so a short budget made every uncached large candidate fail. When the transfer fails, the warning logs `elapsed_ms` (the transfer alone, without the wait for the indexer rate limit) and `budget_seconds`, and `raise_setting` names the setting that lifts the budget: `play.total_budget_seconds` while the fetch setting reaches the cap (as with the defaults), else `play.nzb_fetch_timeout_seconds`. NZBs the watchtower or preflight already fetched come from the cache and need no fetch.
- An encrypted archive is opened with the same password resolution the queue import uses: the `{{password}}` in the candidate's NZB file name wins, then the NZB's own `<meta type="password">`. A password the inspection validates means the stream starts instead of falling back; with no password anywhere the members stay hidden and the click falls back.
- **A long stored set starts from its first volumes.** For a set of 5 to 128 stored RAR5 volumes with regular names (`.partNN.rar`) and no password, the inspection reads only the first two and the last volume. The ones between are taken to look like the second one, and the volumes' headers have to add up to the video's size. Each of them is then checked against its own header the first time it is played, before any of its bytes are served. A volume that does not match ends the response, and the player's next request reads every volume. RAR4, 7z, obfuscated, encrypted and uneven sets are read whole, as before. The library import always reads every volume.
- A successful inspection is kept per NZB for `play.geometry_cache_ttl_seconds` (at most 32 releases in memory), so a HEAD, a seek on another play token or a failover swap onto a release already inspected reads no archive header from the provider again. It is also saved to the database, keyed by the NZB's articles and password, so it outlives a restart or an update for the same time.
- An inspection that times out or fails, or finds no video member, is negative-cached per NZB (`play.candidate_negative_cache_minutes`), so repeat clicks (player probes, followers, retries) skip the re-inspection and fall straight to the queue path.
- A swap continues the same response only while the new release has the same length as the one it replaced. A release of another length ends the response: the client's next request serves it under its own `ETag`, instead of bytes cut off at a length that no longer belongs to them. Where the player returns to is described in [A swap to another encode keeps the position](#a-swap-to-another-encode-keeps-the-position).
- A swap prefers a candidate of the same size as the running release (within 0.5 %) over any other: only that one takes the open response over byte for byte, so playback goes on at the same scene without a reconnect. The other candidates keep their order behind it, and none is dropped.

## Library files fail over too

A file that Sonarr or Radarr imported came from no play click, so there is no list of other releases to fall back to. With `play.library_failover_per_hour` above `0` (**Settings → Streaming → Play → Advanced settings**, default `0`, off), neodysk searches for one when such a file fails at every provider while it is being read:

- The search is for the title and year, or the episode, named by the file or its job folder, with the indexers of the first search profile.
- Only a release whose file has **exactly the same size and extension and starts with the same bytes** (up to 64 KB) takes over, so every byte position stays valid. In practice that means a repost of the same file. When the start of the failing file cannot be read, nothing takes over. Anything else is left alone, and the read fails as it does without the setting.
- Nothing is queued or renamed. The library file stays as it is, and the health check its missing articles ask for still replaces it through the Arr.
- Read-ahead PAR2 repair runs first, as for every failover.
- The setting is the number of searches allowed per hour, because each attempt costs indexer hits.

It moves once per open file, and a stalled read starts no search.

## A play token keeps its release

Every request on a play URL used to resolve the click again, so a seek could land on another release than the one that was playing: a mark set between two requests (a stall of another stream, the abandonment below, an expired NZB) moved the next `Range` request to the next candidate, with another length and another `ETag` (#656).

Now the first served response pins the token to what it streams: the release, its file, its length and its validators. For the playback — until the token is unused for four hours — every later request on the token (a seek, a reconnect, a `HEAD`) is answered from that pin:

- It goes straight to range parsing and the open. It resolves no candidate, reads no mark, runs no batch and parses no NZB, so a seek costs no database query and no indexer request.
- It is not a new click. The watchdog trail keeps the one click the playback started with; a seek adds no row. `infinidysk_play_direct_total` still counts every request.
- **Clicks that happen together.** Clicks at the same time on the same release of the same profile (a double click, a player that opens two connections) share one resolution: one batch, one stream or queue job, each click still counted on its own. Clicks on different releases of one search list, or on one title from two profiles, never share one: each starts the release it was on. A click waits for another only when both are for the same release.
- **Which candidates a swap uses.** A direct stream swaps along the list of the play token it was opened on: that token's entry, checked against the token's profile and content group. The candidate that token was clicked on starts the order, so two tokens of one search list can fail over in a different order, and another profile that searched the same title never lends its candidates or its pins. After a swap the stream keeps the token and the profile it started with. A library stream that an earlier click committed has no token any more; it finds the list that holds its release, the newest one first, the same way every time. A token that has left the cache (`play.resolution_cache_ttl_hours`) fails over to nothing: the stream keeps the release it has.
- A mid-stream failover swap moves the pin to the release the stream swapped to, so the next seek serves what the player is reading now, under that release's `ETag`.
- A pinned release that proves unservable (the first read fails) drops its pin, and the token resolves the click again. A short read in the middle of the file that fails (a bounded range of at most 8 MB that does not start at byte 0, such as the file's tail a player reads for a subtitle hash) says nothing about the release: it answers its own `503`, logs at `debug` that the pin was kept, and the next request streams the same release. Filler at the start, a failed open and an open-ended or long range still drop the pin. The stall failover is unaffected: it watches the session, not one request. The same short read on a link's very first request (no pin yet) answers its own `503` too: no other release of the group is tried for it, nothing is marked and no queue import starts.

## A swap to another encode keeps the position

**One length for the response, the swap and the resume.** Every part of a swap uses the same length of a release: the measured one once a provider quorum measured the file's posted geometry (see "Measured before the first byte"), else the NZB's claim. The response headers, the check whether the new release has the length of the old one, the open reader's decision whether it may continue the running response, and the choice whether the position needs a seek-index mapping all read it, so two releases whose NZBs claim one size but whose files differ in length are not taken for the same file, and two with different claims but one real length are. The release a swap moves to is measured first (within the same bounded wait as a first click). A measurement that lands after a response began is read at the swap too: a release that is shorter than the length the response already promised ends that response instead of running past its `Content-Length`.

When a stall swaps a stream to another encode (another size, other container), byte offsets of the old file mean nothing in the new one. The swap ends the open response, and the player reconnects on the same play token. Before the swap, infinidysk reads the seek index of both files (the `Cues` of a Matroska file, the sample tables of an MP4) and maps the byte the reader stood at to a playback time and from there to the keyframe of the new file at or before it. A reconnect then continues at that scene:

- A request with `If-Range` set to the `ETag` of the release the player read before, and an open-ended `Range: bytes=N-`, is answered with `206` from the mapped offset of the new file, under the new `ETag` and `Content-Range`. This holds for every offset the player asks, so a seek that still carries the old `ETag` lands on the same time too.
- A reconnect with an open-ended `Range` and no `If-Range` is taken for the continuation once, if it starts at most 256 MB before the byte the reader stood at (what the player buffered and had not played) and within two minutes of the swap. Any other request, and every request after that one, is a seek into the new file.
- A request without `Range` gets the whole new release from its start, as before.
- The new release has to be a Matroska or WebM file: a cluster is self-contained, so the player can continue at a cluster boundary with the tracks it already knows. An MP4 cannot be continued mid-file (its `moov` is missing), so a swap onto an MP4 keeps the old behavior: the reconnect serves the new release from the start. The old release may be Matroska or MP4.
- The two indexes are read the way the playback reads the files: with the same measured geometry from the geometry cache, so an offset in an index is an offset of the bytes the player is served, whatever the NZB claims about its segment sizes. The read starts no session, arms no stall watch and changes no pin, so it never shows up as a playback. An index is never built on zero-filled segments: a missing article ends the attempt and the swap goes on without a mapping.
- Without a usable index in either file, or when reading them takes more than 10 seconds, the swap goes on without a mapping. It never waits longer for this, and never serves a guessed position.
- The mapping lives in memory with the play token's pin and applies to direct play. A stream from the library has no play token, so its player reconnects on the file path, as before.
- A player that does not reconnect on its own, or ignores the new `Content-Range`, restarts from the head: the server cannot make a client seek.

## A fetch that fails is not a dead release

Only an answer from your providers ("the article is missing everywhere") may mark a release dead, in the failed-candidate cache and in Warden (#658). A candidate whose NZB the indexer did not deliver — the download limit is used up, the rate-limit wait or the download was cancelled, a timeout, a `5xx`, a transport error — is skipped for that click only and marked nowhere; the server logs one warning with a `reason`. A head read that failed once (a provider hanging on the first segment) is skipped for that click only as well; a first segment of filler at every provider keeps the failed mark.

Several things also run once per playback instead of once per request (#657): the NZB a click fetched is kept for the token's lifetime, so a player's second connection is served from what the first one verified, a seek long after the 5-minute fetch cache needs no second indexer download, and a verification younger than 10 minutes is not repeated — in `play.verify_mode=body` too. The verification samples are checked side by side. `play.verify_sample_count` (default 3) of them are spread over the release's data, the first and last article included, so they reach different volumes of a split release; a release whose largest file is a video is sampled in that file only. A sample is no full check: one missing volume of ten is certain to be found only with ten samples. Two requests that open a new token together run one resolution: one of them leads, the other follows its result.

## A release the player gives up on is skipped on the next click

Some players cannot handle one specific release: they open the stream, read the first few
hundred KB and close it, over and over, while the server looks healthy (#646). Retrying the
same release never helps, so the server remembers it:

- A direct-play session counts as a **head-only abandonment** when it ends after serving
  less than 1 MB, without a seek, without a stall and without finishing the range it was
  asked for.
- **Two in a row** on the same release, within 10 minutes and with no progress in between,
  mark it. A session that seeks, reads more than the head or finishes its range clears the
  count and lifts an existing mark the moment it happens, so players that probe the head first and then read the tail are not affected.
- The next click on the same content skips the marked release and serves the next candidate
  of the group, exactly as it skips a stall-marked one. The mark lasts as long as a stall
  mark (`play.stall_negative_marking_minutes`, default 15) and is advisory: when every
  candidate is marked, or the unmarked ones turn out unplayable, the marked ones are tried
  after all instead of failing.
- The server logs one warning with `reason = player_abandoned_head_only` when it sets a mark,
  and the skipped candidate shows in the watchdog trail as skipped for that reason.
- **Settings → Playback & streaming → Playback → Mark releases the player abandons** (`play.abandon_marking_enabled`,
  default on) turns this off. It needs the watchdog (`play.watchdog_enabled`).
- Stall and abandon marks also feed back into Watchtower (when it is enabled): a release so
  marked is demoted in every wanted shortlist that holds it, a demoted winner gets a backup
  promoted at its next keep-fresh, and new resolves skip play-marked candidates. The marks
  stay advisory — a play mark never adds a release to Warden's dead list (see
  [Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight)).

This works for every client of the play URL, including Nuvio behind AIOStreams: the addon
lists the candidates and the server picks among them on each click, so no client has to
support a candidate list.

## The first play of a new release starts healed

An NZB only claims segment sizes; where an article's bytes really sit in the file is known once a
provider quorum has measured the posted layout. Until then every prefetched segment would walk all
providers and fail with a placement error, and a player that gives up on the starving first
connection works on the retry only because the first attempt left the measurement behind (#634).
Two things avoid that:

- **Measured before the first byte.** When the release's geometry is not cached, direct play reads
  the first segment once, which measures the whole run, and stores the result in the geometry cache.
  It waits for this at most 4 s (and never past the click's budget); a slower measurement keeps
  running and still lands in the cache. One measurement is shared by every request for the same
  file, and a release whose copies fit the NZB's layout is not measured again for 10 minutes.
  Stored archive members are not pre-measured; they heal as before.
  The measurement also fixes the file's length. An NZB's segment sizes count the encoded
  articles, so their sum is a few percent above the real file. Once the geometry is measured,
  `Content-Length`, `Content-Range` and range checks use the measured length (also for a HEAD
  and for later requests on the same play link), so a player's probe of the last bytes gets
  them instead of an empty read past the real end (#916). When the measurement is not done in
  time, the response still uses the NZB's length.
  **A `HEAD` never starts a measurement.** It answers with the measured length when an
  earlier request left one in the cache, and with the NZB's length otherwise, without any
  provider traffic (a cold `HEAD`, also with `Range` or `If-Range`, costs no segment fetch). Many players
  send a `HEAD` before the `GET`, and a probe should stay cheap. The next request that reads
  the release measures it, and a `Range` that then starts at or past the real end gets the `416`
  with the real length described below, so a client that planned its ranges from the longer
  length of a cold `HEAD` recovers. If a range then starts at or past the real
  end, which the reader has learned by then, direct play answers `416 Range Not Satisfiable`
  with the real length in `Content-Range` (`bytes */<length>`) instead of the retryable `503`,
  so the click is not moved to another release that is not at fault.
  The measurement runs as stream work with a blocked reader, ahead of read-ahead and background fetches. The first segment it fetched is kept in the segment cache when it fits the NZB's layout, so the stream reads it from memory and downloads it once.
- **One sweep at a time.** While the layout is unchecked, one read asks the providers where the
  file is posted and the other reads wait for its answer (at most 3 s) instead of each walking every
  provider. A hit at a non-zero offset, an adopted layout or three unresolved segments end the
  waiting.

`infinidysk_layout_adoption_seconds` records how long files take to adopt the posted layout.

## A stalled segment is raced, not repeated

A provider that stops answering holds the read up even while other providers are idle, so
the stream starts a duplicate request and takes whichever arrives first:

- The segment the player waits on is raced once it has waited longer than the reader's
  usual fetch time (at least half a second), or once its body has gone silent for a second.
- The next segments in the read-ahead window are raced before the player reaches them,
  so a stall costs a race the reader has already paid for, not a fresh wait.
- **The duplicate never asks the provider that stalled.** It goes to another provider of
the same priority level, preferring a different backbone. A fallback level is only asked
after a miss, as in the cascade: a race must not spend a metered fallback on a hunch.

**System → Sessions** shows how many races a read started, how many won, how many ended
unused, and how long a won race took. A race that wins after seconds did not save the
stall it was started for; a race that never wins means the article is missing on the other
providers too, not that the provider was slow. The counters are explained in
[Metrics and dashboards](Metrics-and-Dashboards) › Read sessions.

The play body is written in 256 KiB frames after the 64 KiB head, the same size the WebDAV GET path uses.

## Preparing the next episode

Off by default (`play.prepare_next_episode`, **Settings → Play → Prepare the next episode**). When a direct play of an episode has read 70 % of the file, neodysk searches the next episode with the same profile and checks a release for it, so the next stream list and the click are answered at once.

- It looks for the next number of the season. When that lists nothing, it tries the first episode of the next season. An episode that has not aired lists nothing, so nothing is prepared.
- The release checked first is the one the player starts by itself: the first with the same [`bingeGroup`](Stremio-Addons#same-quality-for-the-next-episode) as the running one. Without one, the same resolution counts most, then the release group, then the indexer. At most `play.maxCandidates` are tried.
- One episode ahead, one preparation at a time, behind every running stream. Its searches count against the indexer hit limits like any other.
- The prepared stream list is kept for 45 minutes. With the search result cache turned off (`search.result_cache_seconds` = 0) the list is searched again, and only the release check is kept.

It works for plays through a play link (the Stremio addon and the Newznab adapter's direct links), not for library files played over WebDAV, rclone or STRM.

## One stream cannot take the whole pool

A single high-bitrate stream with a deep read-ahead window can hold enough provider
connections to starve other viewers. `play.maxConnectionsPerStream` (default `0`, unlimited)
caps the connections one playback session may use at once, next to the global pool:

- A session is one open file, over all its parts. With a cap of N it has at most N fetches
  on the wire; the rest of its read-ahead waits for a free slot, first come, first served.
- Read-ahead keeps working inside the cap. A slot is held only while an article is
  downloading, so a cap of `1` streams slower but never deadlocks, and a seek frees the
  slots of the window it drops.
- A race for a stalled segment (above) needs a second connection. When the session has none
  free, the race is skipped and the original fetch carries on.
- The global pool still bounds all sessions together; the cap only keeps one session from
  taking all of it. Per-user or per-token limits are not part of this setting.

The change applies to files opened after it is saved.

## Healed geometry

Releases whose NZB segment sizes are wrong ("untrusted layout") are healed once per file: a provider quorum measures the posted geometry (parallel probe, no sequential provider sweep) and caches it per content hash — a plain video file by its own segment ids, a stored archive member by the ids covering its volumes, so members of the same volumes share the measurement (`play.geometry_cache_ttl_seconds`, default 3600, clamp 60–86400, env `INFINIDYSK__PLAY__GEOMETRY_CACHE_TTL_SECONDS`). Every later direct play of the same file starts with the first byte immediately; Watchtower pre-measures it in the background for every verified release in a wanted item's shortlist, not just the winner. New measurements are saved to the database every 30 seconds and at shutdown, and taken back at start, with the life they had left.

## Validators and resume

Direct-play responses carry `ETag` (content hash of the streamed segments), `Last-Modified` (release date) and `Content-Disposition: inline` with the release name, so a player can validate and resume. An `If-Range` whose validator no longer matches the served release is ignored and the whole file served; the same holds for a client that sends the entity tag without its quotes, which RFC 9110 asks for but some players omit. A click resolves a finished or running job by its play content group as well as by release file name, so a re-import under another name still plays from what you have — and every click, the coalesced follower too, lands in the watchdog trail with its own click id.

## Tuning click-to-play for streaming clients

The parts of a click that cost time are known, and each has a setting or a background feature
that removes it. This is the recipe for the streaming chain — Nuvio behind AIOStreams, Streamio
or plain Stremio — in the order that pays off most.

### 1. Warm the candidates before the click

With everything left at its defaults, the most expensive step of a click happens inside it: the
NZB download from the indexer, which can take over 10 s for a large release and is capped at the
click's budget. Two features move it into the background, and both are **off by default**:

- **Preflight** (**Settings → Playback & streaming → Preflight**, see [Watchtower, Warden and
  Preflight](Watchtower-Warden-and-Preflight)) verifies the top candidates of a search in the
  background: it fetches each candidate's NZB — with a 60 s budget of its own, so large
  releases are prefetched too — and probes sample segments on your providers. A click on a
  preflighted candidate takes the NZB from the cache and skips the verification it already
  did; the stream list also shows it as `Verified` and its `Ready`/`availability` markers come
  from the same cache. `preflight.mode = light` verifies the best candidate only, `standard`
  verifies more — either turns the dominant cost of the click into a cache hit. The log line
  `preflight readied candidate(s)` confirms the mode is active.
- **Watchtower** (same page) goes further for content you watch regularly: it keeps a wanted
  list, resolves and verifies its releases in the background and pre-measures their geometry,
  so the first byte of the first play needs no measurement either. Every release in the
  item's shortlist is warmed this way — NZB cached, verification recorded, geometry
  pre-measured — so a stall failover that swaps to a backup mid-stream starts pre-healed too,
  not only the first play of the winner. It is the heavier option — a background loop with
  grab caps — and suits a household that always plays the same new episodes.

A release neither feature has warmed still plays; its click just pays the NZB download.

### 2. Raise the budget for large releases

`play.total_budget_seconds` (default 30, clamp 3–180) bounds the whole click: NZB fetch,
verification, archive inspection and the first byte. The NZB fetch alone is capped at the
budget minus a 5 s reserve, and the archive header inspection (`play.archive_inspect_timeout_seconds`,
default 20, plus 2 s per declared GB) eats from the same budget — so a remux, a UHD or a packed
season can exhaust the defaults before the first byte.

- **Recommendation for large content:** `play.total_budget_seconds = 60` (up to 90 for
  remuxes and packs), and with it `play.nzb_fetch_timeout_seconds` above its default so the
  fetch setting, not the total budget, is what limits the download.
- **The diagnostic is one log line:** a failed fetch warns with `reason`, `elapsed_ms` (the
  transfer alone), `budget_seconds`, and `raise_setting` — the name of the setting to raise:
  `play.total_budget_seconds` while the fetch setting is at its cap, else
  `play.nzb_fetch_timeout_seconds`. If `elapsed_ms` sits near `budget_seconds`, the budget was
  the problem.
- Warming (above) makes most clicks independent of this budget; raise it for the uncached
  tail — a first click on a release nobody searched for before.

### 3. Behind a reverse proxy: the play URL must be the player's URL

The stream list hands the player absolute play URLs, built from `network.public_url` first,
then the play-scoped `play.base_url` (env `INFINIDYSK__PLAY__BASE_URL`), then the request's
own host — or `X-Forwarded-Host`/`X-Forwarded-Proto` when a proxy sets them. A wrong base URL
does not fail the manifest or the stream list; it hands the player links that fail only at
click time, which is the most confusing way to notice. The checklist:

- Set **one** of `network.public_url` or `play.base_url` — the play host as the player sees
  it, scheme included. A value left empty only works when every request already arrives under
  that host and the proxy forwards the `X-Forwarded-*` headers.
- The play host must be **reachable from the player**, not only from AIOStreams: a hosted
  AIOStreams instance proxies the manifest and the stream list, but the play URL is fetched by
  the player itself.
- Turn **response buffering off** on the play route (`/adapters/addon/…`) and pass
  `Range`/`If-Range` and `206 Partial Content` through untouched — seek and resume live on
  exact range answers (see [Stremio addons](Stremio-Addons) › Stable play URLs).

### 4. What "Link expired" means

A play token lives for `play.resolution_cache_ttl_hours` (default 168, env
`INFINIDYSK__PLAY__RESOLUTION_CACHE_TTL_HOURS`); the token's group survives a restart, but
after the TTL the play URL answers `404 Link expired. Re-search in your client.` A player or
addon that cached an old stream list shows exactly that — the release has not vanished, only
the token. Searching the title again produces a fresh list with fresh tokens; keeping
`AIOStreams`/player caches shorter than the TTL avoids the round trip.

## Metrics

`infinidysk_play_direct_total{outcome}` and `infinidysk_geometry_cache_total{result}` in `/metrics` measure how often a play body was served and how often a play started from a healed geometry ([Metrics and dashboards](Metrics-and-Dashboards)).

## Health and visibility

A direct-play stream is not a library file. It is opened as an **adhoc** read: a file that
exists only for this one stream, keyed by the segments it reads, and never imported. So:

- `GET /api/v1/files`, the queue, the history and the `WebDAV` tree list imported content only.
  Nothing from direct play appears there, and no Arr or file-manager client sees it — a mid-stream
  failover swap of a direct stream included.
- Health checks cover the library, so an adhoc stream has no health state and no repair. It is
  read once, straight from your providers.
- What the stream did is visible instead in `GET /api/v1/health/summary`, in its `adhoc`
  section: how many direct-play reads are open and how many recently ended, the bytes they
  served, their stall count and stall time, and the newest reads themselves (the same fields
  `GET /api/v1/sessions` shows, including the trace summary when tracing is on).
- The finished direct plays are kept in the metrics history, and `GET /api/v1/history/plays` lists those of the last 7 days (at most 200), newest first: the release the play link was for (`label`), the client, when the read opened and closed, the bytes it served, the time to the first byte, stalls, seeks and whether it read to the end. Plays from before the `label` existed are not listed, and neither are the small reads that fetch a sidecar subtitle. The Queue page in the UI shows the same list under the import history, as **Direct plays**, ten playbacks per page with the probes of a play folded away behind their count, and hides it while there is none.
- The Library health page in the UI shows that section above the health history, with the same counts.
  Rows appear only while there is a direct-play read to report.
