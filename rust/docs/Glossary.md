# Glossary

Plain-language definitions of the terms used across this wiki and the neodysk UI.

| Term | Meaning |
|---|---|
| **Usenet** | A worldwide distributed discussion/download system. Media files are posted there as thousands of small "articles". |
| **Provider** | A company that gives you access to Usenet (host + login). neodysk streams from your provider accounts. You can configure several; they are tried in priority order. |
| **Backbone** | The upstream Usenet network a provider resells. Providers on the same backbone share content, so neodysk treats them as one group. |
| **NZB** | A small text file that acts like a table of contents for a Usenet post: it lists which articles make up the release. |
| **Indexer** | A search engine for Usenet (Newznab protocol) that tells you which NZB matches a movie/series. neodysk can search them (Settings → Extras → Indexers) and sync them from Prowlarr. |
| **Prowlarr** | An app that manages indexers and syncs them into other apps — including neodysk. |
| **Arr apps** | Sonarr (series), Radarr (movies), Lidarr (music), and similar. They find releases and hand the NZB to a download client — here, neodysk. |
| **SABnzbd API** | The interface download clients use. neodysk speaks it, so every Arr app can use neodysk as a plain "SABnzbd" download client — no plugin needed. |
| **FUSE mount** | A virtual folder on the host (`/mnt/infinidysk`). Your media server reads it like a normal directory while neodysk streams the content behind the scenes. |
| **WebDAV** | A file-share-over-HTTP protocol on port 3000. Use it for players on other machines that cannot see the FUSE mount. |
| **STRM file** | A tiny text file containing a link to the media instead of the media itself (used for Emby, Jellyfin, Kodi). |
| **Symlink** | A file-system pointer to the media inside the mount (used for Plex and apps on the mount host). |
| **PAR2** | Repair data posted alongside a release. neodysk can use it to fix damaged segments while streaming or via health checks. |
| **Preflight** | A fork feature that verifies search candidates in the background by probing sample articles, so dead releases are skipped before playback. |
| **yEnc** | The encoding used for most Usenet articles; neodysk decodes it on the fly. |
| **Health check** | A periodic verification that a library file's articles are still available and intact; broken files get repaired or replaced. It covers library files only: a direct-play stream is never imported, so the Health page reports its reads separately ([Direct play and failover](Direct-play-and-failover) → Health and visibility). |
| **Watchtower** | The fork's automatic grabber: a wanted list of movies and series, fed by list sources, that searches, verifies and grabs the best release for each item. |
| **Watchtower words** | The pages use plain words for the stored terms: *Not ready yet* is `scouting`, *Using episodes* is `parked` (no season release worked), *Shows* are `expander` rows, *Releases kept per title* is the `shortlist`, a source's *Limit* is its `cap`, *Searches per day* is the resolve budget, and *recheck* is keep-fresh. |
| **Watchdog** | The log of every play attempt and its outcome (Watchdog page); the server-side counterpart of a player's diagnostics. |
| **Warden** | The fork's dead-release list: releases known to be incomplete are hidden from search results. Can be shared from remote sources. |
| **Search profile** | Your personal rule set for search: preferred quality, languages, things to exclude. Each profile can also be exposed as a Stremio addon. |
| **Stremio addon** | A plugin for Stremio-based apps (Nuvio, Streamio, AIOStreams) that lists streams; neodysk can act as one and play results directly from Usenet. |
| **Stall failover** | When a direct play stalls, the stream swaps to the next candidate of the content group mid-play — one hop per stall. |
| **Geometry healing** | When an NZB's segment sizes are wrong, a provider quorum measures the actual posting layout and caches it per file, so playback starts with the first byte immediately. |
| **Support pack** | A redacted diagnostic bundle from the System page, attached to bug reports. |
| **Read trace** | A detailed log of a single playback read, showing where a stream stalled (System page → **Read traces**). Each read names the app that read it with its full process name — the kernel cuts process names at 15 bytes, and neodysk recovers the full name from the program's `argv[0]` when the name may be cut (#1039). |

See also [What is neodysk?](What-is-neodysk) for the big picture.
