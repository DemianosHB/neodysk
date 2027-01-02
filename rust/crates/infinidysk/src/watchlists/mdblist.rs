//! `MDBList`: the items of one list, read with the account's API key.
//!
//! Endpoint and field names follow `MDBList`'s public API as I know it; they are checked
//! against the fake server in the tests, not against `MDBList` (#800: "verify" items). The
//! reader accepts an object with `movies` and `shows`, or a bare array, and the id fields
//! under their usual names, so a small change on their side does not stop it.

use serde_json::Value;

use super::http;
use super::item::{ListItem, Media, SourceError, imdb_id};

pub struct Mdblist<'a> {
    pub base: &'a str,
    pub api_key: &'a str,
}

/// Items per request and requests per run.
const PAGE: u32 = 1000;
const MAX_PAGES: u32 = 3;

impl Mdblist<'_> {
    /// The titles of `list` (`user/name`, or a list id), in the order the service gives them.
    pub async fn items(&self, list: &str) -> Result<Vec<ListItem>, SourceError> {
        let list = list.trim().trim_matches('/');
        if list.is_empty() {
            return Err(SourceError::Failed("No list is set".to_owned()));
        }
        let path = list
            .split('/')
            .map(|part| {
                part.bytes()
                    .map(|b| match b {
                        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                            (b as char).to_string()
                        }
                        _ => format!("%{b:02X}"),
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("/");
        let http_client = http::client(&http::host_of(self.base))?;
        let mut out = Vec::new();
        for page in 0..MAX_PAGES {
            let request = http_client
                .get(format!(
                    "{}/lists/{path}/items",
                    self.base.trim_end_matches('/')
                ))
                .query(&[
                    ("apikey", self.api_key.to_owned()),
                    ("limit", PAGE.to_string()),
                    ("offset", (page * PAGE).to_string()),
                ]);
            let reply = http::send(request).await?;
            if reply.status.as_u16() == 404 {
                return Err(SourceError::Failed(
                    "MDBList does not know that list".to_owned(),
                ));
            }
            if !reply.status.is_success() {
                return Err(http::refusal(&reply, "MDBList list"));
            }
            let value: Value = serde_json::from_slice(&reply.body).map_err(|_| {
                SourceError::Failed("MDBList answered with something unexpected".to_owned())
            })?;
            let raw = match &value {
                Value::Array(all) => all.len(),
                Value::Object(map) => ["movies", "shows"]
                    .iter()
                    .filter_map(|field| map.get(*field).and_then(Value::as_array))
                    .map(Vec::len)
                    .sum(),
                _ => 0,
            };
            out.extend(items(&value));
            // A short or empty page is the last one; rows we drop still count as rows.
            if raw < PAGE as usize {
                break;
            }
        }
        Ok(out)
    }
}

fn items(value: &Value) -> Vec<ListItem> {
    let mut rows: Vec<(Option<Media>, &Value)> = Vec::new();
    match value {
        Value::Array(all) => rows.extend(all.iter().map(|row| (None, row))),
        Value::Object(map) => {
            for (field, media) in [("movies", Media::Movie), ("shows", Media::Show)] {
                if let Some(list) = map.get(field).and_then(Value::as_array) {
                    rows.extend(list.iter().map(|row| (Some(media), row)));
                }
            }
        }
        _ => {}
    }
    rows.into_iter()
        .filter_map(|(media, row)| item(media, row))
        .collect()
}

fn item(media: Option<Media>, row: &Value) -> Option<ListItem> {
    let media = media.or_else(|| match row.get("mediatype").and_then(Value::as_str)? {
        "movie" => Some(Media::Movie),
        "show" => Some(Media::Show),
        _ => None,
    })?;
    let text = |name: &str| row.get(name).and_then(Value::as_str);
    let number = |name: &str| {
        row.get(name)
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
            .filter(|n| *n > 0)
    };
    let ids = row.get("ids");
    let nested = |name: &str| ids.and_then(|ids| ids.get(name));
    Some(ListItem {
        media,
        title: text("title")?.trim().to_owned(),
        year: number("release_year")
            .or_else(|| number("year"))
            .and_then(|y| u32::try_from(y).ok()),
        imdb: text("imdb_id")
            .or_else(|| nested("imdb").and_then(Value::as_str))
            .and_then(imdb_id),
        tmdb: number("tmdb_id")
            .or_else(|| number("tmdbid"))
            .or_else(|| nested("tmdb").and_then(Value::as_u64)),
        tvdb: number("tvdb_id")
            .or_else(|| number("tvdbid"))
            .or_else(|| nested("tvdb").and_then(Value::as_u64)),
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
    fn movies_and_shows_are_read_from_their_arrays() {
        let value = json!({
            "movies": [{"title": "Heat", "release_year": 1995, "imdb_id": "tt0113277", "id": 949}],
            "shows": [{"title": "Dark", "tvdb_id": 334_824, "imdb_id": "tt5753856"}],
        });
        let all = items(&value);
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].media, all[0].year), (Media::Movie, Some(1995)));
        assert_eq!(all[1].tvdb, Some(334_824));
    }

    #[test]
    fn a_bare_array_needs_the_media_type_on_each_row() {
        let value = json!([
            {"title": "A", "mediatype": "movie", "imdb_id": "tt1"},
            {"title": "B", "imdb_id": "tt2"},
            {"title": "C", "mediatype": "show", "ids": {"tmdb": 5}},
        ]);
        let all = items(&value);
        assert_eq!(all.len(), 2);
        assert_eq!((all[1].media, all[1].tmdb), (Media::Show, Some(5)));
    }

    #[test]
    fn a_row_without_a_title_is_dropped() {
        assert_eq!(items(&json!({"movies": [{"imdb_id": "tt1"}]})).len(), 0);
    }
}
