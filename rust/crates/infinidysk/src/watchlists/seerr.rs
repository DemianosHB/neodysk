//! Overseerr, Jellyseerr and Seerr (#901): the approved requests of one instance, read with
//! its API key. The three share this API.
//!
//! Endpoint and field names follow the Overseerr API documentation (`GET /api/v1/request`,
//! header `X-Api-Key`); they are checked against the fake server in the tests, not yet
//! against a running instance. The reader takes the ids from the request's `media` and
//! skips what it cannot use, so a missing field drops one request, not the run.

use serde_json::Value;

use super::http;
use super::item::{ListItem, Media, SourceError, imdb_id};

pub struct Seerr<'a> {
    /// The instance's address, without a trailing slash.
    pub base: &'a str,
    pub api_key: &'a str,
    /// Read 4K requests too (the source has a 4K profile); off, they are skipped, because
    /// one profile cannot tell a 4K copy from a normal one (#906).
    pub keep_4k: bool,
}

/// Requests per page and pages per read. The read asks for the newest requests first
/// (`sort=added`, `sortDirection=desc`), so the cap drops the oldest requests of a long
/// history, never a new one. The direction parameter is from the Overseerr API
/// documentation and not yet checked against a running instance (see the module note).
/// Which titles a run then handles first is the watchlist's own order (`run_source`:
/// first seen, then key), the same as for every list.
const PAGE: usize = 100;
const MAX_PAGES: usize = 5;
/// `media.status` (`media.status4k` for a 4K request) of a title the media server already
/// has.
const AVAILABLE: u64 = 5;

/// A user of the Overseerr/Jellyseerr instance, to map to a profile by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeerrUser {
    pub id: u64,
    pub name: String,
}

/// The most users one read takes: five pages of [`PAGE`].
const MAX_USERS: usize = PAGE * MAX_PAGES;

/// One page of the request list, with what the reply says about the whole list.
struct Page {
    results: Vec<Value>,
    /// Pages in the whole list.
    pages: usize,
    /// Requests in the whole list, when the reply says.
    total: Option<u64>,
}

