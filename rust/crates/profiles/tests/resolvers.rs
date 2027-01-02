//! External-ID resolver integration tests against loopback `TVmaze`, `Wikidata`, `Kitsu`
//! and anime-lists stubs: which lookup runs first, what makes a fallback fire, how a result is
//! cached, and that every failure is fail-open. The parsers themselves (and the streaming
//! dataset reader) are unit-tested inside `resolvers.rs`; these tests drive the four
//! resolvers end to end through their public API.

#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use infinidysk_profiles::resolvers::{
    AnimeListResolver, ImdbTitleResolver, ResolverConfig, Resolvers, TmdbIdResolver, TvdbIdResolver,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// One canned reply on the stub.
#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    /// Sent as `content-length` instead of the body's real length.
    declared_length: Option<usize>,
    /// Writes the body in small pieces with a pause between them, so the caller sees
    /// several body chunks instead of one.
    piecewise: bool,
}

impl Reply {
    fn json(value: &Value) -> Self {
        Self::text("application/json", &value.to_string())
    }

    fn text(content_type: &'static str, body: &str) -> Self {
        Self {
            status: 200,
            content_type,
            body: body.as_bytes().to_vec(),
            declared_length: None,
            piecewise: false,
        }
    }

    fn status(status: u16) -> Self {
        Self {
            status,
            content_type: "text/plain",
            body: b"nope".to_vec(),
            declared_length: None,
            piecewise: false,
        }
    }

    fn piecewise(body: &str) -> Self {
        Self {
            piecewise: true,
            ..Self::text("application/json", body)
        }
    }

    /// A body that announces more bytes than [`Reply::status`] would: the dataset loader
    /// reads this as a declared size over its cap.
    fn oversized(declared: usize) -> Self {
        Self {
            declared_length: Some(declared),
            ..Self::text("application/json", "[]")
        }
    }
}

/// Every request target the stub answered, in arrival order.
#[derive(Clone, Default)]
struct Requests(Arc<Mutex<Vec<String>>>);

impl Requests {
    fn record(&self, target: String) {
        self.0.lock().unwrap().push(target);
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn count_matching(&self, needle: &str) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|target| target.contains(needle))
            .count()
    }
}

/// A loopback server answering `routes` (first needle contained in the request target wins,
/// 404 otherwise) and recording every target.
struct Stub {
    base: String,
    requests: Requests,
    cancel: CancellationToken,
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

async fn stub(routes: Vec<(&'static str, Reply)>) -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local addr");
    let cancel = CancellationToken::new();
    let requests = Requests::default();
    let routes = Arc::new(routes);
    let (recorder, ct) = (requests.clone(), cancel.clone());
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                () = ct.cancelled() => break,
                result = listener.accept() => result,
            };
            let Ok((mut sock, _)) = accepted else {
                break;
            };
            let routes = Arc::clone(&routes);
            let recorder = recorder.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    head.extend_from_slice(&chunk[..n]);
                    if head.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let target = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_owned();
                recorder.record(target.clone());
                let reply = routes
                    .iter()
                    .find(|(needle, _)| target.contains(needle))
                    .map_or_else(|| Reply::status(404), |(_, reply)| reply.clone());
                let head = format!(
                    "HTTP/1.1 {} {}\r\ncontent-type: {}\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n",
                    reply.status,
                    reason(reply.status),
                    reply.content_type,
                    reply.declared_length.unwrap_or(reply.body.len())
                );
                if sock.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                if reply.piecewise {
                    for piece in reply.body.chunks(7) {
                        if sock.write_all(piece).await.is_err() {
                            return;
                        }
                        let _ = sock.flush().await;
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                } else {
                    let _ = sock.write_all(&reply.body).await;
                }
            });
        }
    });
    Stub {
        base: format!("http://{addr}"),
        requests,
        cancel,
    }
}

/// Resolver config pointing every base at `stub`. The dataset URL matches no route, so it
/// answers 404 and no resolver ever reaches the real dataset host.
fn config(stub: &Stub) -> ResolverConfig {
    ResolverConfig {
        tvmaze_base: format!("{}/tvmaze", stub.base),
        wikidata_base: format!("{}/sparql", stub.base),
        kitsu_base: format!("{}/kitsu", stub.base),
        anime_lists_url: format!("{}/dataset.json", stub.base),
        enabled: true,
    }
}

fn sparql(bindings: &Value) -> Reply {
    Reply::json(&json!({"results": {"bindings": bindings}}))
}

