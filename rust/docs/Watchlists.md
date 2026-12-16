# Watchlists

A watchlist watches a list you keep elsewhere, a **Trakt** watchlist or custom list, an **MDBList** list or the **Plex** watchlist of your account, and looks for every new title on it. You add a film or show to the list in the service you already use; neodysk finds a release for it, so it is ready to stream when you press play. Nothing needs an Arr app.

Watchlists are off until you add one.

## What happens to a title

Each run reads the list, notes which titles are new, and handles up to **Titles per run** of them (default 20, oldest first). With the default action, **Prepare (preflight)**, neodysk searches with the watchlist's [search profile](Search-and-Profiles) and starts the [preflight](Watchtower-Warden-and-Preflight) check of the best candidates, so the addon shows the title as ready. Nothing is downloaded or queued. **Queue into the library** is the explicit alternative: it queues the best release into the category you pick, like the Search page does.

- **Films** are searched by their IMDb id (or TMDb id when the list has none).
- **Shows:** preparing checks the first episode (S01E01). Queuing looks for a season 1 pack first and falls back to the first episode. Watch history is not used.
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

## MDBList

Copy your API key from your MDBList account page and give the list as `user/name` (or its id). MDBList needs no connect step.

## Plex

Add a watchlist of kind **Plex**, press **Connect**, open `plex.tv/link`, sign in and type the code shown. Nothing has to be registered: Plex gives neodysk a login for your account, which is kept in the database and used until Plex refuses it (then **Connect** again). The Plex watchlist is always the whole account watchlist; the **List** field is not used.

> **Not yet verified against a real Plex account.** Plex's account API is only partly documented, so the PIN login at plex.tv, the watchlist address on its discover service and the field names were written from memory and are tested against a local fake only. If connecting or reading fails against your account, please open an issue with what the **Watchlists** page shows.

## Limits

- Up to 10 watchlists.
- A watchlist runs at most every 15 minutes (default 30) and handles at most 100 titles per run, so a long list cannot use up your indexer limits.
- A service that asks to slow down (a rate limit) pauses that watchlist for the time it names.
- Errors name what went wrong but never contain a key, a token or an address.

## Settings

The `watchlists` list in the [settings document](Settings-Reference#watchlists) is edited on the **Watchlists** page.

## API

`GET /api/v1/watchlists`, `POST /api/v1/watchlists/{id}/run`, `GET /api/v1/watchlists/{id}/items`, `POST /api/v1/watchlists/{id}/retry`, `POST /api/v1/watchlists/{id}/connect` (start the Trakt or Plex login), `POST /api/v1/watchlists/{id}/connect/poll` and `DELETE /api/v1/watchlists/{id}/connect`. They need the admin key like the rest of the [API](API-Reference).
