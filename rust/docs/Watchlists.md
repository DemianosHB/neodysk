# Watchlists

A watchlist watches a list you keep elsewhere, a **Trakt** watchlist or custom list, the **Simkl** plan-to-watch list, an **AniList** planning list, an **MDBList** list, the **Plex** watchlist of your account or the approved requests of **Overseerr or Jellyseerr**, and looks for every new title on it. You add a film or show to the list, or request it, in the service you already use; neodysk finds a release for it, so it is ready to stream when you press play. Nothing needs an Arr app.

Watchlists are off until you add one.

## What happens to a title

Each run reads the list, notes which titles are new, and handles up to **Titles per run** of them (default 20, oldest first). With the default action, **Prepare (preflight)**, neodysk searches with the watchlist's [search profile](Search-and-Profiles) and starts the [preflight](Watchtower-Warden-and-Preflight) check of the best candidates, so the addon shows the title as ready. Nothing is downloaded or queued. **Queue into the library** is the explicit alternative: it queues the best release into the category you pick, like the Search page does.

- **Films** are searched by their IMDb id (or TMDb id when the list has none).
- **Shows:** preparing checks the first episode (S01E01). Queuing looks for a season 1 pack first (by IMDb, TVDB or TMDb id) and falls back to the first episode. Watch history is not used. A [request](#overseerr--jellyseerr) for a later season uses that season instead.
- **Titles on the list when it is first read** are skipped by default, so connecting a list with a long history does not queue a library. Turn on **Also handle the titles already on the list** to work through them, a few per run.
- A title nothing was found for is tried again after a day and after two more days, then given up. A title that failed for another reason is retried after an hour, up to five times. **Try again** on the Watchlists page puts one back.
- A title is handled once. Removing it from the list and adding it again does not repeat it while neodysk still remembers it; it forgets titles the list has not shown for 30 days.

Preparing needs **preflight** turned on (`preflight.mode` is `off` by default). The [recommendations](Settings-Reference#preflight) page warns when a watchlist prepares titles and preflight is off.

## Trakt

Every person registers their own Trakt app, so neodysk ships no shared secret:

1. Sign in at trakt.tv and open **Settings → Your API Apps → New Application**.
2. Give it a name and the redirect URI `urn:ietf:wg:oauth:2.0:oob`.
3. In neodysk, **Watchlists → Add watchlist → Trakt**, paste the client id and the client secret.
4. Press **Connect**, open the link shown, sign in at Trakt and type the code. The window closes by itself when Trakt approves.

The login is stored in neodysk's database and refreshed before it expires; **Disconnect** removes it. Leave **List** empty for your watchlist, or give the slug of one of your own lists.

## Simkl

Register your own app at simkl.com (**Settings → Developer**) for **AUTH V2**; only its client id is needed.

1. **Watchlists → Add watchlist → Simkl**, paste the client id.
2. Press **Connect**, open the link shown and approve the code at Simkl.

The **Plan to Watch** list is read: movies, shows and anime. neodysk asks for read access only. Each run first asks Simkl when the account last changed and reads the list again only after a change. An anime is searched by its AniList id, so each season is found by itself; a series Simkl has no AniList id for is left out.

## AniList

**Watchlists → Add watchlist → AniList**, enter the **user name**. The user's **Planning** anime list is read; it has to be public, and there is nothing to connect. Entries are searched by their AniList id, which neodysk maps to the show or film with its external ID resolvers (they have to be on); an entry without a mapping ends up as not found.

Both are tested against local fakes only, following the services' published API documentation.

## MDBList

Copy your API key from your MDBList account page and give the list as `user/name` (or its id). MDBList needs no connect step.

## Plex

Add a watchlist of kind **Plex**, press **Connect**, open `plex.tv/link`, sign in and type the code shown. Nothing has to be registered: Plex gives neodysk a login for your account, which is kept in the database and used until Plex refuses it (then **Connect** again). The Plex watchlist is always the whole account watchlist; the **List** field is not used.

> **Not yet verified against a real Plex account.** Plex's account API is only partly documented, so the PIN login at plex.tv, the watchlist address on its discover service and the field names were written from memory and are tested against a local fake only. If connecting or reading fails against your account, please open an issue with what the **Watchlists** page shows.

## Overseerr / Jellyseerr

A watchlist of kind **Overseerr / Jellyseerr** reads the **approved requests** of one Overseerr, Jellyseerr or Seerr instance (they share one API). It is the request flow of an Arr setup for [streaming-only](Streaming-Only) installs: a request approved there is searched and prepared or queued here.

1. In Overseerr or Jellyseerr, copy the API key from **Settings → General**.
2. In neodysk, **Watchlists → Add watchlist → Overseerr / Jellyseerr**: enter its address as neodysk reaches it (for example `http://overseerr:5055`) and the API key. **Test connection** reads one page of approved requests and tells you how many it found, or why it could not (a wrong address, a refused key). It is also on a saved Overseerr / Jellyseerr watchlist, which uses the stored key.
3. Optional, so a request is handled within seconds instead of at the next run: the watchlist shows a **Webhook URL** and a token. In Overseerr or Jellyseerr open **Settings → Notifications → Webhook**, paste the URL as **Webhook URL** and the token as **Authorization Header** (bare or as `Bearer <token>`), and turn on **Request Approved** and **Request Automatically Approved**. Keep the default JSON payload or change it; neodysk does not read it. **New token** makes a new one; paste it again afterwards.

What it does:

- Each run reads the newest 500 approved requests. A movie request is one title. A series request is one title **per requested season**: queuing looks for that season's pack, preparing checks its first episode.
- Each request is remembered by its request id, so a second request for another season of the same show is handled too.
- Requests whose title the media server already has are skipped; the search profile decides the quality of a normal request. **4K requests** are skipped too, unless the watchlist has a **Search profile for 4K requests**: then they are read and searched with that profile, and a 4K request counts as available when Overseerr reports its 4K copy (`status4k`) as available. Pick a profile that looks for 4K releases; the Recommendations page warns when it is the same as the normal one. A 4K request is its own title with its own request id, so it never collides with the normal request for the same movie.
- The webhook only wakes the watchlist. The run reads the requests from the API, so a lost delivery is caught by the next run and a changed payload template does nothing. A delivery while the service is rate limiting waits for the pause to end. Seerr's **Test** button is answered without a run.
- **Profiles per user.** One watchlist can search the requests of different people with different profiles, for example another language or quality. **Profiles per user** on the watchlist (also in the add dialog) loads the users of the instance (`GET /api/v1/user`) so you pick them by name, and sets a profile for each; a user left on **Default profile**, and any user who is not listed, uses the watchlist's own profile. A **4K request** always uses the 4K profile, whoever asked. A mapped profile must exist; the Recommendations page warns when one is gone. Listing the users needs an API key that may manage users.
- **Status back to Overseerr.** When a request is **queued** (action *Queue*), neodysk tells Overseerr or Jellyseerr with `POST /api/v1/media/{id}/processing`, so the request shows as processing. A 4K request is reported as 4K. A title that was only **prepared** is never reported, and a failed report is logged and does not change the title; it is tried again on the next run for as long as the title is still queued. Marking a request **available** is left to Overseerr's or Jellyseerr's own media-server sync (Plex, Jellyfin, Emby), which sets it once the library has the title. Without that sync the request stays at processing. The API key must belong to a user who may manage requests.
- **Declining.** A request neodysk gives up on (no release found after the tries) stays approved in Overseerr or Jellyseerr, so the person who asked never learns that nothing will come. In the titles list, a **given up** title of an Overseerr / Jellyseerr watchlist has a **Decline** button. It asks first, because the person who asked sees the decline and neodysk cannot undo it. It declines the whole request (`POST /api/v1/request/{id}/decline`); a request for several seasons is declined only when every season gave up. The titles show as **Declined** afterwards. Requests are never deleted, which would lose the requester's history.
  - **Decline requests that were given up** (off by default, per watchlist) does the same on its own, but only for requests where every title gave up for lack of a release, not for a failure like a missing profile. A failed decline is logged and tried again on the next run. The Recommendations page notes it while it is on.
  - A declined request that is approved again in Overseerr is handled as a new request.
  - The API key must belong to a user who may manage requests.
- **Also handle the requests approved before it was added** works like the backlog switch of a list.
- Without a public URL in **Settings → System → Network**, the webhook URL is built from the address you opened neodysk at; set the public URL if Overseerr reaches neodysk under another name.
- The list shows a request as `Request #<id> (TMDB <id>)`, with the season for a series: the requests API carries ids, not names.


> **Not yet verified against a running Overseerr or Jellyseerr.** The request list (`GET /api/v1/request?filter=approved`, header `X-Api-Key`) and its field names were written from the Overseerr API documentation and are tested against a local fake only. If reading fails against your instance, please open an issue with what the **Watchlists** page shows.

## Limits

- Up to 10 watchlists.
- A watchlist runs at most every 15 minutes (default 30) and handles at most 100 titles per run, so a long list cannot use up your indexer limits.
- A service that asks to slow down (a rate limit) pauses that watchlist for the time it names.
- Errors name what went wrong but never contain a key, a token or an address.
- The webhook takes at most 64 KB per delivery.

## Settings

The `watchlists` list in the [settings document](Settings-Reference#watchlists) is edited on the **Watchlists** page. The pencil on a watchlist edits it: it keeps its titles, stored keys and sign-in. Only a changed Trakt client id or secret asks you to connect again.

## API

`GET /api/v1/watchlists`, `POST /api/v1/watchlists/{id}/run`, `GET /api/v1/watchlists/{id}/items`, `POST /api/v1/watchlists/{id}/retry`, `POST /api/v1/watchlists/{id}/decline` (`{"key"}`; `404` for an unknown title, `409` while a title of the request has not given up), `POST /api/v1/watchlists/{id}/connect` (start the Trakt or Plex login), `POST /api/v1/watchlists/{id}/connect/poll` and `DELETE /api/v1/watchlists/{id}/connect`. They need the admin key like the rest of the [API](API-Reference). `GET /api/v1/settings/keys/watchlists.{id}.hook_token` reveals a webhook token to an admin.

`POST /api/v1/watchlists/seerr-users` lists the users of an Overseerr / Jellyseerr instance (`{"users": [{"id", "name"}]}`, never e-mail addresses) from the same body and with the same error texts as the test below.

`POST /api/v1/watchlists/test` checks an Overseerr / Jellyseerr address and key without saving anything. The body is `{"id", "seerr_url", "seerr_api_key"}`; `id` names a saved watchlist, and an empty address or a key that is empty or still masked (`********`) is taken from it. It answers `{"requests": n}`, the approved requests the instance reports, or the same error text a run shows. The text never contains the key or the address.

`POST /api/v1/watchlists/{id}/hook` is Overseerr's and Jellyseerr's webhook. It needs no admin key: the `Authorization` header carries the watchlist's token instead. It answers `204` and wakes the watchlist (not for a `TEST_NOTIFICATION`), `401` for a missing or wrong token, and `404` when no enabled Overseerr/Jellyseerr watchlist has that id. Below a `network.url_base` it lives below the base like every route.