#[tokio::test]
async fn tvdb_id_comes_from_the_tvmaze_lookup_and_is_cached() {
    let stub = stub(vec![(
        "/lookup/shows?imdb=",
        Reply::json(&json!({"externals": {"thetvdb": 81189}})),
    )])
    .await;
    let resolver = TvdbIdResolver::new(config(&stub));
    let ct = CancellationToken::new();
    assert_eq!(resolver.get_tvdb_id("1234567", &ct).await, Some(81189));
    assert_eq!(
        stub.requests.count_matching("/lookup/shows?imdb=tt1234567"),
        1
    );
    let before = stub.requests.count();
    assert_eq!(resolver.get_tvdb_id("1234567", &ct).await, Some(81189));
    assert_eq!(
        stub.requests.count(),
        before,
        "a positive result must be served from the 24 h cache"
    );
}

#[tokio::test]
async fn tvdb_id_falls_back_to_wikidata_when_tvmaze_knows_no_externals() {
    let stub = stub(vec![
        (
            "/lookup/shows?imdb=",
            Reply::json(&json!({"name": "Sample"})),
        ),
        ("P4835", sparql(&json!([{"tvdb": {"value": "81189"}}]))),
    ])
    .await;
    let resolver = TvdbIdResolver::new(config(&stub));
    let ct = CancellationToken::new();
    assert_eq!(resolver.get_tvdb_id("1234567", &ct).await, Some(81189));
    assert_eq!(stub.requests.count_matching("P4835"), 1);
}

#[tokio::test]
async fn tvdb_id_falls_back_to_the_title_and_year_search() {
    let stub = stub(vec![
        ("/lookup/shows?imdb=", Reply::status(404)),
        ("P4835", sparql(&json!([]))),
        (
            "P580",
            sparql(&json!([{"label": {"value": "Sample Show"}, "date": {"value": "2011-04-17T00:00:00Z"}}])),
        ),
        (
            "/singlesearch/shows",
            Reply::json(&json!({
                "name": "Sample Show",
                "premiered": "2011-04-17",
                "externals": {"thetvdb": 81189}
            })),
        ),
    ])
    .await;
    let resolver = TvdbIdResolver::new(config(&stub));
    let ct = CancellationToken::new();
    assert_eq!(resolver.get_tvdb_id("1234567", &ct).await, Some(81189));
    assert_eq!(
        stub.requests
            .count_matching("/singlesearch/shows?q=Sample%20Show"),
        1
    );
}

#[tokio::test]
async fn the_title_search_rejects_another_name_or_a_distant_year() {
    let ct = CancellationToken::new();
    let name_mismatch = stub(vec![
        ("/lookup/shows?imdb=", Reply::status(404)),
        ("P4835", sparql(&json!([]))),
        (
            "P580",
            sparql(&json!([{"label": {"value": "Sample Show"}, "date": {"value": "2011-04-17T00:00:00Z"}}])),
        ),
        (
            "/singlesearch/shows",
            Reply::json(&json!({
                "name": "Another Show",
                "premiered": "2011-04-17",
                "externals": {"thetvdb": 81189}
            })),
        ),
    ])
    .await;
    let resolver = TvdbIdResolver::new(config(&name_mismatch));
    assert_eq!(
        resolver.get_tvdb_id("1234567", &ct).await,
        None,
        "a different title must not resolve"
    );

    let year_mismatch = stub(vec![
        ("/lookup/shows?imdb=", Reply::status(404)),
        ("P4835", sparql(&json!([]))),
        (
            "P580",
            sparql(&json!([{"label": {"value": "Sample Show"}, "date": {"value": "2011-04-17T00:00:00Z"}}])),
        ),
        (
            "/singlesearch/shows",
            Reply::json(&json!({
                "name": "Sample Show",
                "premiered": "2019-01-06",
                "externals": {"thetvdb": 81189}
            })),
        ),
    ])
    .await;
    let resolver = TvdbIdResolver::new(config(&year_mismatch));
    assert_eq!(
        resolver.get_tvdb_id("1234567", &ct).await,
        None,
        "a premiere more than a year off must not resolve"
    );
    assert_eq!(
        year_mismatch.requests.count_matching("/singlesearch/shows"),
        1
    );
}

