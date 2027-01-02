//! Plex: the PIN login at plex.tv and the account's watchlist.
//!
//! ASSUMPTIONS (#800, to verify against a real Plex account): the endpoints, headers and
//! field names below are Plex's undocumented-in-places account API as I know it. They are
//! checked against a fake server in the tests, not against Plex.
//! - `POST {plex}/api/v2/pins` (no `strong`) answers `{id, code, expiresIn}`; the person
//!   types the 4-character code at `https://plex.tv/link`.
//! - `GET {plex}/api/v2/pins/{id}` answers `{authToken}`, `null` until the code is approved;
//!   an unknown or used-up PIN is HTTP 404.
//! - `GET {discover}/library/sections/watchlist/all?includeGuids=1` answers
//!   `{MediaContainer:{totalSize, Metadata:[{type, title, year, Guid:[{id:"imdb://tt…"}]}]}}`
//!   with `X-Plex-Token` and `Accept: application/json`, paged by `X-Plex-Container-Start` and
//!   `X-Plex-Container-Size`.
//! - The token does not expire; a refused one (HTTP 401) means connecting again.

use reqwest::{Client, RequestBuilder};
use serde::Deserialize;
use serde_json::Value;

use super::http::{self};
use super::item::{ListItem, Media, SourceError, imdb_id};

/// Items fetched per page and pages per run: a list over 500 is read as its first 500.
const PAGE: u32 = 100;
const MAX_PAGES: u32 = 5;
/// Where a person types the PIN.
pub const LINK_URL: &str = "https://plex.tv/link";
const PRODUCT: &str = "neodysk";
const DEFAULT_PIN_SECONDS: u64 = 900;

pub struct Plex<'a> {
    /// plex.tv, where the PIN is made and checked.
    pub account: &'a str,
    /// The discover service, which holds the watchlist.
    pub discover: &'a str,
    /// Names this install to Plex; one per source, so each login is its own device.
    pub client_id: String,
}

/// A PIN to type at [`LINK_URL`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub id: String,
    pub code: String,
    pub expires_in: u64,
}

/// One check of a PIN.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Pending,
    Approved(String),
    /// Unknown, used up or timed out.
    Expired,
}

#[derive(Deserialize)]
struct PinAnswer {
    id: u64,
    code: String,
    #[serde(rename = "expiresIn")]
    expires_in: Option<u64>,
}