impl Seerr<'_> {
    /// The approved requests, one item per movie and one per requested season of a show.
    pub async fn items(&self) -> Result<Vec<ListItem>, SourceError> {
        let client = http::client(&http::host_of(self.base))?;
        let mut out = Vec::new();
        for page in 0..MAX_PAGES {
            let Page { results, pages, .. } = self.page(&client, page).await?;
            out.extend(
                results
                    .iter()
                    .flat_map(|request| request_items(request, self.keep_4k)),
            );
            if results.len() < PAGE || page + 1 >= pages {
                break;
            }
        }
        Ok(out)
    }

    /// Reads one page of approved requests and counts them: the connection test of the
    /// add dialog. It takes the same road as a run, so it fails with the same text.
    pub async fn check(&self) -> Result<u64, SourceError> {
        let client = http::client(&http::host_of(self.base))?;
        let Page { results, total, .. } = self.page(&client, 0).await?;
        Ok(total.unwrap_or(results.len() as u64))
    }

    /// The users of the instance (`GET /api/v1/user`), by id and name, so the UI can map a
    /// user to a profile without typing ids. A very large instance is cut at [`MAX_USERS`]. The call is from the Overseerr API documentation
    /// and not yet checked against a running instance (see the module note).
    pub async fn users(&self) -> Result<Vec<SeerrUser>, SourceError> {
        let http_client = http::client(&http::host_of(self.base))?;
        let mut out = Vec::new();
        for page in 0..MAX_PAGES {
            let reply = http::send(
                http_client
                    .get(format!("{}/api/v1/user", self.base.trim_end_matches('/')))
                    .header("X-Api-Key", self.api_key)
                    .query(&[
                        ("take", PAGE.to_string()),
                        ("skip", (page * PAGE).to_string()),
                    ]),
            )
            .await?;
            match reply.status.as_u16() {
                401 | 403 => {
                    return Err(SourceError::Failed(format!(
                        "Overseerr/Jellyseerr refused the API key (HTTP {}); listing users needs a key that may manage users",
                        reply.status.as_u16()
                    )));
                }
                404 => {
                    return Err(SourceError::Failed(
                        "No Overseerr or Jellyseerr answered at this address (HTTP 404)".to_owned(),
                    ));
                }
                _ if !reply.status.is_success() => {
                    return Err(http::refusal(&reply, "Overseerr/Jellyseerr users"));
                }
                _ => {}
            }
            let value: Value = serde_json::from_slice(&reply.body).map_err(|_| {
                SourceError::Failed(
                    "Overseerr/Jellyseerr answered with something unexpected".to_owned(),
                )
            })?;
            let Some(results) = value.get("results").and_then(Value::as_array) else {
                return Err(SourceError::Failed(
                    "Overseerr/Jellyseerr answered without a list of users".to_owned(),
                ));
            };
            out.extend(results.iter().filter_map(user_of));
            if results.len() < PAGE || out.len() >= MAX_USERS {
                break;
            }
        }
        out.truncate(MAX_USERS);
        Ok(out)
    }

    /// Declines the request in Overseerr/Jellyseerr (`POST /api/v1/request/{id}/decline`).
    /// The requester sees it and neodysk cannot undo it. A request that is gone already
    /// counts as declined. The call is from the Overseerr API documentation and not yet
    /// checked against a running instance (see the module note).
    pub async fn decline(&self, request: u64) -> Result<(), SourceError> {
        let http_client = http::client(&http::host_of(self.base))?;
        let reply = http::send(
            http_client
                .post(format!(
                    "{}/api/v1/request/{request}/decline",
                    self.base.trim_end_matches('/')
                ))
                .header("X-Api-Key", self.api_key),
        )
        .await?;
        match reply.status.as_u16() {
            401 | 403 => Err(SourceError::Failed(format!(
                "Overseerr/Jellyseerr refused the API key (HTTP {}); declining needs a key that may manage requests",
                reply.status.as_u16()
            ))),
            404 => Ok(()),
            _ if !reply.status.is_success() => {
                Err(http::refusal(&reply, "Overseerr/Jellyseerr decline"))
            }
            _ => Ok(()),
        }
    }

    /// Tells Overseerr/Jellyseerr the status of a title (`POST /api/v1/media/{id}/{status}`,
    /// body `{"is4k"}`), like `processing` once it is queued. The call is from the Overseerr
    /// API documentation and not yet checked against a running instance (see the module
    /// note).
    pub async fn report(&self, media: u64, status: &str, is_4k: bool) -> Result<(), SourceError> {
        let http_client = http::client(&http::host_of(self.base))?;
        let reply = http::send(
            http_client
                .post(format!(
                    "{}/api/v1/media/{media}/{status}",
                    self.base.trim_end_matches('/')
                ))
                .header("X-Api-Key", self.api_key)
                .json(&serde_json::json!({ "is4k": is_4k })),
        )
        .await?;
        match reply.status.as_u16() {
            401 | 403 => Err(SourceError::Failed(format!(
                "Overseerr/Jellyseerr refused the API key (HTTP {}); reporting a status needs a key that may manage requests",
                reply.status.as_u16()
            ))),
            404 => Err(SourceError::Failed(
                "Overseerr/Jellyseerr does not know this title (HTTP 404)".to_owned(),
            )),
            _ if !reply.status.is_success() => {
                Err(http::refusal(&reply, "Overseerr/Jellyseerr status"))
            }
            _ => Ok(()),
        }
    }

    async fn page(&self, client: &reqwest::Client, page: usize) -> Result<Page, SourceError> {
        let request = client
            .get(format!(
                "{}/api/v1/request",
                self.base.trim_end_matches('/')
            ))
            .header("X-Api-Key", self.api_key)
            .query(&[
                ("take", PAGE.to_string()),
                ("skip", (page * PAGE).to_string()),
                ("filter", "approved".to_owned()),
                ("sort", "added".to_owned()),
                ("sortDirection", "desc".to_owned()),
            ]);
        let reply = http::send(request).await?;
        match reply.status.as_u16() {
            401 | 403 => {
                return Err(SourceError::Failed(format!(
                    "Overseerr/Jellyseerr refused the API key (HTTP {})",
                    reply.status.as_u16()
                )));
            }
            404 => {
                return Err(SourceError::Failed(
                    "No Overseerr or Jellyseerr answered at this address (HTTP 404)".to_owned(),
                ));
            }
            _ if !reply.status.is_success() => {
                return Err(http::refusal(&reply, "Overseerr/Jellyseerr requests"));
            }
            _ => {}
        }
        let mut value: Value = serde_json::from_slice(&reply.body).map_err(|_| {
            SourceError::Failed(
                "Overseerr/Jellyseerr answered with something unexpected".to_owned(),
            )
        })?;
        let info = value.get("pageInfo");
        let pages = info
            .and_then(|info| info.get("pages"))
            .and_then(Value::as_u64)
            .and_then(|pages| usize::try_from(pages).ok())
            .unwrap_or(0);
        let total = info
            .and_then(|info| info.get("results"))
            .and_then(Value::as_u64);
        let Some(Value::Array(results)) = value.get_mut("results").map(Value::take) else {
            return Err(SourceError::Failed(
                "Overseerr/Jellyseerr answered without a list of requests".to_owned(),
            ));
        };
        Ok(Page {
            results,
            pages,
            total,
        })
    }
}