#[tokio::test]
async fn series_titles_come_from_tvmaze_with_a_wikidata_fallback() {
    let ct = CancellationToken::new();
    let by_imdb = stub(vec![(
        "/lookup/shows?imdb=",
        Reply::json(&json!({"name": "Sample Show"})),
    )])
    .await;
    let resolver = ImdbTitleResolver::new(config(&by_imdb));
    assert_eq!(
        resolver
            .get_title("series", Some("1234567"), None, &ct)
            .await
            .as_deref(),
        Some("Sample Show")
    );
    let metadata = resolver
        .get_metadata("series", Some("1234567"), None, &ct)
        .await
        .expect("metadata");
    assert_eq!(
        metadata.year, None,
        "series years stay out of the movie year gate"
    );

    let by_tvdb = stub(vec![(
        "/lookup/shows?thetvdb=",
        Reply::json(&json!({"name": "Sample Show"})),
    )])
    .await;
    let resolver = ImdbTitleResolver::new(config(&by_tvdb));
    assert_eq!(
        resolver
            .get_title("series", None, Some(81189), &ct)
            .await
            .as_deref(),
        Some("Sample Show")
    );
    assert_eq!(
        by_tvdb
            .requests
            .count_matching("/lookup/shows?thetvdb=81189"),
        1
    );
    assert!(
        resolver
            .get_title("series", None, None, &ct)
            .await
            .is_none(),
        "without either id there is nothing to look up"
    );

    let wikidata_only = stub(vec![
        ("/lookup/shows", Reply::json(&json!({}))),
        (
            "P577",
            sparql(&json!([{"label": {"value": "Sample Show"}, "date": {"value": "2011-04-17T00:00:00Z"}}])),
        ),
    ])
    .await;
    let resolver = ImdbTitleResolver::new(config(&wikidata_only));
    assert_eq!(
        resolver
            .get_title("series", Some("1234567"), None, &ct)
            .await
            .as_deref(),
        Some("Sample Show"),
        "a nameless tvmaze answer falls back to the wikidata label"
    );
}

#[tokio::test]
async fn movie_titles_and_years_come_from_wikidata() {
    let stub = stub(vec![(
        "P577",
        sparql(&json!([
            {"label": {"value": "Sample Movie"}, "date": {"value": "2021-10-22T00:00:00Z"}},
            {"label": {"value": "  "}, "year": {"value": "2020"}},
        ])),
    )])
    .await;
    let resolver = ImdbTitleResolver::new(config(&stub));
    let ct = CancellationToken::new();
    let metadata = resolver
        .get_metadata("movie", Some("1234567"), None, &ct)
        .await
        .expect("metadata");
    assert_eq!(metadata.title, "Sample Movie");
    assert_eq!(metadata.year, Some(2020));
    assert!(
        resolver
            .get_metadata("movie", None, Some(7), &ct)
            .await
            .is_none(),
        "a movie without imdb digits has no lookup"
    );
    assert!(
        resolver
            .get_metadata("anime", Some("1234567"), None, &ct)
            .await
            .is_none(),
        "unknown content types stay unresolved"
    );
}

#[tokio::test]
async fn tmdb_ids_map_to_imdb_for_movies_and_series() {
    let stub = stub(vec![
        ("P4947", sparql(&json!([{"imdb": {"value": "tt1234567"}}]))),
        ("P4983", sparql(&json!([{"imdb": {"value": "7654321"}}]))),
    ])
    .await;
    let resolver = TmdbIdResolver::new(config(&stub));
    let ct = CancellationToken::new();
    assert_eq!(
        resolver.get_imdb_id("movie", "603", &ct).await.as_deref(),
        Some("tt1234567")
    );
    assert_eq!(
        resolver.get_imdb_id("series", "1399", &ct).await.as_deref(),
        Some("tt7654321"),
        "a bare binding gets the tt prefix"
    );
    assert_eq!(resolver.get_imdb_id("anime", "1", &ct).await, None);
    assert_eq!(
        resolver.get_imdb_id("movie", "not-a-number", &ct).await,
        None
    );
}

#[tokio::test]
async fn a_blank_imdb_binding_stays_unresolved() {
    let stub = stub(vec![(
        "P4947",
        sparql(&json!([{"imdb": {"value": "   "}}])),
    )])
    .await;
    let resolver = TmdbIdResolver::new(config(&stub));
    assert_eq!(
        resolver
            .get_imdb_id("movie", "603", &CancellationToken::new())
            .await,
        None
    );
}

