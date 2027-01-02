//! Trakt: the OAuth device flow, token refresh and a watchlist or user list.
//!
//! Endpoints and field names follow Trakt's public API as I know it; they are checked
//! against the fake server in the tests, not against Trakt (#800: "verify" items).

use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

use super::http::{self, Reply};
use super::item::{ListItem, Media, SourceError, imdb_id};

/// Items fetched per page and pages per run: a list over 500 is read as its first 500.
const PAGE: u32 = 100;
const MAX_PAGES: u32 = 5;
/// Refresh this long before the access token ends.
pub const REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;

pub struct Trakt<'a> {
    pub base: &'a str,
    pub client_id: &'a str,
    pub client_secret: &'a str,
}

/// The first step of the device flow.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// An access and refresh token pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix milliseconds.
    pub expires_at: i64,
}

/// One poll of the device flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Poll {
    Pending,
    /// Poll less often.
    SlowDown,
    Done(Tokens),
    Denied,
    Expired,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

impl Trakt<'_> {
    fn http(&self) -> Result<Client, SourceError> {
        http::client(&http::host_of(self.base))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.trim_end_matches('/'))
    }

    /// Starts the device flow: the user opens the link and types the code.
    pub async fn device_code(&self) -> Result<DeviceCode, SourceError> {
        let request = self
            .http()?
            .post(self.url("/oauth/device/code"))
            .json(&json!({ "client_id": self.client_id }));
        let reply = http::send(request).await?;
        if !reply.status.is_success() {
            return Err(http::refusal(&reply, "Trakt device code"));
        }
        serde_json::from_slice(&reply.body)
            .map_err(|_| SourceError::Failed("Trakt answered with something unexpected".to_owned()))
    }

    /// Asks whether the user approved the code yet.
    pub async fn poll(&self, device_code: &str, now_ms: i64) -> Result<Poll, SourceError> {
        let request = self
            .http()?
            .post(self.url("/oauth/device/token"))
            .json(&json!({
                "code": device_code,
                "client_id": self.client_id,
                "client_secret": self.client_secret,
            }));
        let reply = http::send(request).await?;
        match reply.status.as_u16() {
            200 => Ok(Poll::Done(tokens(&reply, now_ms)?)),
            400 => Ok(Poll::Pending),
            429 => Ok(Poll::SlowDown),
            418 => Ok(Poll::Denied),
            // Unknown, used up or timed out: the code is of no use any more.
            404 | 409 | 410 => Ok(Poll::Expired),
            _ => Err(http::refusal(&reply, "Trakt device token")),
        }
    }

    /// Trades the refresh token for a new pair. Trakt may rotate the refresh token, so the
    /// whole pair is stored again.
    pub async fn refresh(&self, refresh_token: &str, now_ms: i64) -> Result<Tokens, SourceError> {
        let request = self.http()?.post(self.url("/oauth/token")).json(&json!({
            "refresh_token": refresh_token,
            "client_id": self.client_id,
            "client_secret": self.client_secret,
            "redirect_uri": "urn:ietf:wg:oauth:2.0:oob",
            "grant_type": "refresh_token",
        }));
        let reply = http::send(request).await?;
        match reply.status.as_u16() {
            200 => tokens(&reply, now_ms),
            // A refused refresh is the end of this login, not a hiccup.
            400 | 401 | 403 => Err(SourceError::NeedsReconnect),
            _ => Err(http::refusal(&reply, "Trakt token refresh")),
        }
    }

    /// Reports the playback of one title: `action` is `start` or `stop`, `body` the movie or
    /// the show and episode with the progress. The status is the caller's to judge, with the
    /// wait a busy service asks for.
    pub async fn scrobble(
        &self,
        access_token: &str,
        action: &str,
        body: &Value,
    ) -> Result<(u16, Option<u64>), SourceError> {
        let request = self
            .http()?
            .post(self.url(&format!("/scrobble/{action}")))
            .header("trakt-api-version", "2")
            .header("trakt-api-key", self.client_id)
            .bearer_auth(access_token)
            .json(body);
        let reply = http::send(request).await?;
        Ok((reply.status.as_u16(), reply.retry_after))
    }

    /// The titles of the watchlist (`list` empty or `watchlist`) or of a user list, in the
    /// order the service gives them. Anything that is not a movie or a show is left out.
    pub async fn items(
        &self,
        access_token: &str,
        list: &str,
    ) -> Result<Vec<ListItem>, SourceError> {
        let http = self.http()?;
        let path = match list.trim() {
            "" | "watchlist" => "/sync/watchlist".to_owned(),
            slug => format!("/users/me/lists/{}/items", encode(slug)),
        };
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let request = http
                .get(self.url(&path))
                .query(&[("page", page), ("limit", PAGE)])
                .header("trakt-api-version", "2")
                .header("trakt-api-key", self.client_id)
                .bearer_auth(access_token);
            let reply = http::send(request).await?;
            if reply.status.as_u16() == 404 {
                return Err(SourceError::Failed(
                    "Trakt does not know that list".to_owned(),
                ));
            }
            if !reply.status.is_success() {
                return Err(http::refusal(&reply, "Trakt list"));
            }
            let value: Value = serde_json::from_slice(&reply.body).map_err(|_| {
                SourceError::Failed("Trakt answered with something unexpected".to_owned())
            })?;
            let rows = value.as_array().map_or(&[][..], Vec::as_slice);
            out.extend(rows.iter().filter_map(item));
            if rows.len() < PAGE as usize {
                break;
            }
        }
        Ok(out)
    }
}

