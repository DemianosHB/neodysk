# Stremio addons (Nuvio, Streamio, AIOStreams)

The fork exposes every search profile as a Stremio-compatible addon, so Stremio-based addons such as **Nuvio**, **Streamio** and **AIOStreams** can resolve and play Usenet releases directly from your configured indexers — nothing is downloaded to disk first; the play URL streams the video from your providers on demand.

## 1. Prerequisites

1. Configure at least one indexer under **Settings → Extras → Indexers** (Newznab, or pulled from Prowlarr via **Settings → Extras → Prowlarr**).
2. Create a search profile under **Settings → Extras → Profiles**: give it a name. A random **token** is generated automatically — this token is the secret in the addon URL, so keep it private.
3. In the profile, choose the indexers to use (leave all unchecked to use every enabled indexer) and optionally set quality sort, preferred audio languages and query fallback.

`enabledAdapters` empty/`null` enables all adapters (`addon` + `newznab`). Restrict it to `["addon"]` for Stremio-only or `["newznab"]` for Newznab-only.

## 2. The addon (manifest) URL

Each profile exposes a Stremio addon manifest. In the profiles table, use the **manifest** button to copy it:

```
http(s)://<neodysk-host>:3000/adapters/addon/<token>/manifest.json
```

The manifest advertises:

