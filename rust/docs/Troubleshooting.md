# Troubleshooting

## Reporting a problem

Open an issue at [DemianosHB/neodysk/issues](https://github.com/DemianosHB/neodysk/issues) (fork features and the `rust` branch) or [infinidysk/infinidysk/issues](https://github.com/infinidysk/infinidysk/issues) (upstream behavior). Include:

- the **image tag** (shown on the System page and in `/api/v1/status`)
- a **support pack** from the System page
- for playback problems, a **read trace** (System page → **Read traces**) covering the stall
- steps to reproduce and what you expected

**Never post provider passwords, API keys or cookies.** Release names are not needed either — describe the file generically (e.g. "stored RAR5 episode", "obfuscated 7z season pack").

## First-run / access

- **Anyone can create the admin account until one exists.** Create it immediately and only expose port `3000` to trusted networks afterwards. Until then, do not forward the port.
- A WebDAV client (rclone, a media server) gets `429 Too Many Requests`: it sent wrong passwords repeatedly and is locked out for a while (see `Retry-After`). Fix the password in the client; the lockout ends by itself, and other clients are not affected.
- Forgot the admin password: reset it from the host, see [Accounts and access](Accounts-and-Access#forgot-the-admin-password).
- Login rate-limited or cookies rejected: the server sets `Secure` cookies from its config — check the reverse-proxy/HTTPS setup if logins fail behind a proxy.

## The web page cannot reach neodysk

**Reconnecting…** means the page has not received a live update for several seconds. **Try now** asks the server immediately; the page also retries by itself. Already loaded values and unsaved Settings changes stay on screen while the server is away, and failed reads load again when it answers. Do not reload the page to recover: that would discard unsaved changes.

If the warning stays, check that the neodysk process is running and that the browser can reach its address. Behind a reverse proxy, check that it forwards both ordinary API requests and `/api/v1/events`, and that it does not buffer the event stream. A proxy that answers requests but holds back events makes the page poll every 10 seconds instead and says so in the sidebar. A `502 Bad Gateway` means the proxy could not reach neodysk; fix the upstream address or the stopped process rather than reloading repeatedly. If the browser itself is offline, restore its network connection. A change attempted while offline fails immediately instead of running later without warning.

A section that says its data was not refreshed keeps the last answer on purpose. Use its **Try again** after restoring the connection. On Overview, a named check under the attention list is unknown, not healthy; open that check's page or try it again. Signing out still leaves the page during an outage. If sign-out itself fails, the page says so and stays signed in.

## Mount / playback

### The FUSE mount is missing

The container needs `/dev/fuse`, `SYS_ADMIN`, `apparmor:unconfined`, and `/mnt` mounted `rshared`.

### Stopping neodysk while a file is still open

On shutdown neodysk unmounts the FUSE tree and paces its retries over 2 seconds (every 50 ms) while the kernel answers `EBUSY`, which it does while a media server or player still holds a file open. The mount keeps serving metadata during the retries instead of being detached at once. A retry that is already running finishes rather than being aborted, so a mount that stops answering can hold shutdown until the kernel returns. When the retries run out, neodysk stops the FUSE session and waits for its callbacks, `destroy` and final normal unmount before closing the database. A session that ends externally is marked offline immediately, and neodysk waits for the same cleanup before remounting. During this final cleanup a shared lock on the mount's parent keeps another instance from recovering and replacing the mount until the old unmount attempt ends; other instances can stop at the same time. This coordination is best effort, so let the previous instance finish stopping before reusing its path.

### An old FUSE mount blocks startup

A killed container or a shutdown that ran out of retries can leave the mount attached with nobody serving it. The next start detaches it before mounting, so nothing has to be cleaned up by hand.

- neodysk detaches only its own mount. It opens the directory and checks the mount ID the kernel reports against the mount table, so a symlinked or renamed mount path still matches; it also verifies the filesystem name and that no other mount sits below it. A directory that holds a live neodysk mount, or a mount of another kind, is refused instead of detached, and the log carries `reason` with the check that failed.
- Only one start at a time recovers a directory. A second neodysk pointed at the same directory fails that attempt, keeps retrying with backoff, and names the reason: `cannot lock the FUSE directory for startup` while the first is still recovering, `an active infinidysk mount already uses this directory` once a mount serves it.
- A mount that stops answering gets 3 seconds per check. It is then reported (`the previous FUSE mount did not respond within 3 seconds`), the worker keeps waiting in the background, and stopping neodysk still returns at once. Detaching the stuck mount by hand lets the next retry continue without a restart.
- Repeated failures log and publish their reason once, not once per retry, so a long outage does not fill the log.

Automatic cleanup of a disconnected FUSE mount needs Linux 3.15 or later. On older kernels the mount owner must detach the old mount before neodysk can mount again (`/mnt/infinidysk` is the default; use your own `mount.dir` if you changed it):

```bash
fusermount3 -uz /mnt/infinidysk  # as the user that mounted it
sudo umount -l /mnt/infinidysk   # as root
```

### "Cannot be streamed" archive failures

These only apply to **encrypted** members, members that are compressed or encrypted on top of an encrypted archive member, and unsupported archive types (solid 7z folders, split ZIPs). Stored, deflate (ZIP), LZMA/LZMA2 (7z) and packed RAR4/RAR5 members all stream on demand (`archives.streamCompressed`, default on), and so does a stored archive that sits inside an encrypted archive member.

A compressed (LZMA/LZMA2) 7z member is decoded as it streams, holding only the decoder window and model in memory, so playback can start before the member is downloaded. The flip side: a backward seek inside such a member decodes it again from the member's start, which takes a moment on a large member. Stored members seek instantly.

A password-protected release opens when the NZB name carries the `{{password}}` or the NZB itself carries a `<meta type="password">`; direct play and the queue import read both, the name first. With neither, direct play falls back to the queue path and the import fails with "no password could be resolved" — that is the release's missing password, not a defect.

A release that is a full disc image (ISO, DVD folder, or a [Blu-ray folder](Everyday-Usage#blu-ray-folder-releases) in an Arr category or one neodysk cannot join) or has no importable file is a different case: it cannot be streamed. With [SABnzbd fallback](Everyday-Usage#forward-unstreamable-nzbs-to-another-sabnzbd) set up for its category it goes to the external SABnzbd; otherwise it fails with that reason.

### An import fails although the release looks nearly complete

A lost file fails the import unless neodysk can tell that nothing needed it: the PAR2 file list names everything the release should hold, or the file's name marks it as a subtitle, text file or picture. Without a readable list, a lost file with a meaningless name or an unknown extension fails the import. The parts of a split video (`.001`, `.002`, …) must all be there, each once. With PAR2 repair on, the job waits for the repair first; otherwise the Arr grabs another release.

### A forwarded job does not finish

The job's status on the Queue page carries the reason of the last attempt. Typical causes: the external SABnzbd is unreachable or refused the API key (the log has one `warn` with `reason`, never the key); the path the external SABnzbd reports for the finished job does not start with **Completed folder at SABnzbd**, or the mapped folder is not mounted on this host. Fix the setting or the mount and the job continues at the next retry, up to 30 minutes later. A job the external SABnzbd no longer knows fails with "removed from the external SABnzbd".

### Playback stalls

Check a read trace (System page → **Read traces**) for where the read stalled, the provider priority levels, and the read-ahead and PAR2 repair settings. Two numbers there separate a slow article from a provider splitting its bandwidth: **Body throughput** is each article's own speed (bytes over the time from the reply to the last byte, however many seconds that took), **Bodies at once** is the most articles one provider delivered at the same time. A low body throughput with a single body at once is a slow provider or article; a moderate one with several bodies at once means the connections shared one provider's bandwidth. Health checks get damaged files replaced over time through **Repair via Arr**; PAR2 repair comes after that, and only with [it turned on](Configuration#par2-repair). On the trace page, gray marks under the read-ahead chart show where sampling stopped for more than 2 s; that alone proves no stall, since a paused player leaves such a gap too.

The **Read-ahead** chart on the trace page covers the whole recording: each column shows the fewest segments ready in that stretch and the most ready or downloading, a red mark means nothing was ready, and empty space is a pause. Use the slider or the previous and next buttons under it to read the exact values of every sample.

A very high bitrate file, such as a 4K remux, can outrun the read-ahead window. **Read-ahead** (**Settings → Platform → Performance**) accepts 1–16000 MB — enough for a 16 GB window — and defaults to the selected preset's value (60 MB on Balanced, 150 MB on Max playback). A wider window asks the providers for more of the file ahead of the player, and how much of it may be held decoded is capped separately by **Read-ahead memory, all files** (`performance.read_ahead_memory_mb`), so raising the window alone does not raise memory use.

### The log warns "the server could not run ready work on time"

Playback stuttered although the providers were fast enough: the server's own Tokio runtime ran ready work a second or more late. The warning carries `scheduler_lag_ms`, `workers`, `workers_busy_percent`, `global_queue_depth`, `alive_tasks` and the open and ended read counts, at most once per 15 minutes. Typical causes: CPU overload or throttling (host load, a cgroup CPU cap, a paused container), memory pressure with reclaim or swap, or a task that blocked the runtime thread in a long poll. The "read stalled" warning carries the same sample's `scheduler_lag_ms` and `workers_busy_percent`. The `infinidysk_runtime_*` Prometheus series and `status/runtime.json` in a support pack hold the same numbers over the last 10 minutes; their notes say what each number can miss. The release build runs the primary runtime on one `current_thread` thread; NNTP I/O shards on their own threads are other runtimes and are not counted, and the timer task queues behind the other ready tasks, so the lag is close to what a task woken on that thread waits.

### The log warns "the log file is missing lines"

A slow or stalled log folder (NFS, a full disk, a slow USB drive) no longer blocks playback. Log lines queue to a dedicated writer thread; when the queue is full, new lines are dropped from the file and counted. At most once per 10 seconds a warning appears with `dropped=<total>` and `reason=the log folder is too slow`. The console output has every line; the **Logs** section of the System page and the log file only the newest. Fix the log folder (free space, fix the mount) and the gaps stop.

### A damaged MKV or WebM file

An article no provider has is filled with zeros so that every later byte stays where it was. A strict demuxer stops at those zeros where it expects an element header, so for MKV and WebM neodysk writes the gap as Matroska `Void` elements that end on the next cluster or block. The picture may freeze or break up for the missing stretch, then playback goes on. The log says once per file and gap what was served: `serving a gap as Matroska void elements`, or `serving a gap as zeros` with a `reason`:

- `no cluster before the gap`: the damage is in the file's headers, before the first cluster;
- `no safe rewrite`: the missing article cut an element's own header, or no cluster or block could be found after it;
- `the gap is too long`: more than 16 MiB in one piece;
- a provider or read error, when the bytes around the gap could not be read.

This covers plain files and stored (uncompressed, unencrypted) archive members whose sizes the import could trust. Compressed or encrypted members, MP4, TS and M2TS are served as before. A damaged file can still be replaced: health checks and **Repair via Arr** are unchanged.

### The log warns "no segment serves the read position"

A read asked for a byte inside the file, but no segment serves that position, so the read answers end of data and a play click answers its retryable `503`. The known cause is the file's posted geometry moving while the reader holds bytes measured against the old one: NZB segment sizes are approximate, and once providers have measured where the file is actually posted, the reader works from those numbers (#916). The warning carries `segment`, `position`, `start`, `bytes` and `file_len`. Include them — and a support pack — when you report the line, because the state behind the numbers is what a fix needs.

### A direct play fails with "the first read ended before any byte"

Before 2.10, direct play answered with the length the NZB claims. That sum of segment sizes is a few percent above the real file, so a player that probed the last bytes asked for a position past the real end, read nothing, and got the retryable `503`; a full read also ended early. Direct play now answers with the length a provider quorum measured (#916). When that measurement ends too late for the headers and the range starts past the real end, the answer is a `416` with the real length, not this `503`. If the line still appears on a current version, include the play's trace and a support pack in the report.

### How the stream engine avoids stalls (internals)

The rest of this section is what the engine does on its own; read it to interpret traces, not to configure anything.

- A provider whose body transfer goes silent is cut off by a no-progress watchdog (scaled to that provider's own latency, 5–15 s) and the segment is refetched from another provider, so one stalled connection can no longer hold playback.
- A provider that keeps trickling bytes instead of stopping is cut off too: over each progress window (a sixth of the provider's timeout, at least 5 s) a body must arrive at more than 500 bytes/s of socket time, pacing set in the provider's own speed limit excluded. Status lines, yEnc headers and the article trailer have their own budget (a third of the timeout, at least 10 s), so a provider that keeps sending lines without ever finishing an article is dropped as well.
- A window's first segment after a seek is raced across providers as soon as it is past a healthy provider's first-byte time, so one slow connection cannot become the player's first byte. The same race covers the segments just ahead of the reader (**Settings → Platform → Performance → Read-ahead races**, default 2, 0 turns it off): a successor whose provider has not answered after 250 ms is requested again in parallel, so a stalled article is already fetched when playback reaches it.
- A body that starts and then stops arriving is raced as well: once it has been quiet for a hedge delay (at least 1 s) and another provider in the same priority level has a free connection, a duplicate request runs in parallel, so a provider that goes silent mid-article costs about a second instead of the watchdog budget. A slow but active body is never raced. A body that is silent in mid-transfer is also raced from a read-ahead segment the reader has not reached yet, after at least 1.5 s of silence, but only when a later segment finished on another connection of the same provider in the meantime: that shows the provider is alive and only this one connection is stuck, so the duplicate may go to the same provider's free connection. Such a rescue is not counted against the provider's circuit breaker. Bytes held back by the local download limit do not count as silence. The duplicate goes first to a provider that can start at once: within a priority level, one with an idle or new connection is asked before one whose connections are all busy (the race would only queue there), and among those a provider on another backbone before one on the same backbone or the stalled provider itself. A provider that is known to lack the article is not counted as a place to race to. The race never reaches into a lower priority level.
- A reply nobody waits for any more is drained so its connection stays in step, but not for long: if the provider sends no byte for 2 s while draining, the connection is closed instead. That frees its connection slot, its download permit and every request pipelined behind it at once, so the read that hedged away does not keep paying for the abandoned one. A drain that is still receiving bytes keeps its connection, however slow it is.
- Each timed-out abandoned drain counts as one provider failure (the 2 s failure coalescing window applies), so a provider that goes silent on every body trips its circuit breaker after three of them and is skipped instead of stalling every seek. A drain cut off before the provider answered at all is local cleanup only and is not counted against the provider.
- A provider that stops answering is failed over faster: the circuit breaker counts failures over a 90 s window, so three consecutive waves of 30 s timeouts open it and the next priority level serves the request. An explicit refusal (login rejected, no free connection) still lowers the pool's connection limit at once; a single connection dropped right after the provider accepted it only paces retries.
- A provider that stalls but is rescued every time is paused too: each time a hedge on another provider beats a fetch that stalled on it, the rescue is counted against that provider, and five rescues within two minutes open its circuit breaker (60 s, doubling to 5 min, then a probe closes it again). Without this, hedges would hide the stall from the breaker and the provider would keep taking the first request of every segment. The rescue is not counted when no other provider could take over, and an explicitly forced attempt still passes an open breaker. The Stats page shows the rescues per provider next to the errors.
- If the NZB's segment sizes don't match the posted articles, playback adopts the actual posting layout once at least two providers agree on it, so playback starts immediately instead of sweeping every provider. In the trace this shows up as `adopted the posted layout a provider quorum measured`.

### A media server cannot write to the mount

The mount and WebDAV are read-only, so a media server that saves sidecar files there (subtitles, `.nfo`, `.plexmatch`, trickplay images) is refused: the app sees `Read-only file system` on the mount and `403` on WebDAV, and neodysk logs one warning per attempt. Turn that writing off in the media server, or point its metadata folder at a local path. The refusals appear as `write.rejected` notifications, at most one per path and client in 10 minutes (see [Notifications](Notifications)).

### Playback restarts after a pause (WebDAV idle timeout)

A connection whose client stops reading is closed after `webdav.idle_timeout_seconds` (default 300, Settings → Platform → WebDAV). The setting governs every HTTP response — WebDAV, `/view` and play streams — both the stalled-write guard on the connection and the idle guard on the stream body, and a change applies live, also to open connections at their next stall. Players that fill a buffer and then stop reading (low-bitrate video on mobile and web players buffers 60–180 s) lose the connection when the pause exceeds the timeout and reconnect when the buffer runs dry, which looks like a spinner. Raise the value above the longest pause your players take; `0` never closes an idle connection. The log line `closing a stalled connection` carries `idle_timeout_s` (the value in force) and `rule` (`write_stall`, or `slow_drip` for a client that stays below 64 KB per timeout window in two consecutive windows).

### A virtual subtitle file is slow on first read

A virtual subtitle file (`.de.srt` next to an MKV) is extracted from the video: subtitle packets are spread through the container, so a track is complete only after the parent has been read to the end, which takes minutes on a large episode. The extraction runs in the background with bulk priority (one article at a time, no read-ahead, and it yields to any player waiting for memory), so a cold first read answers `503` with `Retry-After: 5` when no cue arrived within 5 s, and the retry is served from the cache. The track is kept in your disk cache under `subtitles/`, so only the first read of a language is slow; the reads page shows the extraction as its own read of the subtitle path, and `subtitle extraction finished` logs its bytes, seconds and MB/s.

### Play, preflight or queueing fails with "nzb fetch refused" in the log

NZB links an indexer returns in search results follow the same network safety rules as `mode=addurl` (see [Configuration](Configuration) → NZB fetch allowlist). The log names the host and the reason, never the URL. A link to the own host of an **enabled** indexer (the host of its configured URL) is always allowed, also for **Queue** and **Preview** on the Search page and for feeds and watchlists. `mode=addurl` on the SAB API has no such exception, so a leaked SAB API key cannot reach into your network. Common causes when it is refused:

- **The link points to another local address than the indexer URL.** For example the indexer is configured as `http://prowlarr:9696` but its links use `http://192.168.1.5:9696`, or an external host name resolves to a LAN address. Use the same host name in the indexer URL as in its download links, or turn on **Fetch NZBs from local addresses** (`network.fetch_allow_private`).
- **The allowlist is on and the download host differs from the API host.** Some indexers serve NZBs from a separate host. Add that host to **Allowed NZB hosts** (`network.fetch_allow_hosts`).
- **The link points to a link-local or cloud-metadata address.** This is always refused; the indexer is broken or malicious.

### The first play of a packed release is slow, or answers a `503` at the start

A packed (archive) release that was never played has to be inspected before its first byte, which reads gigabytes. The log shows it: `inspecting the archive set of this release (cold start)` when it begins (with `declared_bytes` and the `cap_s` it is allowed) and `archive inspection finished` when it ends (with `found` and `elapsed_ms`). Just before the result, `archive inspection read` says what it read: `bodies` and `bytes_read`, how many volumes were laid out from their first and last article (`quick_volumes`, two articles each) and how many had to be read whole and why (`measured_repeated_article`: the NZB lists an article twice; `measured_last_article_mismatch`: the last article did not fit the size the first one implies; `measured_size_unchecked`: there was no size to check it against). A cold start that reads gigabytes of a packed release shows here whether it took the whole-volume path. It goes on in the background when the player gives up, so the next try finds the result. **System → Sessions** lists the inspections running now above the sessions (the release, the phase, the size the NZB declares and the seconds since it began) and the same list is `GET /api/v1/cold-starts`; an entry that stays for minutes is a cold start in progress, not a dead server, and it disappears when the inspection ends. A player gets no answer in between: it cannot tell a cold start from a stall, so it may time out and ask again.

When the first bytes of the stream cannot be read, the play answers a retryable `503` and logs `the head could not be read` with:

- `kind`: `deadline` (no byte before the click's time window; providers are slow or refusing connections), `read_error` (the read failed; `reason` has the error) or `empty_read` (the read ended with no byte at the start of the file);
- `elapsed_ms` and `head_window_ms`: how long the read ran and the window it had;
- `size`, `start`: the file size and where the read started;
- `first_zero_filled_segment`: the first segment that every provider lacked, when there was one.

Send these lines with a bug report; they tell a slow provider from an empty read.

### "The NZB could not be fetched from the indexer" in the log

Play, the watchtower and preflight log this warning when an indexer link did not give an NZB. The release is not marked as dead, and the next click tries it again. The line carries a `reason` and a plain-language `cause`; they tell you where to look:

| `reason` | What happened | What to check |
| --- | --- | --- |
| `indexer_answered_without_an_nzb` | The indexer (or the proxy in front of it, such as Prowlarr) answered, but with an error status, an empty body or one that is too large. The host was reachable. | The indexer's own status, its API limits and its error log. |
| `fetch_refused_by_network_policy` | The network safety policy refused the address, or the target of a redirect. The indexer's own host is always allowed, even on a private address. | The steps in [nzb fetch refused](#play-preflight-or-queueing-fails-with-nzb-fetch-refused-in-the-log), the section before this one. |
| `fetch_timed_out` | The fetch did not finish in time. | `elapsed_ms` next to `budget_seconds` in the same line; raise the setting the line names when they are close. |
| `connection_failed` | DNS, connect, TLS or the transfer failed. | The indexer URL, the proxy and the network between the server and the indexer. |
| `bad_or_too_many_redirects` | The link redirected too many times or to an unusable location. | The indexer's download link settings. |
| `indexer_download_limit_reached` | The indexer's download limit for the day is used up. | The limit in the indexer's settings. |

### Files reported missing or damaged

The scheduled health checks fix them over time (**Repair via Arr** before PAR2). To check the whole library at once — after a 1.x import, a provider change or a long offline period — use **Scan library** on the Library health page; it shows progress and can be stopped. A file that hit the replacement limit (3 automatic replacements of the same episode, movie, album or book per Arr in 14 days) is kept and moves to Needs action on the Library health page (the list shows the count, pages through all files and updates live) — **Repair via Arr** there allows one more attempt past the limit.

Damage that playback reports stays on record even when a health check is running at that moment: the check's own result cannot overwrite the miss, and the file keeps a short retry until the follow-up work (PAR2 or media analysis) is queued. A playback report also moves a pending analysis behind the confirming check, so the file that needs attention is served first. A check that needs PAR2 or analysis and does not get it queued — a full repair queue, for instance — retries within a minute instead of waiting for its routine date.

A replacement an Arr has already accepted keeps its place when playback reports damage afterwards. The file stays visible for the confirming check, and the download the Arr queued carries on in the same history entry and on the same share of the replacement limit, also when that limit is already used up. Only that queued download can use the charge, and a check that finds the file whole ends the wait.

### An import after a PAR2 repair

The import that follows a repair reads each repaired file in full and checks it against the PAR2 checksums. It fails if a surviving article changed since the repair, or if the stored repair file was lost or damaged and no provider has the data. An outage of the repair storage is not a failure: the import waits and tries again.

### "wrong archive password, or the encrypted header is damaged"

RAR4 and 7z have no password check, so damaged encrypted headers look exactly like a wrong password. With [PAR2 repair](Configuration#par2-repair) on and recovery files in the post, neodysk lets PAR2 check the posted bytes before it gives up; a repaired release is imported as usual. If PAR2 finds nothing wrong, or cannot be used, check the password in the NZB name (`{{password}}`) or in the NZB's metadata. An NZB that was packed inside another download is not repaired this way.

## Provider speed tests and tuning

- **A speed test refuses a budget or quota before requesting articles.** Raise the budget, lower the connection count or pipeline depth, or wait for quota to reset. The error names the actual opened cohort, depth, required and received bytes, the in-flight and cleanup reserve, and the room left. Fewer successfully opened connections can make the same budget valid; the runner checks that cohort before any STAT or BODY.
- **The preview cannot estimate a download.** A recent speed on the same route and a comparable download limit are required. The budget is an upper bound, not a target: setup, framing and cleanup count too, so a test can stop below it. A block quota needs explicit consent. Likely account siblings share admission checks only when username and profile or hostname match; their own quota counters are never written.
- **No new speed is stored.** Cancelled, preempted, incomplete and failed runs, a single usable connection, and unverified cleanup do not replace the earlier speed. The dialog gives the reason and its warnings. Stop leaves the dialog open; closing it stops only the job being viewed, never a newer or different job.
- **A speed test answers "playback is active" or stops with the playback reason.** The test measures on the production workers, so playback, prewarm and new VFS reads preempt it immediately; a read that is already open also refuses the start. Stop playback and start the test again; a preempted run stores no speed.
- **A speed test answers that due queue work has priority.** Due jobs and active imports get their turn before the benchmark gate is taken; the test retries briefly and then refuses. Let the queue drain or pause it, then start the test again.
- **A speed test uses fewer connections than the provider allows.** It keeps one or two of them free for playback, uses only the tested ones and opens no others while it measures. When the tested connections are lost during the test, it stops with a connection reason and stores no speed.
- **Ignoring the download limit is refused.** The test measures on the production workers, whose connections carry the shared download limiter, so `ignore_download_limit` cannot be honored; run the test with the limit in place.
- **A tune refuses to start with "the providers are busy".** A tune holds every enabled provider pool exclusively and drains their production connections for the whole run, so playback, imports or health checks must be idle first. Stop what is running and start the tune again; starting playback during a tune cancels the tune instead.
- **A tune stops with the provider's reason instead of showing a slow number.** Every measurement first opens all requested connections. When the login was refused or the quota is exhausted, the tune aborts with that reason. The same goes for an account limit (`502 connection limit … reached`) that lets no connection through at all. A port the provider does not support, or one that resets the connection or fails the TLS handshake before any connection opens, is shown as skipped and the other ports are still measured; once a port is skipped, its other connection counts are skipped without another attempt; a combo that only times out is skipped once, and a second timeout stops the run.
- **A tune says the provider allowed only some connections.** The provider refused the rest over its limit. The tune waits five seconds, because the provider may still count connections that have just closed, and tries again; when it is refused once more, it goes on with as many as opened and recommends no more than that. If the number is lower than your plan's limit, something else is using the account.
- **A tune shows dropped connections.** The provider or the network ended them during that measurement. neodysk replaces one only after five seconds, so the provider does not count both. Many drops at a high connection count suggest a lower one.
- **Two entries of one provider open fewer connections than their numbers add up to.** They log in to the same account and share its limit; see [Network limits](Configuration#network-limits). If you had split the plan's limit between them, state the full limit in each.
- **The connection hint during the depth sweep names the recommended combo.** The depths are measured at the recommended port, security and connection count, and the dialog shows that count while the sweep runs; before the sweep starts, no hint is shown.
- **Sample log lines carry one UUID per measurement** with the requested, opened, lost, closing, closed and remaining connection counts, whether connections had to be aborted, and how many QUIT commands succeeded, failed or were skipped. `opened` counts the connections before the measurement and `closing` those left when it ended, so `closing` is lower when the provider dropped some in between. Include those lines in a support request when a tune misbehaves.

## Memory

### The log warns that the memory settings exceed the limit

At startup and on every settings save neodysk compares read-ahead memory, the memory cache and the metadata cache, plus a 256 MB baseline, against 85 % of the memory limit it detects: the tightest cgroup v2 `memory.max` above its own cgroup, otherwise the host's memory. The warning names the estimate, the limit and the preset that would fit (see [Configuration](Configuration#memory-budget)). Nothing changes by itself — lower **Read-ahead memory, all files** or the memory cache, or give the container more memory. Without cgroup v2 the detected limit is the host's memory, so a container cap set on a cgroup v1 host is not seen.

### The container is OOM-killed

An OOM kill means the kernel found nothing left to reclaim, so less configured memory helps more than a bigger cache: start with the warning above and remember that every connection's pipeline holds several articles in flight. While neodysk runs it also warns, at most once every ten minutes, when anonymous memory inside its cgroup passes 85 % of the limit — that warning means the pressure is real right now, not just configured. neodysk returns unused memory after idle time, but it never evicts the segment cache or the metadata cache under pressure — those only follow their own size limits.

### Memory stays high after playback stops

Expected up to a point: the allocator keeps freed pages for reuse. Once the process has been idle for two minutes and that overhead exceeds 64 MB, it hands the unused heap pages back to the OS, at most once every ten minutes; the log shows each trim with the observed drop in MB, the support pack carries the history. A trim that the kernel refuses is retried later, not forced.

## Upgrades

Back up the config directory (`/config`, including `repairs/`) before upgrading. Moving from 1.x is a breaking change — see [Upgrade from 1.x](Upgrade-from-1x).

## Getting help

- [Issues](https://github.com/DemianosHB/neodysk/issues)
- Upstream help docs: [infinidysk.com/v2/help](https://www.infinidysk.com/v2/help/)