fn tokens(reply: &Reply, now_ms: i64) -> Result<Tokens, SourceError> {
    let answer: TokenAnswer = serde_json::from_slice(&reply.body)
        .map_err(|_| SourceError::Failed("Trakt answered with something unexpected".to_owned()))?;
    Ok(Tokens {
        access_token: answer.access_token,
        refresh_token: answer.refresh_token,
        expires_at: now_ms.saturating_add(answer.expires_in.saturating_mul(1000)),
    })
}

/// One row of `/sync/watchlist` or a list's items: `{ "type": "movie", "movie": {…} }`.
fn item(row: &Value) -> Option<ListItem> {
    let (media, body) = match row.get("type")?.as_str()? {
        "movie" => (Media::Movie, row.get("movie")?),
        "show" => (Media::Show, row.get("show")?),
        _ => return None,
    };
    let ids = body.get("ids");
    let id = |name: &str| ids.and_then(|ids| ids.get(name));
    Some(ListItem {
        media,
        title: body.get("title")?.as_str()?.trim().to_owned(),
        year: body
            .get("year")
            .and_then(Value::as_u64)
            .and_then(|y| u32::try_from(y).ok()),
        imdb: id("imdb").and_then(Value::as_str).and_then(imdb_id),
        tmdb: id("tmdb").and_then(Value::as_u64),
        tvdb: id("tvdb").and_then(Value::as_u64),
        anilist: None,
        request: None,
        is_4k: false,
        media_id: None,
        requested_by: None,
        season: None,
    })
}

/// A list slug made safe for a path segment.
fn encode(slug: &str) -> String {
    slug.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_become_items_and_other_types_are_dropped() {
        let movie = json!({"type":"movie","movie":{"title":"Heat","year":1995,
            "ids":{"trakt":1,"imdb":"tt0113277","tmdb":949}}});
        let show = json!({"type":"show","show":{"title":"Dark","ids":{"tvdb":334_824}}});
        let season = json!({"type":"season","season":{"number":1}});
        let heat = item(&movie).unwrap();
        assert_eq!(heat.title, "Heat");
        assert_eq!(heat.year, Some(1995));
        assert_eq!(heat.imdb.as_deref(), Some("tt0113277"));
        assert_eq!(heat.tmdb, Some(949));
        let dark = item(&show).unwrap();
        assert_eq!(
            (dark.media, dark.tvdb, dark.imdb),
            (Media::Show, Some(334_824), None)
        );
        assert!(item(&season).is_none());
    }

    #[test]
    fn a_slug_is_made_safe_for_a_path() {
        assert_eq!(encode("my list/../x"), "my%20list%2F..%2Fx");
    }
}