- id `nzbdav.profile.<token>`, resources `stream`, `subtitles` and `catalog`, types `movie` and `series`
- with a TMDB key set, first the catalog `neodysk-titles-<token>` for both types, with the required extra `search` ([title catalog](#title-catalog-movies-and-series-with-posters))
- the catalog `neodysk-<token>` for both types, with the optional extras `search` and `skip` ([searchable catalog](#searchable-catalog-search-from-inside-the-player))
- id prefixes `tt`, `tmdb`, `tvdb`, `kitsu`, `mal`, `anilist` and `search` (the catalog's own ids, [searchable catalog](#searchable-catalog-search-from-inside-the-player))
- `behaviorHints.configurable` always `true`: the addon has a configure page ([configure page](#configure-page-pick-the-profile-while-installing-316))
- `behaviorHints.configurationRequired` only when the profile opts in ([configure page](#configure-page-pick-the-profile-while-installing-316))
- CORS enabled (`Access-Control-Allow-Origin: *`), so browser-based addon UIs can call it

Relevant routes behind it:

| Route | Purpose |
|---|---|
| `GET /adapters/addon/<token>/manifest.json` | Addon manifest |
| `GET /adapters/addon/<token>/catalog/{type}/neodysk-<token>/search=<query>.json` | Search the profile's indexers from inside the player ([searchable catalog](#searchable-catalog-search-from-inside-the-player)) |
| `GET /adapters/addon/<token>/catalog/{type}/neodysk-titles-<token>/search=<name>.json` | Movies or series by name, with posters ([title catalog](#title-catalog-movies-and-series-with-posters)) |
| `GET /adapters/addon/<token>/stream/{type}/{id}.json` | Stream list for a movie/series id |
| `GET /adapters/addon/<token>/subtitles/{type}/{id}.json` | Subtitle list for a movie/series id ([subtitle selection](#subtitle-selection-subtitles-resource)) |
| `GET /adapters/addon/<token>/play/<nzbToken>.<container>` | Plays the chosen release as an on-demand stream (`.mkv` when the release's own container is not known from its NZB) |
| `GET /adapters/addon/<token>/play/<nzbToken>/<name>.srt` | One sidecar subtitle of that release ([subtitle selection](#subtitle-selection-subtitles-resource)) |
| `GET /adapters/addon/<token>/configure` | The configure page Stremio opens while installing ([configure page](#configure-page-pick-the-profile-while-installing-316)) |
| `GET /adapters/addon/<token>/configure/profiles` | The profiles the page offers, and the current pick ([configure page](#configure-page-pick-the-profile-while-installing-316)) |
| `PUT /adapters/addon/<token>/configure/selection` | Stores the pick ([configure page](#configure-page-pick-the-profile-while-installing-316)) |

A parallel Newznab adapter for Prowlarr & friends lives at `/adapters/newznab/<token>/api`. Wherever `<token>` appears, a [personal access link](#personal-access-links-one-url-per-person)'s token works in its place.

## 3. Connect the addon

Add the manifest URL as a **custom addon** in the respective addon:

- **AIOStreams**: add a custom addon with the manifest URL above.
- **Nuvio** / **Streamio**: in the addon's settings, add the manifest URL as a custom addon / custom source.
- **Plain Stremio**: add the manifest URL directly as an addon URL.

Once added, searching a movie or series in the addon returns neodysk streams — either from another addon's metadata id or from neodysk's own catalog search ([searchable catalog](#searchable-catalog-search-from-inside-the-player)); clicking one starts playback immediately via the play URL (`play.stream_mode` defaults to `direct`, which streams the winning release straight from Usenet instead of queueing it first). How to keep that click fast — warming candidates in the background, budget settings for large releases, and the reverse-proxy checklist for stable play URLs — is the recipe in [Direct play and failover](Direct-play-and-failover) › Tuning click-to-play for streaming clients.

## Personal access links (one URL per person)

The profile URL above is one secret shared by everyone who installed it, so ending one person's access means changing it for all. Under **Settings → Extras → Profiles → Addon access** you can instead create one **access link** per person:

1. Choose **Add link**, name the person and pick the search profile the link searches with.
2. Copy the addon URL. It is shown **once**; only a hash of it is stored.
3. Add that URL in Stremio for that person.

The link has the same shape as the profile URL, with the access token (`ndaddon_…`) in place of the profile token, and opens the same routes (manifest, catalog, stream, subtitles, play, the Newznab feed and NZB links). Everything it generates, including play URLs, carries the access token.

- **Revoke** ends one link on its own: its manifest, searches and already-issued play URLs answer `404`, exactly like an unknown token, and every other link and the profile URL keep working. Revoked links stay in the list until deleted.
- The list shows when each link was last used. Sessions and the Watchdog show the person's name for plays made through it.
- Existing installs need no change: profile URLs keep working until you turn on **Require access links** (`addon.require_access_tokens`). Once on, a bare profile token answers `404` as well. A tip on the Recommendations page suggests it once the first link exists.
- A link follows its profile: when the profile is removed, the link opens nothing until a profile with that token is back.

## Limits per link

Each link can have its own limits, set with the gauge button on its row. All are empty (no limit) for a new link and for links from before this feature; a change applies to the next request, without a restart. Units are decimal.

| Limit | What happens at the limit |
| - | - |
| Streams at the same time | A play of another movie or episode answers `429` before any indexer is asked. Ranges, seeks, reconnects and failover of what already plays never count again. A stream counts until 30 seconds after its last request ended. |
| Bandwidth in MB/s | All streams of the link share it. Other links are not slowed, also when they read the same file. |
| Data per month in GB | New streams are refused for the rest of the calendar month (server time); one that is running may finish. Bytes sent to players are written once a minute, so a crash loses at most that much. |
| Last day of the link | From the next midnight the link answers like a revoked one and shows **Expired**. |

- Refused plays appear in the **Watchdog** log with the person's name and the reason.
- Limits hold for URLs the link gets. Before this release, subtitle URLs handed to a link carried the key that opens `/view` for every library file; someone who kept one can still use it without limits. Changing `webdav.download_key` ends that, and also breaks STRM files written with the old key.
- A link with a bandwidth or data limit lists no native `nzbUrl` entries: Stremio fetches those itself, so neodysk could not enforce either.
- The limits cover the addon's play URLs and the `/view` URLs they redirect to. NZB downloads and subtitles only follow the end date. WebDAV and the mount have no limits.
- The shared profile URL stays unlimited. Turn on **Require access links** if everyone should be limited.

## Report playback to Trakt, Simkl or MDBList

An access link can be connected to a Trakt, Simkl or MDBList account, one of each if you like, so what that person plays through the addon shows up in their history. It is off until you connect a link. Bare profile tokens are shared by several people and are never reported.

**Set up.** Open **Settings → Extras → Profiles → Addon access**. Each person's link has one line per service.

| Service | What you need once | Connecting a link |
| - | - | - |
| Trakt | Your own app at trakt.tv (**Settings → Your API apps**): client ID and secret | **Connect**, then type the shown code at Trakt |
| Simkl | Your own app at simkl.com (**Settings → Developer**), registered for **AUTH V2**: client ID only | **Connect**, then approve the shown code at Simkl |
| MDBList | Nothing | **Connect**, then paste that person's API key from mdblist.com (**Preferences → API Access**) |

The switch turns reporting off and on; the unplug button forgets the login. Revoking or deleting the link removes it too.

**What is sent, and when.** Only to the services the link is connected to (`api.trakt.tv`, `api.simkl.com`, `api.mdblist.com`): the title's IMDb, TMDB or TVDB id (for an episode the show's id with season and number), a progress in percent and, as the app's name, `neodysk`. A start is sent after about two minutes of playback and a stop about two minutes after the player closed the stream. No file names, release names or anything about other links.

**What counts as playback.** Only direct play of a movie or an episode that has an id. WebDAV, FUSE, Plex and Jellyfin reads are not reported (use the plugins of those players). Library scans, subtitle lookups and `HEAD` requests do not count, and one player's many range requests, reconnects and failovers are one play.

**Progress is an estimate.** Players read far ahead, so neodysk takes the smaller of the position in the file and what the elapsed time allows since the last jump, using the runtime the video file states. All three services mark a title as watched from 80 %. If the file states no runtime, nothing is marked as watched. A player that downloads the whole file at once and then plays it from its own buffer reports a low progress.

If a service refuses the login or the API key, the link shows **Disconnected**; connect it again. A service that is down or slow never delays playback; a report is tried a few times and then dropped. Anime ids (`kitsu:`, `mal:`, `anilist:`) are mapped to the show's id; a title without a mapping is not reported.

## Repeated stream requests share one search

Players ask for the same stream list several times: opening the detail view, re-sorting, trying again after a failed play. A search that ran moments ago is reused instead of querying every indexer again. This keeps the indexers' API and download limits for the play click, which has to fetch the winning release's NZB.

- The result is kept for `search.result_cache_seconds` (default 30, clamp 0–300; `0` turns it off), per profile, content type and id. The catalog search shares the same cache.
- A repeat within that time returns the same releases with the same play URLs. The response still carries `Cache-Control: no-store`; the cache lives only on the server.
- Nothing clears it early. A change to the profile's indexers or quality sort, or a newly posted release, shows up after at most that many seconds.

## Dead releases are left out of the stream list

The stream list leaves out releases that are known to be dead, so Nuvio, AIOStreams and Stremio do not offer them. Three things work together:

- **Every answer is filtered.** Before the list is sent, a release is left out when preflight or an earlier click found its articles missing, a click found its file broken, or Warden lists its fingerprint (with `warden.hideDead` on). This also applies to a repeat served from the search cache, so the second request of a player no longer shows a release that turned out dead after the first one. These are lookups in memory only; they add no time. When every release is dead, the list stays as it is, so the player never gets an empty answer for content that exists.
- **Preflight checks several releases at once.** With preflight on, the top candidates are checked in rounds of `preflight.parallelChecks` (default 3) side by side, so dead releases near the top are found quickly ([Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight)).
- **The first answer waits a little for that check.** With preflight on, the stream list waits up to `preflight.streamWaitMs` (default 2000 ms) for the check its search started, but never past `preflight.streamDeadlineMs` (default 4000 ms) counted from the request's arrival. A slow indexer search therefore shortens the wait instead of making the answer late. The check keeps running after the wait, and the next request sees its result.

**Choosing the times.** AIOStreams drops an addon that has not answered within 6 seconds. The default deadline of 4 s leaves 2 s for the network, a reverse proxy and AIOStreams' own work. A cached NZB plus the provider check takes well under a second; a fresh NZB download from the indexer takes about 0.3–2 s, so 2 s of waiting covers most first checks. Raise `preflight.streamDeadlineMs` only when neodysk and the addon host sit close together, and set `preflight.streamWaitMs` to `0` to answer at once and rely on the filter alone. Without preflight (`preflight.mode = off`) nothing waits and only the filter applies.

## Stream entries and labels (AIOStreams / Nuvio)

Each stream in `stream/{type}/{id}.json` is shaped for AIOStreams' usenet/NzbDAV-style entries, so clients can show meaningful labels and sort/filter like they do for debrid streams:

- `name` (`[NZB] <indexer> · <resolution>`, e.g. `[NZB] nzbgeek · 1080p`; the resolution tier is `2160p`, `1080p`, `720p`, `576p` or `480p`, parsed from the release title, and left out when the title names none), so a client can sort and filter on quality from `name` alone like it does for debrid addons. `title`/`description`: release name, size, parsed quality (e.g. `1080p WEB-DL`), age, indexer (and [how many list it](Search-and-Profiles#the-same-release-on-several-indexers)), and `Ready`/`Verified` markers plus language flags. For an analyzed library release, see [below](#what-library-files-state)
- `url`: the absolute play URL, ending in the release's own container (`…/adapters/addon/<token>/play/<nzbToken>.mkv`, `.mp4`, `.ts`, …) so a player that sniffs by extension picks the right demuxer; a release whose video only shows up inside an archive keeps `.mkv`
- `nzbUrl` instead of `url`: the native variant ([native NZB streams](#native-nzb-streams-nzburl)) that a player with its own Usenet engine plays, only listed when `play.emit_nzb_url` is on
- `fileIdx`: index of the streamed video file inside the NZB (present when the NZB is in the preflight cache, i.e. the release was preflight-verified)
- `videoSize` is the size of the file the play URL streams, because clients treat it as that file's size (subtitle lookups by size, size filters), not the size of the release with its PAR2 files and samples. It is the length a provider quorum measured for the file when the geometry cache has it; else the video file's size as its NZB lists it (a few percent above the real file, the encoding overhead of its articles), when the NZB is in the preflight cache; else the release size. No provider is asked to build a stream list. A release that is packed in an archive keeps the release size until a click has inspected its archive: while that inspection is still held, `videoSize` is the stored member's exact length from the archive headers (it carries no `videoHash`).
  `videoHash` is the `OpenSubtitles` hash of that file (its size plus the sums of its first and last 64 KB), which Stremio looks subtitles up by. It is sent only when it was computed over the measured size that goes out as `videoSize`, never over the NZB's claim, and only for releases that Watchtower warmed (it reads the first and last segment once the geometry is measured). Every other entry carries none, and the client reads the file's ends itself; building a stream list never reads a segment for this. The hash is kept in memory for as long as the measured geometry is (`play.geometry_cache_ttl_seconds`). The size in the description line stays the release's size.
- `behaviorHints`: `filename`, `videoSize`, `bingeGroup` ([below](#same-quality-for-the-next-episode)), `notWebReady` (always `true`: the play URL serves the release's own container, mostly MKV, which is what the Stremio spec marks as not web-ready), plus the hints AIOStreams reads directly instead of guessing from the text:
  - `indexer`: the indexer that listed the release
  - `publishDate`: when it was posted (RFC 3339), so AIOStreams can filter and sort by age
  - `duration`: the length in seconds, only for an analyzed library file; AIOStreams works out the bitrate from it
  - `service: "nzbdav"` and `cached`: AIOStreams treats the entry as an NzbDAV stream; `cached` is `true` when the release is in the library or preflight-verified, so a click streams at once. Without `service`, AIOStreams reads `[NZB]` in `name` as its own Usenet engine with nothing cached, and an "exclude uncached" setting hid every neodysk stream. The native `nzbUrl` entry carries no `service`.
- `meta`: `indexer`, `inLibrary`, `availability` (`available` when preflight-verified), `par2` (whether the NZB carries PAR2 recovery blocks), `languages`, `subtitleLanguages`
- `failoverId` / `extra.failoverId`: the play token, so AIOStreams can group failover entries

The play token is 32 hexadecimal characters from all 16 bytes of a random UUIDv4. That is 122
random bits, because a UUIDv4 has 6 fixed bits. The play URL is the only authentication on its
route: the profile or access token must resolve to the profile that owns the cached entry named by
the play token. The complete URL is therefore a bearer credential. The token expires with
`play.resolution_cache_ttl_hours` (default 168 h, env
`INFINIDYSK__PLAY__RESOLUTION_CACHE_TTL_HOURS`), so a leaked link stops working when its entry
leaves the cache. Keep the profile or access token private, and treat the play token as secret too.
The shorter 16-character tokens from before the change still resolve until they expire.

The same `availability` marker appears on search results (`/api/search-indexers`). Availability is derived from the preflight verifier's cache plus the NZB itself — no per-request provider probing at stream-list time.

The installation stays a **custom addon**: nothing about how AIOStreams, Nuvio or Stremio install the manifest URL changes; the entries above are what AIOStreams sees and labels.

### What library files state

When a release is in the library and its file was analyzed by the health check's media analysis, the entry states what is in the file, not what the indexer claims:

- the audio language flags and `meta.languages` come from the audio tracks (commentary tracks add nothing),
- the `💬 Subs:` line and `meta.subtitleLanguages` come from the embedded subtitle tracks and the subtitle files beside the video; a file with neither lists none,
- an extra line names video codec, HDR and the main audio track, for example `🎞️ HEVC · HDR · EAC3 5.1`,
- `behaviorHints.duration` carries the length in seconds.

A track without a language counts as unknown, and the indexer's claim stays. A season pack states the file of the requested episode. Building the list reads only the database.

AIOStreams as a custom addon reads the language flags and the duration (checked against its source from December 2026). It does not read the subtitle or video/audio lines; those show in Nuvio and Stremio, and in AIOStreams only with "Format Passthrough" on.

### Same quality for the next episode

A player starts the next episode with the first stream that has the same `bingeGroup` as the running one. `play.bingeGroup` (**Settings → Play → Advanced settings → Next episode follows**) says what that group is made of:

| Value | `bingeGroup` | Effect |
|---|---|---|
| `resolution` (default) | `nzbdav\|<type>\|<resolution>` | Same resolution, from any indexer and release group |
| `release_group` | `nzbdav\|<type>\|<resolution>\|<group>` | Also the same release group, so look and audio stay alike; auto-play stops when the group has no next episode |
| `indexer` | `nzbdav\|<indexer>\|<type>` | The former behavior |

A resolution or release group that the release name does not state is `unknown`. Players cache stream lists, so a change shows after the next list is loaded.

## Native NZB streams (`nzbUrl`)

Some players bring their own Usenet engine and read a release straight from the providers instead of through a play URL — Nuvio's built-in Usenet streaming and Stremio's own NZB support are the two examples. For those, the stream listing can carry Stremio's `nzbUrl` source:

- `play.emit_nzb_url` (default **off**, env `INFINIDYSK__PLAY__EMIT_NZB_URL`) adds a **second entry per candidate** next to the play-URL entry. It is off by default, so nothing changes for existing clients.
- `play.nzb_url_source` picks where `nzbUrl` points. `server` (default) serves the NZB from neodysk itself (`/api/search/<token>/nzb/<nzbToken>.nzb`) — one small request that the app answers from the indexer, and the indexer API key stays in the settings. `indexer` passes the candidate's indexer URL through unchanged: it saves that request, but the player then receives your indexer URL, API key included.

The extra entry carries:

- `name` `[NZB] <indexer> · <resolution> · native` (the play-URL entry's `name` plus ` · native`) and a 📡 `Native NNTP` marker in `description`, so it stays distinguishable from the play-URL entry of the same release
- `nzbUrl`: the NZB to play, as described above
- `fileIdx` and `fileMustInclude`, when the release is preflight-verified and its NZB is cached: the index of the streamed video file and a case-insensitive regex (`/<file>|<release>/i`) that matches it, so the player picks the same file neodysk would have streamed
- no `url`: the entry is a source of its own, and a stream object names exactly one source
- `behaviorHints.bingeGroup` ends in `|native`, and `failoverId`/`extra.failoverId` are `<nzbToken>-native`, so auto-play and grouping keep the two variants apart

**`servers` is deliberately not sent.** That field holds real provider connection strings (`nntps://user:pass@host:563/4`), so emitting it would hand every client — and anything in between, such as a hosted AIOStreams instance — the provider credentials. So the `nzbUrl` variant is for players that **already have their own provider or NNTP settings**, which the two players above do. Those settings can point at neodysk itself: its NNTP listener serves your providers' articles to a client that signs in with a scoped, revocable token ([NNTP access](NNTP-Access)). The addon does not put the listener or a token into its streams; you enter them in the player.

The play-URL entry stays first and unchanged, so a client that ignores `nzbUrl` keeps streaming through neodysk.

## Stable play URLs behind a reverse proxy

Play and stream URLs are built from `network.public_url` when set; when it is empty, the play-scoped `play.base_url` is used instead (env `INFINIDYSK__PLAY__BASE_URL`); when both are empty, the request's own host (or `X-Forwarded-Host`/`X-Forwarded-Proto` behind a proxy) is used. Set one of the two so players keep working play URLs across restarts and proxy changes.

## Playback hardening and session diagnostics

- The play route answers `Range` requests with `206 Partial Content` and an exact `Content-Range` for arbitrary offsets (mobile/TV players seek aggressively), and `416` with `bytes */<size>` past the end. Idle streams are reaped after the configured timeout, so a paused player does not hold a read open forever.
- A click resolves a download that is already finished or still running by its play content group (`{type}:{id}`) as well as by release file name, so a release re-imported under another name still redirects to the file you have instead of starting a second download.
- A **multipart** `Range` header (`bytes=0-99,200-299`) is not supported: the header is ignored and the whole file is served, as v1 did. Players send one range at a time; ask for a single range if a client ever needs more.
- The `Retry-After` of a retryable `503` (5 s) and the 64 KiB head read that turns an unservable release into that `503` are constants. They stay fixed until a player is observed mishandling them; a stuck play is diagnosed from the read trace, not by tuning these.
- Every direct-play response carries a validator: `ETag` from the content hash of the segments the stream reads, `Last-Modified` from the release date when the indexer reports one, and `Content-Disposition: inline` with the release name (an ASCII name plus the UTF-8 one). A player that reconnects or resumes can validate what it holds, and a `HEAD` costs no stream. When an `If-Range` validator no longer matches the release being served — the usual case after a mid-stream failover swap — the `Range` is ignored and the whole file is sent, so a player never gets a slice of a different entity labelled as a continuation.
- Live and recent streaming sessions are inspectable in the UI under **System → Sessions** and via the admin API: `GET /api/v1/sessions` (list, optional `?player=` filter) and `GET /api/v1/sessions/{id}` (per-session detail: delivery, bytes served, position, stalls, seeks, provider-attempt summary when traced). This is the server-side counterpart of Nuvio's player diagnostics overlay.

## Subtitle selection (`subtitles` resource)

The manifest also advertises the Stremio `subtitles` resource: `GET /adapters/addon/{token}/subtitles/{type}/{id}.json` lists the subtitle languages of every library release the content id resolves to — embedded text tracks of its MKV/WebM videos (found by the media analysis) plus sidecar `.srt`/`.ass`/`.ssa`/`.vtt` files in the release. Each entry carries `id`, `lang`, a `label` when the track has a title, and a `url` that streams the subtitle in its original format (`/view/content/…/<stem>.<lang>.srt`, signed with the WebDAV download key) — no video download needed. Like the stream resource, the route 404s for unknown tokens or when the `addon` adapter is disabled, and the installation stays a **custom addon**: the manifest URL is unchanged, it just offers one more resource. A release that is only streamed never reaches the library, so it contributes its sidecar files to the
same list: they are read from the NZB the click already verified (no indexer traffic of its own) and
served by the play route of that release, `/adapters/addon/{token}/play/{nzbToken}/<name>.srt`, through
the same on-demand read as the video. Filler from unanswered articles is refused rather than served, and
a file the release does not carry is a `404`. Serving can be switched off with `library.subtitles` (default on).

## Searchable catalog (search from inside the player)

The manifest also advertises Stremio's `catalog` resource (#318), so a Stremio- or Nuvio-based player can search your indexers directly instead of only resolving ids another addon produced:

```
GET /adapters/addon/<token>/catalog/{movie|series}/neodysk-<token>/search=<query>.json
GET /adapters/addon/<token>/catalog/{movie|series}/neodysk-<token>/search=<query>&skip=<n>.json
```

- **One catalog per profile token** (`neodysk-<token>`), listing `movie` and `series`. The manifest declares both with the optional extras `search` and `skip`, which is what makes the addon appear in the player's search.
- **`search`** runs the profile's indexers with the typed term: `t=movie&q=<query>&cat=2000` for movies, `t=tvsearch&q=<query>&cat=5000` for series. The usual profile settings apply — indexer selection, quality sort, preferred audio, exclude patterns, hit limits and rate limits.
- **`skip`** pages through the results. The list depth is the same shortlist the stream route sees (`search.*`-Settings), so there is no separate paging cursor.
- **A request without `search` returns an empty list.** The catalog has no content of its own; it only answers a search.
- **Each tile is one release**, named after the release, with size, parsed quality, age and indexer as its description, and deduplicated by title so a release every indexer lists shows up once.
- **The meta id carries the query** (`search:<query>`, plus `|1`, `|2`, … to keep the tiles of one search apart; `<query>` is percent-escaped). Clicking a tile therefore lands on `/stream/{type}/search:<query>.json`, which the stream route answers with a free-text search instead of an `imdbid` lookup — no server-side session is needed. For series the player appends the season/episode (`search:<query>:2:7`), which targets the episode query.
- **No preflight on the catalog.** Listing results costs the indexer queries the shortlist needs (one page per indexer, more only until the configured depth is reached) and nothing else; the preflight that marks a release `Verified` starts with the play URL a click produces.

Searching inside a player this way shows release names, not titles: the tiles are the releases neodysk found, so a click is one step away from playback. For titles with seasons and episodes, use the title catalog below.

## Title catalog: movies and series with posters

With a [TMDB key](Search-and-Profiles#find-releases-by-title) set (`search.tmdb_api_key`), the addon offers a second catalog, `neodysk-titles-<token>`, listed before the release catalog. A search shows one tile per movie or series with poster, name and year. A tile carries the `IMDb` id (`tt…`), so the player opens its normal detail page with seasons and episodes from its own metadata addon, and asks neodysk for the streams as usual.

**Players keep the manifest.** After setting or removing the key, reinstall or refresh the addon once.

- The search needs a query; the catalog shows nothing on the player's home page. There is one page of results (up to 20 hits of both types), and a title TMDB knows no `IMDb` id for is left out.
- The names are in the profile's first preferred audio language, when it has one.
- The player loads posters from `image.tmdb.org` itself.
- When TMDB is slow or refuses the key, the list is empty or shorter after at most 5 seconds, and the log names the reason.
- Without a key the manifest and the release catalog are as before.

## Configure page: pick the profile while installing (#316)

Stremio shows a configure step while an addon is installed when its manifest says so, so the profile a new installation searches with is picked in the browser instead of by copying another profile's addon URL. The page is served by the UI at `/adapters/addon/<token>/configure`; its own requests go to two small JSON routes below that path. The token in the URL is the credential, so the page needs no sign-in.

- **The page lists every configured search profile.** The installation's own profile comes first and means "no pick"; every other profile shows the indexers it searches. The page also offers the addon URL for copying.
- **The pick is stored server-side**, one row per addon token (`addon_profile_selections`, migration 0033), so it survives a restart and every client of that installation sees the same profile. `PUT /adapters/addon/<token>/configure/selection` takes `{"token":"<profile token>"}`; an empty body, `{"token":null}` or the installation's own profile removes the pick. `GET /adapters/addon/<token>/configure/profiles` returns `{"selected":null|<token>,"profiles":[{"token","name","indexerNames"}]}`.
- **What the pick changes:** the indexers, quality sort, preferred audio languages and the query fallback of every search that token serves — the Stremio addon, its Newznab adapter and its JSON lookup. The installation's own profile keeps owning its adapter switch (`enabledAdapters`) and stays the owner of every play token, the NZB proxy and the failover order, so existing links keep working.
- **Without a pick** — and when a pick names a profile that was removed since — the installation searches with its own profile. The stale row is deleted at the next start, so an addon never breaks because a profile was deleted.
- **`configurationRequired` is opt-in per profile** (Settings → Extras → Profiles → profile → **Stremio addon** → *Ask for configuration when installing*). Profiles without it install straight from the manifest URL as before; with it, Stremio shows the configure page during the install. `configurable` is always `true`, so the page is reachable from the addon's own settings either way.

## 4. Authentication and troubleshooting

The adapter routes accept a UI session, the admin API key, or a SAB-style `?apikey=` query parameter / `X-Api-Key` header matching `sab.api_key` or `auth.api_key`. The profile token in the URL is the practical protection — treat the manifest URL like a password and do not post it publicly.

- **404 on the manifest**: unknown token, or the `addon` adapter is disabled for that profile (`enabledAdapters`).
- **No streams for an id**: check that the profile's indexers are enabled and return results for the title (see the search on the Search page), and that the id type is one of the supported prefixes.
- **The addon searches the wrong indexers**: the installation has a stored profile pick — open `/adapters/addon/<token>/configure` and choose the profile it should search with (its own profile removes the pick).
- **Empty title catalog**: check the TMDB key and look for `title catalog: TMDB search failed` in the log. A player that does not show the catalog at all still has the old manifest: reinstall the addon.
- **Empty catalog search**: the search runs the profile's indexers, so an empty result means the indexers have nothing under that term (and the search on the Search page is empty too). Check the indexer hit limits and the profile's indexer selection as well.
- **Playback stalls**: watch the read trace on the Overview/System pages; the Watchdog log lists each play attempt and its outcome.