/// A user's id and the first name the instance gives; never the e-mail address.
fn user_of(user: &Value) -> Option<SeerrUser> {
    let id = user
        .get("id")
        .and_then(Value::as_u64)
        .filter(|id| *id > 0)?;
    let name = [
        "displayName",
        "username",
        "jellyfinUsername",
        "plexUsername",
    ]
    .iter()
    .filter_map(|field| user.get(*field).and_then(Value::as_str))
    .map(str::trim)
    .find(|name| !name.is_empty())
    .map_or_else(|| format!("User #{id}"), str::to_owned);
    Some(SeerrUser { id, name })
}

/// The items of one request: none when it cannot be used, one for a movie, one per season
/// of a show.
fn request_items(request: &Value, keep_4k: bool) -> Vec<ListItem> {
    let Some(id) = request.get("id").and_then(Value::as_u64) else {
        return Vec::new();
    };
    // A 4K request asks for a second copy that the normal profile cannot tell apart: it is
    // searched with the source's 4K profile, or skipped when there is none.
    let is_4k = request.get("is4k").and_then(Value::as_bool) == Some(true);
    if is_4k && !keep_4k {
        return Vec::new();
    }
    let media = request.get("media");
    let field = |name: &str| media.and_then(|m| m.get(name));
    let status = if is_4k { "status4k" } else { "status" };
    if field(status).and_then(Value::as_u64) == Some(AVAILABLE) {
        return Vec::new();
    }
    let kind = request
        .get("type")
        .or_else(|| field("mediaType"))
        .and_then(Value::as_str);
    let media_kind = match kind {
        Some("movie") => Media::Movie,
        Some("tv") => Media::Show,
        _ => return Vec::new(),
    };
    let number = |name: &str| field(name).and_then(Value::as_u64).filter(|n| *n > 0);
    let base = ListItem {
        media: media_kind,
        title: String::new(),
        year: None,
        imdb: field("imdbId").and_then(Value::as_str).and_then(imdb_id),
        tmdb: number("tmdbId"),
        tvdb: number("tvdbId"),
        anilist: None,
        request: Some(id),
        is_4k,
        media_id: number("id"),
        requested_by: request
            .get("requestedBy")
            .and_then(|user| user.get("id"))
            .and_then(Value::as_u64)
            .filter(|id| *id > 0),
        season: None,
    };
    let named = match (base.tmdb, base.tvdb, &base.imdb) {
        (Some(tmdb), _, _) => format!("TMDB {tmdb}"),
        (None, Some(tvdb), _) => format!("TVDB {tvdb}"),
        (None, None, Some(imdb)) => imdb.clone(),
        (None, None, None) => return Vec::new(),
    };
    if media_kind == Media::Movie {
        return vec![ListItem {
            title: format!("Request #{id} ({named})"),
            ..base
        }];
    }
    let mut seasons: Vec<u32> = request
        .get("seasons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("seasonNumber").and_then(Value::as_u64))
        .filter_map(|n| u32::try_from(n).ok())
        .collect();
    seasons.sort_unstable();
    seasons.dedup();
    if seasons.is_empty() {
        return vec![ListItem {
            title: format!("Request #{id} ({named})"),
            ..base
        }];
    }
    seasons
        .into_iter()
        .map(|season| ListItem {
            title: format!("Request #{id} ({named}), season {season}"),
            season: Some(season),
            ..base.clone()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_movie_request_is_one_item_keyed_by_the_request() {
        let all = request_items(
            &json!({
                "id": 4, "type": "movie", "is4k": false,
                "media": {"tmdbId": 1, "imdbId": "tt2", "tvdbId": null, "status": 3},
            }),
            false,
        );
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].key().as_deref(), Some("seerr:4"));
        assert_eq!(
            (all[0].tmdb, all[0].imdb.as_deref()),
            (Some(1), Some("tt2"))
        );
        assert_eq!(all[0].title, "Request #4 (TMDB 1)");
        assert_eq!(all[0].media_id, None, "no media id in the request");
    }

    #[test]
    fn the_media_id_is_read_from_the_media_and_shared_by_every_season() {
        let all = request_items(
            &json!({
                "id": 5, "type": "tv",
                "media": {"id": 77, "tmdbId": 1, "status": 2},
                "seasons": [{"seasonNumber": 1}, {"seasonNumber": 2}],
            }),
            false,
        );
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|i| i.media_id == Some(77)));
        // 0 is no id.
        let none = request_items(
            &json!({"id": 6, "type": "movie", "media": {"id": 0, "tmdbId": 1}}),
            false,
        );
        assert_eq!(none[0].media_id, None);
    }

    #[test]
    fn the_user_who_asked_is_read_from_the_request() {
        let request = |by: serde_json::Value| {
            request_items(
                &json!({"id": 4, "type": "movie", "requestedBy": by, "media": {"tmdbId": 1}}),
                false,
            )
        };
        assert_eq!(
            request(json!({"id": 7, "displayName": "x"}))[0].requested_by,
            Some(7)
        );
        assert_eq!(request(json!(null))[0].requested_by, None);
        assert_eq!(request(json!({"id": 0}))[0].requested_by, None);
    }

    #[test]
    fn a_user_is_named_by_display_name_then_account_names_and_never_by_mail() {
        let name = |user: serde_json::Value| user_of(&user).map(|u| (u.id, u.name));
        assert_eq!(
            name(json!({"id": 1, "displayName": " Ann ", "username": "a", "email": "a@x"})),
            Some((1, "Ann".to_owned()))
        );
        assert_eq!(
            name(json!({"id": 2, "displayName": "", "plexUsername": "p", "email": "b@x"})),
            Some((2, "p".to_owned()))
        );
        assert_eq!(
            name(json!({"id": 3, "email": "c@x"})),
            Some((3, "User #3".to_owned()))
        );
        assert_eq!(name(json!({"displayName": "no id"})), None);
        assert_eq!(name(json!({"id": 0})), None);
    }

    #[test]
    fn a_show_request_is_split_into_its_seasons() {
        let all = request_items(
            &json!({
                "id": 5, "type": "tv",
                "media": {"tmdbId": 1, "tvdbId": 3, "imdbId": null, "status": 2},
                "seasons": [{"seasonNumber": 2}, {"seasonNumber": 1}, {"seasonNumber": 2}],
            }),
            false,
        );
        let keys: Vec<_> = all.iter().filter_map(ListItem::key).collect();
        assert_eq!(keys, ["seerr:5:s1", "seerr:5:s2"]);
        assert_eq!(all[1].season, Some(2));
        assert_eq!(all[1].media, Media::Show);
        assert_eq!(all[1].title, "Request #5 (TMDB 1), season 2");
    }

    #[test]
    fn requests_that_cannot_be_used_are_dropped() {
        for request in [
            json!({"type": "movie", "media": {"tmdbId": 1}}),
            json!({"id": 1, "type": "movie", "is4k": true, "media": {"tmdbId": 1}}),
            json!({"id": 1, "type": "movie", "media": {"tmdbId": 1, "status": 5}}),
            json!({"id": 1, "type": "music", "media": {"tmdbId": 1}}),
            json!({"id": 1, "type": "movie", "media": {"tmdbId": 0}}),
            json!({"id": 1, "type": "movie"}),
        ] {
            assert!(request_items(&request, false).is_empty(), "{request}");
        }
    }

    #[test]
    fn a_4k_request_is_kept_for_a_source_with_a_4k_profile_and_judged_by_its_4k_status() {
        let request = |status: u64, status_4k: u64| {
            json!({
                "id": 8, "type": "movie", "is4k": true,
                "media": {"tmdbId": 1, "status": status, "status4k": status_4k},
            })
        };
        // Without a 4K profile the request is skipped, as before.
        assert_eq!(request_items(&request(3, 3), false), []);
        let kept = request_items(&request(3, 3), true);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].is_4k);
        assert_eq!(kept[0].key().as_deref(), Some("seerr:8"));
        // The normal copy being there does not make the 4K copy available, and the other
        // way round.
        assert_eq!(request_items(&request(5, 3), true).len(), 1);
        assert_eq!(request_items(&request(3, 5), true), []);
        // A normal request is unaffected by the switch, and not 4K.
        let normal =
            json!({"id": 9, "type": "movie", "media": {"tmdbId": 1, "status": 3, "status4k": 5}});
        for keep in [false, true] {
            let all = request_items(&normal, keep);
            assert_eq!(all.len(), 1);
            assert!(!all[0].is_4k);
        }
    }

    #[test]
    fn the_media_type_is_read_from_the_media_when_the_request_lacks_it() {
        let all = request_items(
            &json!({
                "id": 6, "media": {"mediaType": "tv", "tvdbId": 3},
            }),
            false,
        );
        assert_eq!(all.len(), 1);
        assert_eq!(
            (all[0].season, all[0].title.as_str()),
            (None, "Request #6 (TVDB 3)")
        );
    }
}