#[tokio::test]
async fn kitsu_ids_map_through_the_anime_endpoint() {
    let stub = stub(vec![(
        "/anime/42",
        Reply::json(&json!({
            "data": {"attributes": {"subtype": "TV", "canonicalTitle": "Sample Anime"}},
            "included": [
                {"type": "mappings", "attributes": {"externalSite": "imdb", "externalId": "1234567"}},
                {"type": "mappings", "attributes": {"externalSite": "thetvdb", "externalId": "456/2"}}
            ]
        })),
    )])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    let ct = CancellationToken::new();
    let mapping = resolvers
        .external
        .resolve("kitsu", 42, &ct)
        .await
        .expect("mapping");
    assert_eq!(mapping.imdb_id.as_deref(), Some("tt1234567"));
    assert_eq!(mapping.tvdb_id, Some(456));
    assert_eq!(mapping.season, 2);
    assert_eq!(mapping.title.as_deref(), Some("Sample Anime"));
    assert!(!mapping.is_movie);
    assert_eq!(
        stub.requests.count_matching("/dataset.json"),
        0,
        "kitsu answered the cross-ids, so the dataset stays untouched"
    );
    let before = stub.requests.count();
    assert!(resolvers.external.resolve("kitsu", 42, &ct).await.is_some());
    assert_eq!(
        stub.requests.count(),
        before,
        "a resolved mapping is served from the cache"
    );
}

#[tokio::test]
async fn mal_and_anilist_ids_resolve_through_the_mapping_lookup() {
    let stub = stub(vec![
        (
            "/mappings?filter",
            Reply::json(&json!({"included": [{"type": "anime", "id": "42"}]})),
        ),
        (
            "/anime/42",
            Reply::json(&json!({
                "data": {"attributes": {"subtype": "movie", "titles": {"en": "Sample Film"}}},
                "included": [
                    {"type": "mappings", "attributes": {"externalSite": "imdb", "externalId": "tt1234567"}}
                ]
            })),
        ),
    ])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    let ct = CancellationToken::new();
    assert_eq!(
        resolvers
            .imdb_for_external_id("series", "mal:21", &ct)
            .await
            .as_deref(),
        Some("tt1234567")
    );
    assert_eq!(
        stub.requests
            .count_matching("externalSite%5D=myanimelist%2Fanime"),
        1
    );
    assert_eq!(
        resolvers
            .imdb_for_external_id("series", "anilist:5", &ct)
            .await
            .as_deref(),
        Some("tt1234567")
    );
    assert_eq!(
        stub.requests
            .count_matching("externalSite%5D=anilist%2Fanime"),
        1
    );
}

#[tokio::test]
async fn an_anilist_id_without_imdb_falls_back_through_its_tvdb_id() {
    let stub = stub(vec![
        (
            "/mappings?filter",
            Reply::json(&json!({"included": [{"type": "anime", "id": "77"}]})),
        ),
        (
            "/anime/77",
            Reply::json(&json!({
                "data": {"attributes": {"subtype": "TV"}},
                "included": [
                    {"type": "mappings", "attributes": {"externalSite": "thetvdb", "externalId": "456"}}
                ]
            })),
        ),
        ("P4835", sparql(&json!([{"imdb": {"value": "1234567"}}]))),
    ])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    assert_eq!(
        resolvers
            .imdb_for_external_id("series", "anilist:5", &CancellationToken::new())
            .await
            .as_deref(),
        Some("tt1234567"),
        "the tvdb id from kitsu is resolved to an imdb id"
    );
    assert_eq!(stub.requests.count_matching("P4835"), 1);
}

#[tokio::test]
async fn the_anime_lists_dataset_fills_in_ids_kitsu_does_not_know() {
    let dataset = json!([
        {"kitsu_id": 42, "tvdb_id": 789, "imdb_id": "tt9999999", "type": "TV", "season": {"tvdb": 2}},
        {"mal_id": 21, "tvdb_id": 790}
    ])
    .to_string();
    let stub = stub(vec![
        (
            "/anime/42",
            Reply::json(&json!({"data": {"attributes": {}}, "included": []})),
        ),
        ("/dataset.json", Reply::piecewise(&dataset)),
    ])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    let mapping = resolvers
        .external
        .resolve("kitsu", 42, &CancellationToken::new())
        .await
        .expect("mapping");
    assert_eq!(mapping.tvdb_id, Some(789));
    assert_eq!(mapping.imdb_id.as_deref(), Some("tt9999999"));
    assert_eq!(
        mapping.season, 2,
        "the dataset's tvdb season wins over kitsu's default"
    );
    assert_eq!(stub.requests.count_matching("/dataset.json"), 1);
}

