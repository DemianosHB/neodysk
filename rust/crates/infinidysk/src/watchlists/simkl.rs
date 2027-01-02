//! Simkl's AUTH V2 device flow, token refresh, plan-to-watch list and scrobble calls, as its
//! API documentation states them (api.simkl.org). A device client has no secret.

use reqwest::{Client, header};
use serde::Deserialize;
use serde_json::Value;

use super::http::{self, Reply};
use super::item::{ListItem, Media, SourceError, imdb_id};
use super::trakt::{DeviceCode, Poll, Tokens};

/// Simkl asks every request to name the app.
const APP_NAME: &str = "neodysk";
const USER_AGENT: &str = concat!("neodysk/", env!("CARGO_PKG_VERSION"));

pub struct Simkl<'a> {
    pub base: &'a str,
    pub client_id: &'a str,
}

#[derive(Deserialize)]
struct DeviceAnswer {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

impl Simkl<'_> {
    fn http(&self) -> Result<Client, SourceError> {
        http::client(&http::host_of(self.base))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.trim_end_matches('/'))
    }

    async fn form(&self, path: &str, form: &[(&str, &str)]) -> Result<Reply, SourceError> {
        let body = form
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let request = self
            .http()?
            .post(self.url(path))
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        http::send(request).await
    }

    /// Starts the device flow. Reporting playback needs the right to `write`.
    pub async fn device_code(&self, write: bool) -> Result<DeviceCode, SourceError> {
        let scope = if write {
            "media:read media:write"
        } else {
            "media:read"
        };
        let reply = self
            .form(
                "/oauth2/device",
                &[("client_id", self.client_id), ("scope", scope)],
            )
            .await?;
        if !reply.status.is_success() {
            return Err(http::refusal(&reply, "Simkl device code"));
        }
        let answer: DeviceAnswer = parse(&reply)?;
        Ok(DeviceCode {
            device_code: answer.device_code,
            user_code: answer.user_code,
            verification_url: answer
                .verification_uri_complete
                .unwrap_or(answer.verification_uri),
            expires_in: answer.expires_in,
            interval: answer.interval,
        })
    }

    /// Asks whether the code was approved. Simkl has no answer for a refusal; such a login
    /// runs out.
    pub async fn poll(&self, device_code: &str, now_ms: i64) -> Result<Poll, SourceError> {
        let reply = self
            .form(
                "/oauth2/token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", self.client_id),
                    ("device_code", device_code),
                ],
            )
            .await?;
        if reply.status.is_success() {
            return Ok(Poll::Done(tokens(&reply, now_ms)?));
        }
        let error = serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned));
        Ok(match error.as_deref() {
            Some("authorization_pending") => Poll::Pending,
            Some("slow_down") => Poll::SlowDown,
            Some("expired_token") => Poll::Expired,
            _ => return Err(http::refusal(&reply, "Simkl device token")),
        })
    }

    pub async fn refresh(&self, refresh_token: &str, now_ms: i64) -> Result<Tokens, SourceError> {
        let reply = self
            .form(
                "/oauth2/token",
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", self.client_id),
                    ("refresh_token", refresh_token),
                ],
            )
            .await?;
        match reply.status.as_u16() {
            200 => tokens(&reply, now_ms),
            400 | 401 | 403 => Err(SourceError::NeedsReconnect),
            _ => Err(http::refusal(&reply, "Simkl token refresh")),
        }
    }

    fn get(&self, access_token: &str, path: &str) -> Result<reqwest::RequestBuilder, SourceError> {
        Ok(self
            .http()?
            .get(self.url(path))
            .query(&self.app_query())
            .header(header::USER_AGENT, USER_AGENT)
            .bearer_auth(access_token))
    }

    fn app_query(&self) -> [(&str, &str); 3] {
        [
            ("client_id", self.client_id),
            ("app-name", APP_NAME),
            ("app-version", env!("CARGO_PKG_VERSION")),
        ]
    }

    async fn read(&self, access_token: &str, path: &str) -> Result<Value, SourceError> {
        let reply = http::send(self.get(access_token, path)?).await?;
        if !reply.status.is_success() {
            return Err(http::refusal(&reply, "Simkl"));
        }
        parse(&reply)
    }

    /// When the account's lists last changed. Simkl asks for this to be checked before a
    /// list is read again.
    pub async fn last_activity(&self, access_token: &str) -> Result<String, SourceError> {
        self.read(access_token, "/sync/activities")
            .await?
            .get("all")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                SourceError::Failed("Simkl answered with something unexpected".to_owned())
            })
    }

    /// The titles planned to be watched: shows, movies and anime.
    pub async fn plan_to_watch(&self, access_token: &str) -> Result<Vec<ListItem>, SourceError> {
        let mut out = Vec::new();
        // One after the other, as Simkl asks.
        for bucket in ["shows", "movies", "anime"] {
            let value = self
                .read(
                    access_token,
                    &format!("/sync/all-items/{bucket}/plantowatch"),
                )
                .await?;
            let rows = value.get(bucket).and_then(Value::as_array);
            out.extend(
                rows.into_iter()
                    .flatten()
                    .filter_map(|row| item(bucket, row)),
            );
        }
        Ok(out)
    }

    /// Reports a playback: `action` is `start` or `stop`.
    pub async fn scrobble(
        &self,
        access_token: &str,
        action: &str,
        body: &Value,
    ) -> Result<(u16, Option<u64>), SourceError> {
        let request = self
            .http()?
            .post(self.url(&format!("/scrobble/{action}")))
            .query(&self.app_query())
            .header(header::USER_AGENT, USER_AGENT)
            .bearer_auth(access_token)
            .json(body);
        let reply = http::send(request).await?;
        Ok((reply.status.as_u16(), reply.retry_after))
    }
}

