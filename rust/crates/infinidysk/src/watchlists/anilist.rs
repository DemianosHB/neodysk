//! `AniList`: the "Planning" anime list of one user, read by user name as its API
//! documentation states (docs.anilist.co). Public lists need no login.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::http;
use super::item::{ListItem, Media, SourceError};

const QUERY: &str = "query ($name: String, $chunk: Int) { MediaListCollection(userName: $name, \
    type: ANIME, status: PLANNING, chunk: $chunk, perChunk: 500) { hasNextChunk lists { \
    entries { media { id format seasonYear title { romaji english } } } } } }";

/// `AniList` returns at most 11,000 entries of a list, 500 a chunk.
const MAX_CHUNKS: u32 = 22;

pub struct Anilist<'a> {
    pub base: &'a str,
}

impl Anilist<'_> {
    pub async fn items(&self, user: &str) -> Result<Vec<ListItem>, SourceError> {
        let client = http::client(&http::host_of(self.base))?;
        // A title can be on a custom list as well.
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for chunk in 1..=MAX_CHUNKS {
            let request = client
                .post(self.base)
                .json(&json!({ "query": QUERY, "variables": { "name": user, "chunk": chunk } }));
            let collection = read(request).await?;
            let lists = collection["lists"].as_array().ok_or_else(unexpected)?;
            out.extend(
                lists
                    .iter()
                    .filter_map(|list| list["entries"].as_array())
                    .flatten()
                    .filter_map(|entry| item(&entry["media"]))
                    .filter(|item| seen.insert(item.anilist)),
            );
            if collection["hasNextChunk"] != true {
                break;
            }
        }
        Ok(out)
    }
}

/// One answer's `MediaListCollection`.
async fn read(request: reqwest::RequestBuilder) -> Result<Value, SourceError> {
    let reply = http::send(request).await?;
    if reply.status.as_u16() == 404 {
        return Err(SourceError::Failed(
            "AniList does not know that user, or the list is private".to_owned(),
        ));
    }
    if !reply.status.is_success() {
        // There is no login to renew, so 403 is only a refusal.
        return Err(match reply.status.as_u16() {
            429 => http::refusal(&reply, "AniList"),
            code => SourceError::Failed(format!("AniList: the service answered HTTP {code}")),
        });
    }
    let mut value: Value = serde_json::from_slice(&reply.body).map_err(|_| unexpected())?;
    Ok(value["data"]["MediaListCollection"].take())
}

fn unexpected() -> SourceError {
    SourceError::Failed("AniList answered with something unexpected".to_owned())
}

fn item(media: &Value) -> Option<ListItem> {
    if media["format"] == "MUSIC" {
        return None;
    }
    let text = |name: &str| media["title"][name].as_str();
    Some(ListItem {
        media: if media["format"] == "MOVIE" {
            Media::Movie
        } else {
            Media::Show
        },
        title: text("english")
            .or_else(|| text("romaji"))?
            .trim()
            .to_owned(),
        year: media["seasonYear"]
            .as_u64()
            .and_then(|y| u32::try_from(y).ok()),
        imdb: None,
        tmdb: None,
        tvdb: None,
        anilist: Some(media["id"].as_u64()?),
        request: None,
        is_4k: false,
        media_id: None,
        requested_by: None,
        season: None,
    })
}