#[tokio::test]
async fn a_failed_dataset_load_is_throttled() {
    let stub = stub(vec![("/dataset.json", Reply::status(500))]).await;
    let lists = Arc::new(AnimeListResolver::new(format!(
        "{}/dataset.json",
        stub.base
    )));
    let ct = CancellationToken::new();
    assert!(Arc::clone(&lists).lookup("kitsu", 42, &ct).await.is_none());
    assert_eq!(stub.requests.count_matching("/dataset.json"), 1);
    assert!(Arc::clone(&lists).lookup("kitsu", 42, &ct).await.is_none());
    assert_eq!(
        stub.requests.count_matching("/dataset.json"),
        1,
        "the 5 min retry throttle keeps the second lookup off the wire"
    );
}

#[tokio::test]
async fn a_truncated_dataset_is_rejected() {
    let stub = stub(vec![(
        "/dataset.json",
        Reply::text("application/json", r#"[{"kitsu_id": 1, "tvdb_id": 2}"#),
    )])
    .await;
    let lists = Arc::new(AnimeListResolver::new(format!(
        "{}/dataset.json",
        stub.base
    )));
    assert!(
        lists
            .lookup("kitsu", 1, &CancellationToken::new())
            .await
            .is_none()
    );
}

#[tokio::test]
async fn an_oversized_dataset_is_rejected() {
    let stub = stub(vec![("/dataset.json", Reply::oversized(300_000_000))]).await;
    let lists = Arc::new(AnimeListResolver::new(format!(
        "{}/dataset.json",
        stub.base
    )));
    assert!(
        lists
            .lookup("kitsu", 1, &CancellationToken::new())
            .await
            .is_none()
    );
}

#[tokio::test]
async fn an_unreachable_host_fails_open() {
    // A fixed port below the ephemeral range: every `stub()` binds `127.0.0.1:0`, so it
    // can never take this one, and the kernel refuses the connection at once. Binding and
    // dropping a listener instead would race the other tests for the freed port.
    let closed = "http://127.0.0.1:1".to_owned();
    let cfg = ResolverConfig {
        tvmaze_base: closed.clone(),
        wikidata_base: closed.clone(),
        kitsu_base: closed.clone(),
        anime_lists_url: format!("{closed}/dataset.json"),
        enabled: true,
    };
    let resolvers = Resolvers::new(cfg);
    let ct = CancellationToken::new();
    assert_eq!(resolvers.tvdb.get_tvdb_id("1234567", &ct).await, None);
    assert_eq!(resolvers.tmdb.get_imdb_id("movie", "603", &ct).await, None);
    assert!(resolvers.external.resolve("kitsu", 42, &ct).await.is_none());
}

#[tokio::test]
async fn kitsu_mappings_cover_the_tvdb_forms_the_dataset_writes() {
    let stub = stub(vec![
        (
            "/anime/42",
            Reply::json(&json!({
                "data": {"attributes": {"subtype": "TV"}},
                "included": [
                    {"type": "mappings", "attributes": {"externalSite": "thetvdb", "externalId": "456"}},
                    {"type": "mappings", "attributes": {"externalSite": "thetvdb/season", "externalId": "999"}}
                ]
            })),
        ),
        (
            "/anime/43",
            Reply::json(&json!({
                "data": {"attributes": {"subtype": "TV"}},
                "included": [
                    {"type": "mappings", "attributes": {"externalSite": "thetvdb/series", "externalId": "789"}}
                ]
            })),
        ),
    ])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    let ct = CancellationToken::new();
    let without_season = resolvers
        .external
        .resolve("kitsu", 42, &ct)
        .await
        .expect("mapping");
    assert_eq!(without_season.tvdb_id, Some(456));
    assert_eq!(
        without_season.season, 1,
        "a thetvdb/season mapping carries an upstream row id, not a season number"
    );
    let series_fallback = resolvers
        .external
        .resolve("kitsu", 43, &ct)
        .await
        .expect("mapping");
    assert_eq!(series_fallback.tvdb_id, Some(789));
}

#[tokio::test]
async fn a_mapping_lookup_without_an_anime_entry_resolves_to_nothing() {
    let stub = stub(vec![(
        "/mappings?filter",
        Reply::json(&json!({"included": [{"type": "mappings", "id": "9"}]})),
    )])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    assert!(
        resolvers
            .external
            .resolve("mal", 21, &CancellationToken::new())
            .await
            .is_none()
    );
    assert_eq!(
        stub.requests.count_matching("/anime/"),
        0,
        "without an anime id there is no second lookup"
    );
}

#[tokio::test]
async fn a_tvdb_binding_that_already_carries_the_prefix_keeps_it() {
    let stub = stub(vec![(
        "P4835",
        sparql(&json!([{"imdb": {"value": "tt1234567"}}])),
    )])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    let mapping = resolvers
        .external
        .resolve("tvdb", 456, &CancellationToken::new())
        .await
        .expect("mapping");
    assert_eq!(mapping.imdb_id.as_deref(), Some("tt1234567"));
}

#[tokio::test]
async fn the_dataset_keeps_the_kitsu_title_and_season_when_it_has_neither() {
    let dataset = json!([{"kitsu_id": 42, "tvdb_id": 789}]).to_string();
    let stub = stub(vec![
        (
            "/anime/42",
            Reply::json(&json!({
                "data": {"attributes": {"subtype": "TV", "canonicalTitle": "Sample Anime"}},
                "included": []
            })),
        ),
        ("/dataset.json", Reply::piecewise(&dataset)),
    ])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    let mapping = resolvers
        .external
        .resolve("kitsu", 42, &CancellationToken::new())
        .await
        .expect("mapping");
    assert_eq!(mapping.tvdb_id, Some(789));
    assert_eq!(mapping.title.as_deref(), Some("Sample Anime"));
    assert_eq!(
        mapping.season, 1,
        "a dataset row without a tvdb season keeps kitsu's season"
    );
}

#[tokio::test]
async fn concurrent_cold_lookups_share_one_dataset_download() {
    let dataset = json!([{"kitsu_id": 42, "tvdb_id": 789}]).to_string();
    let stub = stub(vec![("/dataset.json", Reply::piecewise(&dataset))]).await;
    let lists = Arc::new(AnimeListResolver::new(format!(
        "{}/dataset.json",
        stub.base
    )));
    let ct = CancellationToken::new();
    let (first, second) = tokio::join!(
        Arc::clone(&lists).lookup("kitsu", 42, &ct),
        Arc::clone(&lists).lookup("kitsu", 42, &ct),
    );
    assert_eq!(first.and_then(|mapping| mapping.tvdb_id), Some(789));
    assert_eq!(second.and_then(|mapping| mapping.tvdb_id), Some(789));
    assert_eq!(
        stub.requests.count_matching("/dataset.json"),
        1,
        "one download serves both lookups"
    );
}

#[tokio::test]
async fn failed_malformed_and_cancelled_lookups_fail_open() {
    let throttled = stub(vec![("/lookup/shows", Reply::status(429))]).await;
    let resolver = TvdbIdResolver::new(config(&throttled));
    let ct = CancellationToken::new();
    assert_eq!(resolver.get_tvdb_id("1234567", &ct).await, None);

    let unavailable = stub(vec![("/lookup/shows", Reply::status(500))]).await;
    let resolver = TvdbIdResolver::new(config(&unavailable));
    assert_eq!(resolver.get_tvdb_id("1234567", &ct).await, None);

    let garbage = stub(vec![(
        "/lookup/shows",
        Reply::text("application/json", "not json"),
    )])
    .await;
    let resolver = TvdbIdResolver::new(config(&garbage));
    assert_eq!(resolver.get_tvdb_id("1234567", &ct).await, None);

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let resolver = TvdbIdResolver::new(config(&throttled));
    assert_eq!(resolver.get_tvdb_id("7654321", &cancelled).await, None);
}

#[tokio::test]
async fn aliases_come_from_kitsu_titles_and_wikidata_labels_in_the_wanted_languages() {
    let stub = stub(vec![
        (
            "/kitsu/anime/9",
            Reply::json(&json!({"data": {"attributes": {
                "canonicalTitle": "Romaji",
                "titles": {"en": "English", "en_jp": "Romaji", "ja_jp": "日本"}
            }}})),
        ),
        (
            "/sparql",
            Reply::json(&json!({"results": {"bindings": [
                {"label": {"value": "Der Film"}},
                {"label": {"value": "Hi\u{1ec7}p"}},
                {"label": {"value": "Фильм"}}
            ]}})),
        ),
    ])
    .await;
    let resolvers = Resolvers::new(config(&stub));
    let ct = CancellationToken::new();
    let found = resolvers
        .aliases
        .aliases("movie", Some("1"), "kitsu:9", &["de".to_owned()], &ct)
        .await;
    // Names in another script than releases use are left out.
    assert_eq!(found, ["Romaji", "English", "Der Film", "Hi\u{1ec7}p"]);
}
