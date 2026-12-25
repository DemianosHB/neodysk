//! Easynews as a search source (#1262). Experimental: the protocol was read from a public
//! client and is tested against a stub only.
//!
//! An indexer entry with a `username` is an Easynews account, `apiKey` being its password.
//! A search result links to the NZB endpoint with the file to build in the query;
//! `infinidysk-http` turns that link into the `POST` Easynews expects, so no credential is
//! part of a link.

use jiff::Timestamp;
use reqwest::Url;
use serde_json::Value;

use infinidysk_search::result::SearchResult;

use crate::Error;

const VIDEO: [&str; 11] = [
    "mkv", "mp4", "m4v", "avi", "ts", "mov", "wmv", "mpg", "mpeg", "flv", "webm",
];
/// A "sample" smaller than this is a preview, not the release.
const SAMPLE_BYTES: i64 = 200_000_000;
/// Anything smaller is not a film or an episode.
const MIN_BYTES: i64 = 20_000_000;

/// The free text for a title search, from Newznab-style parameters. `None` without `q`:
/// Easynews has no lookup by id.
pub fn search_text(params: &[(&str, &str)]) -> Option<String> {
    let get = |name: &str| params.iter().find(|(k, _)| *k == name).map(|(_, v)| *v);
    let q = get("q").map(str::trim).filter(|q| !q.is_empty())?;
    let number = |name: &str| get(name).and_then(|v| v.parse::<u32>().ok());
    Some(match (number("season"), number("ep")) {
        (Some(s), Some(e)) => format!("{q} S{s:02}E{e:02}"),
        (Some(s), None) => format!("{q} S{s:02}"),
        _ => q.to_owned(),
    })
}

/// The search address for `text` below `base`.
pub fn search_url(base: &str, text: &str, limit: u32) -> Result<Url, Error> {
    let mut url = endpoint(base, "2.0/search/solr-search/")?;
    url.query_pairs_mut()
        .append_pair("fly", "2")
        .append_pair("sb", "1")
        .append_pair("pno", "1")
        .append_pair("pby", &limit.clamp(1, 250).to_string())
        .append_pair("u", "1")
        .append_pair("chxu", "1")
        .append_pair("chxgx", "1")
        .append_pair("st", "basic")
        .append_pair("gps", text)
        .append_pair("vv", "1")
        .append_pair("safeO", "0")
        .append_pair("s1", "relevance")
        .append_pair("s1d", "-")
        .append_pair("fty[]", "VIDEO");
    Ok(url)
}

fn endpoint(base: &str, path: &str) -> Result<Url, Error> {
    let mut base = Url::parse(base).map_err(|_| Error::InvalidBaseUrl)?;
    if !base.path().ends_with('/') {
        let with_slash = format!("{}/", base.path());
        base.set_path(&with_slash);
    }
    base.join(path).map_err(|_| Error::InvalidBaseUrl)
}

/// The usable videos of a search answer. Protected, infected, sample and tiny files are
/// left out.
pub fn parse(base: &str, body: &[u8]) -> Option<Vec<SearchResult>> {
    let answer: Value = serde_json::from_slice(body).ok()?;
    let data = answer.get("data")?.as_array()?;
    Some(data.iter().filter_map(|hit| result(base, hit)).collect())
}

/// The first of `keys` the hit has, as text. Easynews names fields and also numbers them.
fn text(hit: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| match hit.get(key)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn set(hit: &Value, key: &str) -> bool {
    match hit.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64() != Some(0),
        Some(Value::String(s)) => !s.is_empty() && s != "0",
        Some(_) => true,
    }
}

fn result(base: &str, hit: &Value) -> Option<SearchResult> {
    if ["passwd", "password", "virus"].iter().any(|k| set(hit, k)) {
        return None;
    }
    let hash = text(hit, &["hash", "0", "id"])?;
    let name = text(hit, &["filename", "10"])?;
    let dotted = text(hit, &["ext", "extension", "11"])?;
    let ext = dotted.trim_start_matches('.').to_ascii_lowercase();
    if !VIDEO.contains(&ext.as_str()) {
        return None;
    }
    let size: i64 = text(hit, &["rawSize", "size", "Length", "length"])?
        .parse()
        .ok()?;
    let sample = name.to_ascii_lowercase().contains("sample") && size < SAMPLE_BYTES;
    if size < MIN_BYTES || sample {
        return None;
    }

    let mut url = endpoint(base, "2.0/api/dl-nzb").ok()?;
    url.query_pairs_mut()
        .append_pair("hash", &hash)
        .append_pair("name", &name)
        .append_pair("ext", &dotted);
    if let Some(sig) = text(hit, &["sig"]) {
        url.query_pairs_mut().append_pair("sig", &sig);
    }
    let posted = text(hit, &["ts", "timestamp"])
        .and_then(|t| t.parse().ok())
        .and_then(|t| Timestamp::from_second(t).ok());
    Some(SearchResult {
        title: name,
        guid: hash,
        nzb_url: url.into(),
        size,
        posted,
        usenet_date: posted,
        poster: text(hit, &["poster", "7"]),
        group: text(hit, &["group", "9"]),
        grabs: None,
        comments: None,
        password: None,
        files: Some(1),
        source_indexer_name: None,
        language: None,
        subs: None,
        info_hash: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_search_carries_the_episode() {
        let params = [
            ("t", "tvsearch"),
            ("q", "Title"),
            ("season", "1"),
            ("ep", "2"),
        ];
        assert_eq!(search_text(&params).as_deref(), Some("Title S01E02"));
        assert_eq!(search_text(&[("t", "movie"), ("imdbid", "1")]), None);
    }

    #[test]
    fn only_usable_videos_become_results() {
        let body = br#"{"data":[
            {"0":"aaa","10":"Title.2024.1080p","11":".mkv","rawSize":900000000,"sig":"s=1","ts":1700000000},
            {"0":"bbb","10":"Title.2024","11":".rar","rawSize":900000000},
            {"0":"ccc","10":"Title.2024.sample","11":".mkv","rawSize":50000000},
            {"0":"ddd","10":"Title.2024","11":".mkv","rawSize":900000000,"passwd":true},
            {"0":"eee","10":"Title.2024","11":".mkv","rawSize":900000000,"virus":1},
            {"0":"fff","10":"Title.2024","11":".mkv","rawSize":1000}
        ]}"#;
        let found = parse("http://news.example", body).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Title.2024.1080p");
        assert_eq!(found[0].size, 900_000_000);
        assert_eq!(
            found[0].nzb_url,
            "http://news.example/2.0/api/dl-nzb?hash=aaa&name=Title.2024.1080p&ext=.mkv&sig=s%3D1"
        );
        assert!(parse("http://news.example", b"<html>").is_none());
    }
}
