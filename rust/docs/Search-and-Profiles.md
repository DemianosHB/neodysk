# Search and profiles

How the fork's search works: **indexers** find releases, **search profiles** decide what is good, and everything else — the Search page, the Stremio addon, the Newznab adapter, Watchtower — resolves through a profile.

## Indexers

An indexer is a search engine for Usenet (Newznab protocol). Manage them under **Settings → Extras → Indexers**: **Add indexer** and the pencil on a row open one editor with the name, URL, API key and, under **Advanced settings**, limits, timeouts, user agents and proxy. **Test connection** says whether the indexer is reachable and accepts the key; saving a new or changed connection runs the same test and offers **Save anyway** if it fails. Renaming an indexer also renames it in every profile. An indexer that Prowlarr manages opens read-only, because the next sync would overwrite changes. The `skipTlsVerification` flag exists for self-signed indexers on a trusted LAN and is a documented accepted risk (see [Security and responsible use](Security-and-Responsible-Use)).

**Prowlarr** can manage them for you: under **Settings → Extras → Prowlarr**, neodysk pulls indexers and profiles from a Prowlarr instance (`/api/prowlarr-sync`, also triggered from the UI). The hosts of every enabled indexer are always allowed for NZB fetches (see [Configuration](Configuration) → NZB fetch allowlist).

How the indexers are doing shows on the **Overview**: *Downloads by indexer* covers the last 30 days: direct plays, and completed and failed downloads with the success rate, bytes and average time. *Indexer API usage* counts searches and downloads against each indexer's limits and names the next reset.

- **Direct** counts the direct plays: plays that were streamed straight from Usenet (`play.stream_mode=direct`), once per click. Nothing is downloaded for them, so the other columns leave them out. The count comes from the play watchdog log: clearing that log also resets this column.
- **Downloads** in *Indexer API usage* counts every NZB the indexer sent to neodysk: for a play, Watchtower, preflight, a queued URL, and the NZB links that neodysk hands to other apps (the Newznab adapter and the `nzbUrl` streams). An NZB that comes from neodysk's own cache does not count again. With `play.nzb_url_source=indexer` the player loads the NZB from the indexer itself, so neodysk cannot count it.

### Easynews (experimental)

An entry with an **Easynews login** is an Easynews account instead of a Newznab indexer: URL `https://members.easynews.com`, the account password in the field below it. It is searched, limited and picked into profiles like an indexer, and a result's NZB goes through the same import, preflight, play and failover.

It is experimental: the protocol was read from a public client and tested against a stub only, and the terms of Easynews were not checked. Know what it does differently:

- Easynews knows no IMDb or TVDB ids, so neodysk searches by title and needs the external-ID resolvers for a request by id. Its hits are always checked against that title, as with strict matching.
- Only one page of up to 250 videos is read per query. Password-protected, flagged, sample and very small files are left out.
- A result has no details page, so it is never reported to AvailNZB.

## Search profiles

A **search profile** is your rule set for search: which indexers to ask, and what quality and languages to prefer. Manage profiles under **Settings → Extras → Profiles**. Each profile has:

- a **name** and an automatically generated **token** — the token is the secret in the addon and adapter URLs, so keep it private ([Accounts and access](Accounts-and-Access))
- the **indexers** to search (leave all unchecked to use every enabled indexer)
- **quality sort** and **preferred audio languages**
- **release rules**: what to require, prefer and leave out ([below](#release-rules))
- **query fallbacks** and **external-ID resolvers** — content ids with the prefixes `tt` (IMDb), `tmdb`, `tvdb`, `kitsu`, `mal` and `anilist` resolve to a searchable title
- **adapters**: `enabledAdapters` empty/null enables both the Stremio `addon` and the `newznab` adapter; restrict to one with `["addon"]` or `["newznab"]`

Three more rules are not part of a profile and apply to every profile: **exclude patterns** (`search.exclude_patterns`) are global, while **strict matching** and the **hit and rate limits** are set per indexer.

The same profile serves the **Search page**, the **Stremio addon** ([Stremio addons](Stremio-Addons)), the **Newznab adapter** for Prowlarr, and **Watchtower** ([Watchtower, Warden and Preflight](Watchtower-Warden-and-Preflight)).

### Episodes

For a series, neodysk reads the episode from each release name: `S01E02`, `1x02`, ranges, season packs, absolute numbers (`- 05`, `- 05v2`, `- 01-12`, counted as the episode number in season 1) and air dates. A release that names another episode or season is not listed.

When a profile's series fallback is on and an episode search returns too few results, neodysk also searches for the season alone and takes that season's packs and the wanted episode from it. Playing an episode from a pack streams that episode.

neodysk reads the show's type and episode list from TVmaze (unless **external ID resolvers** are off). For anime, the absolute number is then counted over all seasons, and the fallback also searches for the title with that number. For talk shows, news, sports, variety, reality and game shows, it also searches by the air date.

The fallback also asks under up to two other titles of the movie or series: Kitsu's for a `kitsu:` id, Wikidata's in the profile's preferred audio languages, and TVmaze's alternative titles. Strict matching accepts releases under these titles. One search runs at most six fallback queries.

### Release rules

Release rules narrow and order what a profile lists. A new profile has none and lists whatever the indexers return. neodysk reads the values from the release name, the way the quality sort does, so a name that states nothing counts as that: no resolution is **Not stated**, and no dynamic range tag is SDR.

- **Resolution, source, dynamic range, video codec, audio format:** each value is **Any**, **Prefer**, **Require** or **Exclude**. With one or more values on **Require**, a release must have one of them. A release with an excluded value is left out.
- **Release groups:** the same three lists, compared without case. The group is the name's `-GROUP` ending or `[GROUP]` start.
- **Size:** a smallest and largest size in MB (1 MB = 1,000,000 bytes), separately for movies and episodes. Season packs have no size limit, and neither has a release whose indexer reports no size.
- **Most per resolution:** how many releases of each resolution are listed.
- **Name patterns:** your own regular expressions, each with a name and a score ([below](#name-patterns-and-scores)).
- **Sort order:** resolution, source, dynamic range, codec, audio format, release group (your preferred groups, in the order you listed them), size, download count, age or pattern score, in the order you add them; the best value comes first. Preferred audio languages rank first, then releases that match more **Prefer** values, then the sort order, then the quality sort.

The rules also decide which releases a [fallback query](#search-profiles) counts, and in which order playback tries other releases when one fails. On the Search page, releases a profile leaves out are listed under the results with the reason. Because a search result is cached for a few minutes, a changed rule can take that long to show in the addon.

#### Name patterns and scores

A profile can hold up to 100 patterns. A release whose name matches a pattern gets its score (-10000 to 10000), the scores of all matching patterns add up, and with a **Minimum score** releases below it are left out. Without a **Pattern score** step in the sort order, the score ranks right after the **Prefer** values.

Patterns are regular expressions in the [syntax of the Rust `regex` crate](https://docs.rs/regex/latest/regex/#syntax): case does not matter, underscores in the name read as dots, and look-around (`(?=…)`, `(?!…)`) and back-references are not supported, which is checked when you save. A pattern is at most 500 characters. The Search page shows each release's score and the patterns that matched.

#### Sharing rules

In a profile's editor, **Export rules** saves its release rules as a JSON file and **Copy rules** puts the same text on the clipboard. The document holds the rules and the profile's name, never its token, its indexers or other settings. **Import rules** takes a pasted text or a file, lists what it would change, and fills the editor when you take it over; nothing is stored until you save the profile. A document with fields neodysk does not know, or from a newer version, is refused with a message. Nothing is fetched from an address.

Read a document's patterns before you save it: they are someone else's rules for what your searches leave out.

### Stream labels

A profile's editor can replace the name and the description of the streams in the Stremio addon with templates of your own; an empty template keeps the built-in text. A template is text with placeholders: `{indexer}`, `{resolution}`, `{quality}`, `{size}`, `{age}`, `{group}`, `{hdr}`, `{codec}`, `{audio}`, `{languages}`, `{state}` (ready, verified), `{score}` (pattern score) and `{release}`. There are no conditions: a line whose placeholders are all empty is left out, and a template that renders nothing falls back to the built-in text. Other placeholders are refused when you save. A name is at most 200 characters, a description 2000.

Players such as AIOStreams read the resolution from the name, so keep `{resolution}` in it. A description of your own replaces the built-in one completely, including the line about what the analysis of a library file found; the native NNTP entry still gets its marker. The editor shows a preview with an invented release.

## The same release on several indexers

A release that several indexers list is shown once (`search.mergeIdenticalReleases`, **Settings → Search → Merge identical releases**, on by default). Two hits are the same release when their names match apart from case and separators and their sizes are within 5 %. When both the poster and the posting time differ, they are two posts and stay apart.

- The other indexers' NZBs are **copies** of the listed one. Playback tries them first: when the listed NZB cannot be fetched, a copy plays instead of another release. A copy that names the same articles as an NZB no provider could serve is not checked again.
- The listed one is a verified copy, else one of an indexer with downloads left, else the first in the profile's order.
- **Most per resolution** and the fallback's minimum count releases, not NZBs.
- The stream entry and the Search page say how many indexers list the release.
- The Newznab adapter still returns every NZB, because an Arr chooses between indexers itself.

## Find releases by title

On the Search page, switch to **Titles**, type the name of a movie or series and pick it from the list. For a series, choose the season and episode; leave the episode empty for season packs. neodysk then lists the releases the selected profile's Stremio addon would list for that title, in the same order, and you can preview or queue them.

With the key set, the Stremio addon offers the same title search inside the player ([title catalog](Stremio-Addons#title-catalog-movies-and-series-with-posters)).

It needs your own TMDB key: create a free account at [themoviedb.org](https://www.themoviedb.org/), copy the API key or read access token from the account's API settings, and enter it under **Settings → Extras → Search → TMDB key**. See [what is sent to TMDB](Security-and-Responsible-Use#title-search-and-tmdb). Without a key, or when TMDB is down, the release search works as before.

For tests or a self-run mirror, the boot variables `INFINIDYSK_TMDB_URL` and `INFINIDYSK_TMDB_IMAGE_URL` replace the TMDB API and image base URLs. They keep the configured TMDB key and are process variables, not saved settings; set both to the mirror's API and image prefixes and restart neodysk.

## Shared availability data

Optional, off by default, and **experimental**: it was written against the service's [API description](https://snzb.stream/docs/) and tested against a stub, not against the live service.

[AvailNZB](https://snzb.stream) collects from its users which releases are complete on which backbone. **Settings → Extras → Search** has a switch for each direction:

Both directions need your own key for the service (`search.availability_api_key`), which its documentation page creates. **Create a key** under the key field asks the service for one and saves it at once, so it survives restarts and is in your backups; neodysk never replaces a key that is set.

- **Read** (`search.availability_read`): a release the service lists as incomplete on every backbone of your providers moves to the end of the stream list, and a confirmed one moves ahead of others of the same resolution. Nothing is hidden, and the usual local checks still decide before playback. The lookup runs next to the search and is never waited for, so it counts from the next list on.
- **Report** (`search.availability_report`): a release the pre-play check finds missing on every provider is reported as dead, and one that a direct-play stream has delivered for a while is reported as complete. Queue-mode playback reports only dead releases.

What leaves your server is listed under [security and responsible use](Security-and-Responsible-Use#shared-availability-data).

## Watchlists

A [watchlist](Watchlists) (Trakt, MDBList or Plex) searches every new title on it with one of your search profiles, so the profile's indexers, filters and quality rules decide which release is found. By default the best candidates are only checked ([preflight](Watchtower-Warden-and-Preflight)), so the addon shows the title as ready; the queue action is an explicit choice.

## Searching without an Arr app

Open the **Search** page, search a title, pick a profile if you want its indexers, exclusions and order, and send a result to the queue — it imports into the library like an Arr download would ([Everyday usage](Everyday-Usage)). This needs at least one indexer ([Prerequisites](Prerequisites)). Without a profile every enabled indexer is asked. The page sorts and filters the loaded results, keeps that in its address, and points out a release that is already in the queue or the history.
