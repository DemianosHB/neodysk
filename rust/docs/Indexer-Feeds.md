# Indexer feeds

An indexer publishes its newest releases as an RSS or Atom feed. neodysk can watch those feeds, list the releases that match your filters, and queue the ones you pick with one click. It does not download anything by itself: you decide which release to enqueue. Automatic download rules and quality matching are not part of this feature.

## Add a feed

Open **Feeds** in the sidebar, choose **Add feed** and pick its category. The pencil on a feed edits it in place (a URL left masked stays as stored). The list shows every feed with its category; the category box at the top filters it.

| Field | What it does |
|---|---|
| Feed URL | The RSS 2.0 or Atom address of the indexer. Put the indexer's API key in the address when it needs one. |
| Poll interval | Minutes between polls, 5–1440. Five is the floor so the indexer is not hammered. |
| Include pattern | A regular expression. Only releases whose title matches are listed. Empty lists all. |
| Exclude pattern | A regular expression. Releases whose title matches are never listed. |

Patterns ignore case and match anywhere in the title, so `2160p|uhd` finds both spellings. A pattern that is not a valid regular expression is refused when you save.

A feed belongs to one category. A release you enqueue from it goes into that category, like any other NZB. Up to 50 feeds can be configured. The feed URL can hold an API key, so the Feeds page and the API show the host only.

## The list

The page shows each feed's host, filters, interval, when it was last polled and when it is polled next. A feed that cannot be reached or does not parse shows why, and the other feeds keep polling on their own schedule.

Below the feeds, the **New releases** table lists what passed the filters, newest first, with its size when the feed says. **Enqueue** queues the release through the same path as **Add by URL**: the same network safety rules apply to the NZB address, and the queue refuses an NZB that is already queued.

## What lists twice, and what does not

- A release lists once. The feed's own `guid` (RSS) or `id` (Atom) identifies it, per category, so polling again does not list it again. A feed that sends no id is identified by its link.
- A release you enqueued from the list leaves the list for good, even when the feed keeps showing it.
- A release already in the queue under the same name is not listed.
- The same release in two feeds of one category lists once.
- Releases that were listed but never queued are forgotten after 30 days.

The database keeps one row per listed release (`feed_items`). When a release is enqueued, the row also stores the content hash of its article set, so the same NZB under a different guid is recognized by the queue as already queued while it is there.

## Settings

The `feeds` list in the [settings document](Settings-Reference#feeds). Each entry has `category`, `url`, `poll_interval_minutes`, `include_regex` and `exclude_regex`. The Feeds page edits it; saving a feed polls it at once.

## API

`GET /api/v1/feeds` (the feeds and how their last poll went), `GET /api/v1/feeds/matches?category=` (the releases to list) and `POST /api/v1/feeds/{guid}/enqueue?category=` (queue one; the guid is URL-encoded). They need the admin key like the rest of the [API](API-Reference).
