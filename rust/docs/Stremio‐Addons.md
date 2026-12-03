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

## 4. Authentication and troubleshooting

The adapter routes accept a UI session, the admin API key, or a SAB-style `?apikey=` query parameter / `X-Api-Key` header matching `sab.api_key` or `auth.api_key`. The profile token in the URL is the practical protection — treat the manifest URL like a password and do not post it publicly.

- **404 on the manifest**: unknown token, or the `addon` adapter is disabled for that profile (`enabledAdapters`).
- **No streams for an id**: check that the profile's indexers are enabled and return results for the title (see the search on the Search page), and that the id type is one of the supported prefixes.
- **Playback stalls**: watch the read trace on the Overview/System pages; the Watchdog log lists each play attempt and its outcome.