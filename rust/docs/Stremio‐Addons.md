# Stremio addons (Nuvio, Streamio, AiOstreams)

The fork exposes every search profile as a Stremio-compatible addon, so Stremio-based addons such as **Nuvio**, **Streamio** and **AiOstreams** can resolve and play Usenet releases directly from your configured indexers — nothing is downloaded to disk first; the play URL streams the video from your providers on demand.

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

- id `nzbdav.profile.<token>`, resource `stream`, types `movie` and `series`
- id prefixes `tt`, `tmdb`, `tvdb`, `kitsu`, `mal`, `anilist`
- CORS enabled (`Access-Control-Allow-Origin: *`), so browser-based addon UIs can call it

Relevant routes behind it:

| Route | Purpose |
|---|---|
| `GET /adapters/addon/<token>/manifest.json` | Addon manifest |
| `GET /adapters/addon/<token>/stream/{type}/{id}.json` | Stream list for a movie/series id |
| `GET /adapters/addon/<token>/play/<nzbToken>.mkv` | Plays the chosen release as an on-demand stream |

A parallel Newznab adapter for Prowlarr & friends lives at `/adapters/newznab/<token>/api`.

## 3. Connect the addon

Add the manifest URL as a **custom addon** in the respective addon:

- **AiOstreams**: add a custom addon with the manifest URL above.
- **Nuvio** / **Streamio**: in the addon's settings, add the manifest URL as a custom addon / custom source.
- **Plain Stremio**: add the manifest URL directly as an addon URL.

Once added, searching a movie or series in the addon returns neodysk streams; clicking one starts playback immediately via the play URL (`play.stream-mode` defaults to `direct`, which streams the winning release straight from Usenet instead of queueing it first).

## 3a. What a stream entry carries (AIOStreams / Nuvio labels)

Each stream in `stream/{type}/{id}.json` is shaped for AIOStreams' usenet/NzbDAV-style entries, so clients can show meaningful labels and sort/filter like they do for debrid streams:

- `name` (`[NZB] <indexer>`), `title`/`description`: release name, size, parsed quality (e.g. `1080p WEB-DL`), age, indexer, and `Ready`/`Verified` markers plus language flags
- `url`: the absolute play URL (`…/adapters/addon/<token>/play/<nzbToken>.mkv`)
- `fileIdx`: index of the streamed video file inside the NZB (present when the NZB is in the preflight cache, i.e. the release was preflight-verified)
- `behaviorHints`: `filename`, `videoSize`, `bingeGroup` (`nzbdav|<indexer>|<type>`), `notWebReady`
- `meta`: `indexer`, `inLibrary`, `availability` (`available` when preflight-verified), `par2` (whether the NZB carries PAR2 recovery blocks), `languages`, `subtitleLanguages`
- `failoverId` / `extra.failoverId`: the play token, so AIOStreams can group failover entries

The same `availability` marker appears on search results (`/api/search-indexers`). Availability is derived from the preflight verifier's cache plus the NZB itself — no per-request provider probing at stream-list time.

The installation stays a **custom addon**: nothing about how AIOStreams, Nuvio or Stremio install the manifest URL changes; the entries above are what AIOStreams sees and labels.

## 3b. Stable play URLs behind a reverse proxy

Play and stream URLs are built from `network.public_url` when set; when it is empty, the play-scoped `play.base-url` is used instead (env `INFINIDYSK__PLAY__BASE_URL`); when both are empty, the request's own host (or `X-Forwarded-Host`/`X-Forwarded-Proto` behind a proxy) is used. Set one of the two so players keep working play URLs across restarts and proxy changes.

## 3c. Playback hardening and session diagnostics

- The play route answers `Range` requests with `206 Partial Content` and an exact `Content-Range` for arbitrary offsets (mobile/TV players seek aggressively), and `416` with `bytes */<size>` past the end. Idle streams are reaped after the configured timeout, so a paused player does not hold a read open forever.
- A click resolves a download that is already finished or still running by its play content group (`{type}:{id}`) as well as by release file name, so a release re-imported under another name still redirects to the file you have instead of starting a second download.
- A **multipart** `Range` header (`bytes=0-99,200-299`) is not supported: the header is ignored and the whole file is served, as v1 did. Players send one range at a time; ask for a single range if a client ever needs more.
- The `Retry-After` of a retryable `503` (5 s) and the 64 KiB head read that turns an unservable release into that `503` are constants. They stay fixed until a player is observed mishandling them; a stuck play is diagnosed from the read trace, not by tuning these.
- Every direct-play response carries a validator: `ETag` from the content hash of the segments the stream reads, `Last-Modified` from the release date when the indexer reports one, and `Content-Disposition: inline` with the release name (an ASCII name plus the UTF-8 one). A player that reconnects or resumes can validate what it holds, and a `HEAD` costs no stream. When an `If-Range` validator no longer matches the release being served — the usual case after a mid-stream failover swap — the `Range` is ignored and the whole file is sent, so a player never gets a slice of a different entity labelled as a continuation.
- Live and recent streaming sessions are inspectable in the UI under **System → Sessions** and via the admin API: `GET /api/v1/sessions` (list, optional `?player=` filter) and `GET /api/v1/sessions/{id}` (per-session detail: delivery, bytes served, position, stalls, seeks, provider-attempt summary when traced). This is the server-side counterpart of Nuvio's player diagnostics overlay.

## 3d. Subtitle selection (`subtitles` resource)

The manifest also advertises the Stremio `subtitles` resource: `GET /adapters/addon/{token}/subtitles/{type}/{id}.json` lists the subtitle languages of every library release the content id resolves to — embedded text tracks of its MKV/WebM videos (found by the media analysis) plus sidecar `.srt`/`.ass`/`.ssa`/`.vtt` files in the release. Each entry carries `id`, `lang`, a `label` when the track has a title, and a `url` that streams the subtitle in its original format (`/view/content/…/<stem>.<lang>.srt`, signed with the WebDAV download key) — no video download needed. Like the stream resource, the route 404s for unknown tokens or when the `addon` adapter is disabled, and the installation stays a **custom addon**: the manifest URL is unchanged, it just offers one more resource. Serving can be switched off with `library.subtitles` (default on).

## 4. Authentication and troubleshooting

The adapter routes accept a UI session, the admin API key, or a SAB-style `?apikey=` query parameter / `X-Api-Key` header matching `sab.api_key` or `auth.api_key`. The profile token in the URL is the practical protection — treat the manifest URL like a password and do not post it publicly.

- **404 on the manifest**: unknown token, or the `addon` adapter is disabled for that profile (`enabledAdapters`).
- **No streams for an id**: check that the profile's indexers are enabled and return results for the title (see the search on the Search page), and that the id type is one of the supported prefixes.
- **Playback stalls**: watch the read trace on the Overview/System pages; the Watchdog log lists each play attempt and its outcome.