impl Plex<'_> {
    fn http(base: &str) -> Result<Client, SourceError> {
        http::client(&http::host_of(base))
    }

    fn headers(&self, request: RequestBuilder) -> RequestBuilder {
        request
            .header("Accept", "application/json")
            .header("X-Plex-Product", PRODUCT)
            .header("X-Plex-Client-Identifier", &self.client_id)
    }

    /// Asks Plex for a PIN the person approves at [`LINK_URL`].
    pub async fn pin(&self) -> Result<Pin, SourceError> {
        let request = self.headers(Self::http(self.account)?.post(format!(
            "{}/api/v2/pins",
            self.account.trim_end_matches('/')
        )));
        let reply = http::send(request).await?;
        if !reply.status.is_success() {
            return Err(http::refusal(&reply, "Plex PIN"));
        }
        let answer: PinAnswer = serde_json::from_slice(&reply.body).map_err(|_| {
            SourceError::Failed("Plex answered with something unexpected".to_owned())
        })?;
        Ok(Pin {
            id: answer.id.to_string(),
            code: answer.code,
            expires_in: answer.expires_in.unwrap_or(DEFAULT_PIN_SECONDS),
        })
    }

    /// Asks whether the PIN was approved.
    pub async fn check(&self, pin_id: &str) -> Result<Checked, SourceError> {
        let id: String = pin_id.chars().filter(char::is_ascii_digit).collect();
        let request = self.headers(Self::http(self.account)?.get(format!(
            "{}/api/v2/pins/{id}",
            self.account.trim_end_matches('/')
        )));
        let reply = http::send(request).await?;
        match reply.status.as_u16() {
            404 | 410 => return Ok(Checked::Expired),
            _ if !reply.status.is_success() => return Err(http::refusal(&reply, "Plex PIN")),
            _ => {}
        }
        let value: Value = serde_json::from_slice(&reply.body).map_err(|_| {
            SourceError::Failed("Plex answered with something unexpected".to_owned())
        })?;
        Ok(match value.get("authToken").and_then(Value::as_str) {
            Some(token) if !token.is_empty() => Checked::Approved(token.to_owned()),
            _ => Checked::Pending,
        })
    }

    /// The titles on the account's watchlist, in the order Plex gives them.
    pub async fn items(&self, token: &str) -> Result<Vec<ListItem>, SourceError> {
        let http = Self::http(self.discover)?;
        let mut out = Vec::new();
        for page in 0..MAX_PAGES {
            let request = self
                .headers(http.get(format!(
                    "{}/library/sections/watchlist/all",
                    self.discover.trim_end_matches('/')
                )))
                .header("X-Plex-Token", token)
                .query(&[
                    ("includeGuids", "1".to_owned()),
                    ("X-Plex-Container-Start", (page * PAGE).to_string()),
                    ("X-Plex-Container-Size", PAGE.to_string()),
                ]);
            let reply = http::send(request).await?;
            if !reply.status.is_success() {
                return Err(http::refusal(&reply, "Plex watchlist"));
            }
            let value: Value = serde_json::from_slice(&reply.body).map_err(|_| {
                SourceError::Failed("Plex answered with something unexpected".to_owned())
            })?;
            let rows = value
                .pointer("/MediaContainer/Metadata")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            out.extend(rows.iter().filter_map(item));
            if rows.len() < PAGE as usize {
                break;
            }
        }
        Ok(out)
    }
}

/// One `Metadata` row. Its `Guid` list holds ids like `imdb://tt0113277`, `tmdb://949`.
fn item(row: &Value) -> Option<ListItem> {
    let media = match row.get("type")?.as_str()? {
        "movie" => Media::Movie,
        "show" => Media::Show,
        _ => return None,
    };
    let guid = |scheme: &str| -> Option<&str> {
        row.get("Guid")?
            .as_array()?
            .iter()
            .filter_map(|g| g.get("id")?.as_str())
            .find_map(|id| id.strip_prefix(scheme)?.strip_prefix("://"))
    };
    Some(ListItem {
        media,
        title: row.get("title")?.as_str()?.trim().to_owned(),
        year: row
            .get("year")
            .and_then(Value::as_u64)
            .and_then(|y| u32::try_from(y).ok()),
        imdb: guid("imdb").and_then(imdb_id),
        tmdb: guid("tmdb").and_then(|id| id.parse().ok()),
        tvdb: guid("tvdb").and_then(|id| id.parse().ok()),
        anilist: None,
        request: None,
        is_4k: false,
        media_id: None,
        requested_by: None,
        season: None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_row_gives_its_ids_from_the_guid_list() {
        let row = json!({"type":"show","title":" Show ","year":2020,
            "Guid":[{"id":"imdb://tt0944947"},{"id":"tmdb://1399"},{"id":"tvdb://121361"}]});
        let item = item(&row).expect("a show");
        assert_eq!(item.media, Media::Show);
        assert_eq!(item.title, "Show");
        assert_eq!(item.imdb.as_deref(), Some("tt0944947"));
        assert_eq!(
            (item.tmdb, item.tvdb, item.year),
            (Some(1399), Some(121_361), Some(2020))
        );
    }

    #[test]
    fn other_kinds_and_untitled_rows_are_left_out() {
        assert!(item(&json!({"type":"episode","title":"x"})).is_none());
        assert!(item(&json!({"type":"movie"})).is_none());
        let bare = item(&json!({"type":"movie","title":"Bare"})).expect("a movie");
        assert_eq!(bare.key(), None);
    }
}