fn parse<T: serde::de::DeserializeOwned>(reply: &Reply) -> Result<T, SourceError> {
    serde_json::from_slice(&reply.body)
        .map_err(|_| SourceError::Failed("Simkl answered with something unexpected".to_owned()))
}

fn tokens(reply: &Reply, now_ms: i64) -> Result<Tokens, SourceError> {
    let answer: TokenAnswer = parse(reply)?;
    Ok(Tokens {
        access_token: answer.access_token,
        refresh_token: answer.refresh_token,
        expires_at: now_ms.saturating_add(answer.expires_in.saturating_mul(1000)),
    })
}

/// One row of a list. Anime is searched by its `AniList` id: its other ids name the whole
/// series, not the season of this entry, so a show without one is left out. A film has no
/// season and keeps them.
fn item(bucket: &str, row: &Value) -> Option<ListItem> {
    let title = row.get("movie").or_else(|| row.get("show"))?;
    let movie =
        bucket == "movies" || row.get("anime_type").and_then(Value::as_str) == Some("movie");
    let ids = title.get("ids")?;
    let text = |name: &str| ids.get(name).and_then(Value::as_str);
    // Simkl gives most ids as strings.
    let number = |name: &str| {
        ids.get(name)
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
            .filter(|n| *n > 0)
    };
    let anilist = (bucket == "anime").then(|| number("anilist")).flatten();
    let other = anilist.is_none();
    if bucket == "anime" && other && !movie {
        return None;
    }
    Some(ListItem {
        media: if movie { Media::Movie } else { Media::Show },
        title: title
            .get("title")
            .and_then(Value::as_str)?
            .trim()
            .to_owned(),
        year: title
            .get("year")
            .and_then(Value::as_u64)
            .and_then(|y| u32::try_from(y).ok()),
        imdb: text("imdb").filter(|_| other).and_then(imdb_id),
        tmdb: number("tmdb").filter(|_| other),
        tvdb: number("tvdb").filter(|_| other),
        anilist,
        request: None,
        is_4k: false,
        media_id: None,
        requested_by: None,
        season: None,
    })
}

/// A value of a form body.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn movies_and_shows_keep_their_ids_whether_numbers_or_strings() {
        let movie = item(
            "movies",
            &json!({"movie": {"title": "A", "year": 2001,
                "ids": {"imdb": "tt1", "tmdb": "5"}}}),
        )
        .unwrap();
        assert_eq!(
            (movie.media, movie.tmdb, movie.year),
            (Media::Movie, Some(5), Some(2001))
        );
        let show = item(
            "shows",
            &json!({"show": {"title": "B", "ids": {"tvdb": 7}}}),
        )
        .unwrap();
        assert_eq!((show.media, show.tvdb), (Media::Show, Some(7)));
    }

    #[test]
    fn an_anime_is_searched_by_its_anilist_id_alone() {
        let row = json!({"anime_type": "movie", "show": {"title": "C",
            "ids": {"imdb": "tt2", "anilist": "42", "mal": "1"}}});
        let item = item("anime", &row).unwrap();
        assert_eq!(
            (item.media, item.anilist, item.imdb),
            (Media::Movie, Some(42), None)
        );
    }

    #[test]
    fn without_an_anilist_id_only_an_anime_film_is_kept() {
        let ids = json!({"imdb": "tt3"});
        let series = json!({"show": {"title": "D", "ids": ids}});
        assert_eq!(item("anime", &series), None);
        let film = json!({"anime_type": "movie", "show": {"title": "E", "ids": ids}});
        assert_eq!(item("anime", &film).unwrap().imdb.as_deref(), Some("tt3"));
    }
}
