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
| **yEnc** | The encoding used for most Usenet articles; neodysk decodes it on the fly. |
| **Health check** | A periodic verification that a library file's articles are still available and intact; broken files get repaired or replaced. |
| **Watchtower** | Watches your library for better releases (e.g. higher quality) and grabs them automatically. |
| **Search profile** | Your personal rule set for search: preferred quality, languages, things to exclude. Each profile can also be exposed as a Stremio addon. |
| **Stremio addon** | A plugin for Stremio-based apps (Nuvio, Streamio, AiOstreams) that lists streams; neodysk can act as one and play results directly from Usenet. |
| **Support pack** | A redacted diagnostic bundle from the System page, attached to bug reports. |
| **Read trace** | A detailed log of a single playback read, showing where a stream stalled (Traces page). |

See also [What is neodysk?](What-is-neodysk) for the big picture.
