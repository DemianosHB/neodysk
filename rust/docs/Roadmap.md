# Roadmap

Community feature research (December 2026): we analyzed the fork and upstream issue trackers, the Stremio/Nuvio/AIOStreams ecosystem (addon protocol, AIOStreams, nuvio-usenet-engine, NuvioTVOS) and the Arr/media-server community (Reddit, seedbox guides, upstream votes) for feature wishes that were not tracked anywhere yet. The result is filed as issues and prioritized by impact vs. effort below. The issue tracker stays the source of truth — this page is the overview.

## Stremio / Nuvio / AIOStreams focus

| # | Feature | Issue | Impact (1-5) | Effort (1-5) |
|---|---|---|---|---|
| 1 | Stream metadata + availability badge (debrid-like stream labels in AIOStreams/Nuvio) | [neodysk#314](https://github.com/DemianosHB/neodysk/issues/314) | 5 | 3 |
| 2 | Mobile/Android TV playback hardening (Range/206, idle timeout, play.base_url, per-session diagnostics) | [neodysk#193](https://github.com/DemianosHB/neodysk/issues/193) (existing) | 5 | 4 |
| 3 | nzbUrl dual-mode streams for clients with a native NNTP engine | [neodysk#315](https://github.com/DemianosHB/neodysk/issues/315) | 4 | 4 — the `nzbUrl` variant ships (`play.emit-nzb-url`); `servers` needs an NNTP relay here, because a scoped token cannot be resolved by the player |
| 4 | Searchable catalog in the addon manifest (search from inside the player) | [neodysk#318](https://github.com/DemianosHB/neodysk/issues/318) | 4 | 3 — done: the `catalog` resource (`neodysk-<token>`, extras `search`/`skip`) hands out metas whose `search:<query>` ids the stream route resolves |
| 5 | `/configure` page + `configurationRequired` in the addon install flow | [neodysk#316](https://github.com/DemianosHB/neodysk/issues/316) | 3 | 1 — quick win |
| 6 | Stremio `subtitles` resource from embedded/sidecar subs | [neodysk#317](https://github.com/DemianosHB/neodysk/issues/317) | 3 | 3 — depends on [neodysk#192](https://github.com/DemianosHB/neodysk/issues/192) |

## Arr apps + media server focus (Sonarr/Radarr + Plex/Jellyfin/Emby)

| # | Feature | Issue | Impact (1-5) | Effort (1-5) |
|---|---|---|---|---|
| 1 | Health page: bulk actions, remove action, paging beyond 50 entries | [neodysk#323](https://github.com/DemianosHB/neodysk/issues/323) | 4 | 2 — quick win |
| 2 | NZB-fetch allowlist manageable in the UI + auto-allow configured indexer hosts | [neodysk#322](https://github.com/DemianosHB/neodysk/issues/322) | 4 | 2 — quick win |
| 3 | STRM media-info prefetch (ffprobe) on import — Jellyfin/Emby show real duration/codecs | [neodysk#321](https://github.com/DemianosHB/neodysk/issues/321) | 5 | 3 — done: `imports.strm_probe` analyzes each STRM import and writes a Kodi `.nfo` beside it; Jellyfin/Emby probe a `.strm` themselves on first playback and take nothing from that file |
| 4 | NZB inspect/preview (files, sizes, archives, availability) without importing | [neodysk#320](https://github.com/DemianosHB/neodysk/issues/320) | 4 | 3 — done: `POST /api/v1/nzb/preview` reads what an import would publish, from an uploaded NZB or an indexer URL, and samples article availability only when the request asks (`?probe=1`); the queue's upload area and the search results open it as an overlay |
| 5 | Reference integrity: detect and safely repair stale symlink/STRM targets | [neodysk#324](https://github.com/DemianosHB/neodysk/issues/324) | 4 | 3 |
| 6 | Option to remove Arr queue entries that cannot be imported automatically | [neodysk#325](https://github.com/DemianosHB/neodysk/issues/325) | 3 | 2 — done: `arr.remove_unimportable` (default off) clears them with the rest of queue clearing and removes only, and the Queue page's **Remove unimportable** button does the same per Arr whether the setting is on or not |

## Lower-priority / verify candidates

| Feature | Issue | Notes |
|---|---|---|
| Authoritative playback sessions in "Right now" (Plex, Emby, Jellyfin, addon player) | not filed yet | Verified on 2026-12-08 and **not** inherited ([neodysk#329](https://github.com/DemianosHB/neodysk/issues/329), closed): upstream [infinidysk#1488](https://github.com/infinidysk/infinidysk/pull/1488) was closed unmerged and is a reference spec only, and the 2.x base (upstream `89db517`) carries no such code. Upstream closed [infinidysk#1327](https://github.com/infinidysk/infinidysk/issues/1327) and [#758](https://github.com/infinidysk/infinidysk/issues/758) on the `pid:host` process-visibility approach this fork shares, which names the program reading but not the viewer. The gap: playing/paused from a playback authority, sessions keyed by media-server instance and native session id, and a viewer position that is not the source read offset |
| Season-pack per-episode STRM/symlink derivation outside Watchtower | [neodysk#326](https://github.com/DemianosHB/neodysk/issues/326) | upstream [infinidysk#88](https://github.com/infinidysk/infinidysk/issues/88) closed as not planned; see [nzbdav#149](https://github.com/nzbdav-dev/nzbdav/issues/149) — done: `imports.season_pack_split` names each episode `<series>/Season NN/<series> SxxEyy` in the STRM folder and in the `/completed-symlinks` mirror; releases of one episode are unchanged |
| Best-practice settings analyzer ("doctor"), strictly opt-in | [neodysk#328](https://github.com/DemianosHB/neodysk/issues/328) | upstream [infinidysk#514](https://github.com/infinidysk/infinidysk/issues/514) was a planning placeholder |
| FUSE read-only mount + visible write-reject logging | [neodysk#327](https://github.com/DemianosHB/neodysk/issues/327) | `webdav.enforce-readonly` (default on) already covers WebDAV in 2.x |

## Suggested order

Quick wins first: [#316](https://github.com/DemianosHB/neodysk/issues/316) → [#323](https://github.com/DemianosHB/neodysk/issues/323) → [#322](https://github.com/DemianosHB/neodysk/issues/322), then the big levers [#321](https://github.com/DemianosHB/neodysk/issues/321) → [#314](https://github.com/DemianosHB/neodysk/issues/314) → [#193](https://github.com/DemianosHB/neodysk/issues/193) → [#320](https://github.com/DemianosHB/neodysk/issues/320) → [#324](https://github.com/DemianosHB/neodysk/issues/324) → [#318](https://github.com/DemianosHB/neodysk/issues/318) → [#325](https://github.com/DemianosHB/neodysk/issues/325), then [#315](https://github.com/DemianosHB/neodysk/issues/315) after its security design and [#317](https://github.com/DemianosHB/neodysk/issues/317) after [#192](https://github.com/DemianosHB/neodysk/issues/192). [#326](https://github.com/DemianosHB/neodysk/issues/326), [#328](https://github.com/DemianosHB/neodysk/issues/328) and [#327](https://github.com/DemianosHB/neodysk/issues/327) as capacity allows.

Sources: fork + upstream issue trackers, Stremio addon protocol docs, AIOStreams/Nuvio/NuvioTVOS repos and docs, Reddit (r/selfhosted, r/StremioAddons, r/Nuvio), seedbox guides. Upstream vote counts are community signals, not commitments.
