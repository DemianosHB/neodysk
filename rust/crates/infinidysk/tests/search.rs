//! The v1-fork search routes: `api/search-indexers`, `adapters/newznab/{token}/api`,
//! `adapters/addon/{token}/manifest.json` (auth, CORS, caps/feed XML, dedupe + ordering).
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use infinidysk::auth::Auth;
use infinidysk::config::ConfigStore;
use infinidysk::forkctx::AppForkContext;
use infinidysk::search;
use infinidysk::titles::Titles;
use infinidysk_core::ItemId;
use infinidysk_db::Db;
use infinidysk_forkapi::search::Search;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tower::ServiceExt;

struct Reply {
    code: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn send(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)]) -> Reply {
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let code = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        code,
        headers,
        body,
    }
}

/// Minimal loopback Newznab server: replies with the given RSS body, records targets.
async fn newznab_server(body: &'static str) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let t = targets.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let t = t.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let target = head
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                t.lock().unwrap().push(target);
                let out = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(out.as_bytes()).await;
            });
        }
    });
    (addr, targets)
}

const RSS: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>"#,
    r#"<item><title>Dune.2024.2160p.WEB-DL</title><guid>g1</guid><link>http://nzb.example/dune.nzb</link><pubDate>Fri, 09 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://nzb.example/dune.nzb" length="5000"/><newznab:attr name="grabs" value="9"/></item>"#,
    r#"<item><title>Dune.1984.1080p.BluRay</title><guid>g2</guid><link>http://nzb.example/dune84.nzb</link><pubDate>Thu, 08 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://nzb.example/dune84.nzb" length="3000"/><newznab:attr name="grabs" value="3"/></item>"#,
    r#"</channel></rss>"#
);

async fn build_app(indexer_url: &str, profiles_json: &str) -> Router {
    build_app_with_state(indexer_url, profiles_json).await.0
}

/// [`build_app`] plus the state handle, for tests that inspect service internals.
async fn build_app_with_state(indexer_url: &str, profiles_json: &str) -> (Router, Arc<Search>) {
    let indexers = format!(r#"[{{"name":"a","url":"{indexer_url}","apiKey":"k","enabled":true}}]"#);
    build_app_with_indexers(&indexers, profiles_json).await
}

/// [`build_app`] with the indexer list spelled out, for tests that need several indexers.
async fn build_app_with_indexers(
    indexers_json: &str,
    profiles_json: &str,
) -> (Router, Arc<Search>) {
    build_app_with_env(indexers_json, profiles_json, &[]).await
}

/// [`build_app_with_indexers`] with more environment settings.
async fn build_app_with_env(
    indexers_json: &str,
    profiles_json: &str,
    more_env: &[(&str, &str)],
) -> (Router, Arc<Search>) {
    build_app_with_titles(indexers_json, profiles_json, more_env, None).await
}

/// [`build_app_with_env`] with the TMDB client the title catalog asks.
async fn build_app_with_titles(
    indexers_json: &str,
    profiles_json: &str,
    more_env: &[(&str, &str)],
    titles: Option<Arc<Titles>>,
) -> (Router, Arc<Search>) {
    let path = std::env::temp_dir().join(format!("infinidysk-search-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let env = [
        (
            "INFINIDYSK__AUTH__API_KEY".to_owned(),
            "adminkey".to_owned(),
        ),
        (
            "INFINIDYSK__AUTH__SESSION_KEY".to_owned(),
            "signing".to_owned(),
        ),
        ("INFINIDYSK__SAB__API_KEY".to_owned(), "sabkey".to_owned()),
        (
            "INFINIDYSK__SEARCH__RESOLVERS_ENABLED".to_owned(),
            "false".to_owned(),
        ),
        (
            "INFINIDYSK__INDEXERS__INDEXERS".to_owned(),
            indexers_json.to_owned(),
        ),
        (
            "INFINIDYSK__PROFILES__PROFILES".to_owned(),
            profiles_json.to_owned(),
        ),
    ];
    let mut env = env.to_vec();
    env.extend(
        more_env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone()).unwrap(),
    );
    let auth = Arc::new(Auth::load(db.clone(), Arc::clone(&config)).await.unwrap());
    let settings = config.read().await.settings().clone();
    let service = Arc::new(search::service_from_settings(&settings));
    // #316: the addon profile picks persist, so the tests install the database like the app.
    service.install_db(db, jiff::Span::new().hours(24));
    let ctx = Arc::new(AppForkContext::new(
        config,
        auth,
        Arc::clone(&service),
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        notifier,
    ));
    if let Some(titles) = titles {
        ctx.set_titles(titles);
    }
    let state = infinidysk_forkapi::search::build_with_service(ctx, service);
    (
        infinidysk_forkapi::search::router(Arc::clone(&state)),
        state,
    )
}

const PROFILES: &str = r#"[{"token":"tok","name":"My Profile"}]"#;

#[tokio::test]
async fn manifest_requires_known_token_and_addon_adapter_with_cors() {
    let (addr, _t) = newznab_server(RSS).await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    let r = send(&app, "OPTIONS", "/adapters/addon/tok/manifest.json", &[]).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert_eq!(
        r.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
        "*"
    );
    assert_eq!(
        r.headers.get(header::CACHE_CONTROL).unwrap(),
        "no-store, no-cache, must-revalidate"
    );

    let r = send(&app, "GET", "/adapters/addon/nope/manifest.json", &[]).await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);

    let r = send(&app, "GET", "/adapters/addon/tok/manifest.json", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    let m = r.json();
    assert_eq!(m["id"], "nzbdav.profile.tok");
    assert_eq!(m["name"], "My Profile");
    assert_eq!(
        m["description"],
        "Playable Usenet streams and a searchable catalog from this neodysk search profile's \
         configured indexers."
    );
    assert_eq!(
        m["resources"],
        serde_json::json!(["stream", "subtitles", "catalog"])
    );
    assert_eq!(m["types"], serde_json::json!(["movie", "series"]));
    assert_eq!(
        m["idPrefixes"],
        serde_json::json!(["tt", "tmdb", "tvdb", "kitsu", "mal", "anilist", "search"])
    );
    // #318: one searchable catalog per profile token, for both types, with `search` and
    // `skip` as its optional extras.
    let catalogs = m["catalogs"].as_array().unwrap();
    assert_eq!(catalogs.len(), 2);
    for (catalog, catalog_type) in catalogs.iter().zip(["movie", "series"]) {
        assert_eq!(catalog["type"], catalog_type);
        assert_eq!(catalog["id"], "neodysk-tok");
        assert!(
            catalog["name"]
                .as_str()
                .is_some_and(|n| n.contains("My Profile"))
        );
        assert_eq!(
            catalog["extra"],
            serde_json::json!([
                {"name": "search", "isRequired": false},
                {"name": "skip", "isRequired": false}
            ])
        );
    }
    // #316: the configure page exists for every profile; only the profile's own opt-in
    // makes Stremio show it while installing.
    assert_eq!(m["behaviorHints"]["configurable"], true);
    assert_eq!(m["behaviorHints"]["configurationRequired"], false);
    assert!(m["version"].as_str().is_some_and(|v| !v.is_empty()));

    // A profile that enables only the newznab adapter must 404 the addon manifest.
    let app2 = build_app(
        &format!("http://{addr}/api"),
        r#"[{"token":"tok","name":"P","enabledAdapters":["newznab"]}]"#,
    )
    .await;
    let r = send(&app2, "GET", "/adapters/addon/tok/manifest.json", &[]).await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
    let r = send(&app2, "GET", "/adapters/newznab/tok/api?t=caps", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
}

#[tokio::test]
async fn catalog_route_searches_the_profile_indexers() {
    let (addr, targets) = newznab_server(RSS).await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    // CORS preflight, like the other addon resources.
    let r = send(
        &app,
        "OPTIONS",
        "/adapters/addon/tok/catalog/movie/neodysk-tok/search=dune.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert_eq!(
        r.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
        "*"
    );

    // The query reaches the indexers as a movie search; every release is one meta.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/catalog/movie/neodysk-tok/search=dune.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let metas = r.json()["metas"].as_array().cloned().unwrap();
    assert_eq!(metas.len(), 2);
    assert_eq!(metas[0]["name"], "Dune.2024.2160p.WEB-DL");
    assert_eq!(metas[0]["type"], "movie");
    // The meta id carries the query, so the stream route can resolve it later.
    assert_eq!(metas[0]["id"], "search:dune");
    assert_eq!(metas[1]["id"], "search:dune|1");
    assert_eq!(metas[0]["posterShape"], "regular");
    let description = metas[0]["description"].as_str().unwrap();
    assert!(description.contains("💾 4.88 KB"), "{description}");
    assert!(description.contains("4K"), "{description}");
    assert!(description.contains("🌐 a"), "{description}");
    let recorded = targets.lock().unwrap().clone();
    assert!(recorded[0].contains("t=movie"), "{}", recorded[0]);
    assert!(recorded[0].contains("q=dune"), "{}", recorded[0]);
    assert!(recorded[0].contains("cat=2000"), "{}", recorded[0]);
    // The catalog itself starts no preflight, so it never touches the providers.
    assert_eq!(recorded.len(), 1);

    // `skip` pages the same list; ids keep the tile index of the full list.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/catalog/movie/neodysk-tok/search=dune&skip=1.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let metas = r.json()["metas"].as_array().cloned().unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0]["id"], "search:dune|1");

    // Series searches use the tv category and a query the addon asked for.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/catalog/series/neodysk-tok/search=dune.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["metas"][0]["type"], "series");
    let recorded = targets.lock().unwrap().clone();
    let series_query = recorded.last().unwrap().clone();
    assert!(series_query.contains("t=tvsearch"), "{series_query}");
    assert!(series_query.contains("cat=5000"), "{series_query}");

    // Without a query the catalog lists nothing (browsing it would search without a term).
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/catalog/movie/neodysk-tok.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(r.json()["metas"], serde_json::json!([]));

    // Unknown token, foreign catalog id, foreign type and a missing `.json` are 404s.
    for uri in [
        "/adapters/addon/nope/catalog/movie/neodysk-nope/search=dune.json",
        "/adapters/addon/tok/catalog/movie/other/search=dune.json",
        "/adapters/addon/tok/catalog/channel/neodysk-tok/search=dune.json",
        "/adapters/addon/tok/catalog/movie/neodysk-tok/search=dune",
    ] {
        let r = send(&app, "GET", uri, &[]).await;
        assert_eq!(r.code, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn search_indexers_requires_api_key_and_dedupes_sorts() {
    let (addr, targets) = newznab_server(RSS).await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    // No key -> 401.
    let r = send(&app, "GET", "/api/search-indexers?q=dune", &[]).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);

    // Missing q -> 400.
    let r = send(&app, "GET", "/api/search-indexers?apikey=sabkey", &[]).await;
    assert_eq!(r.code, StatusCode::BAD_REQUEST);

    // SAB-style query apikey works; results sorted by posted desc, indexer status present.
    let r = send(
        &app,
        "GET",
        "/api/search-indexers?q=dune&apikey=sabkey&limit=9999",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let body = r.json();
    assert_eq!(body["status"], true);
    assert_eq!(body["indexers"][0]["name"], "a");
    assert_eq!(body["indexers"][0]["ok"], true);
    assert_eq!(body["indexers"][0]["resultCount"], 2);
    let titles: Vec<&str> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Dune.2024.2160p.WEB-DL", "Dune.1984.1080p.BluRay"]);
    // limit clamped to 100 max but the indexer got t=search&q=dune&limit=100.
    let recorded = targets.lock().unwrap().clone();
    assert!(recorded[0].contains("t=search"), "{}", recorded[0]);
    assert!(recorded[0].contains("limit=100"), "{}", recorded[0]);
    assert!(recorded[0].contains("apikey=k"), "{}", recorded[0]);

    // Admin key via header also works.
    let r = send(
        &app,
        "GET",
        "/api/search-indexers?q=dune",
        &[("x-api-key", "adminkey")],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
}

#[tokio::test]
async fn search_indexers_reports_enriched_format_error_for_non_xml_answer() {
    // A 200 answer that is not XML (login page, SPA shell, garbled feed) must surface the
    // safe response metadata in the per-indexer error — never the URL, key, or body.
    let (addr, _targets) = newznab_server("<!DOCTYPE html><html><body>login</body></html>").await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    let r = send(&app, "GET", "/api/search-indexers?q=x&apikey=sabkey", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    let body = r.json();
    let status = &body["indexers"][0];
    assert_eq!(status["name"], "a");
    assert_eq!(status["ok"], false);
    let err = status["error"].as_str().unwrap();
    assert!(
        err.starts_with("Indexer returned invalid XML (HTTP 200, content-type none, "),
        "{err}"
    );
    assert!(err.contains("XML error at byte offset "), "{err}");
    assert!(!err.contains("apikey"), "{err}");
    assert!(!err.contains("login"), "{err}");
}

#[tokio::test]
async fn search_indexers_passes_newznab_protocol_error_through() {
    let (addr, _targets) = newznab_server(
        r#"<?xml version="1.0"?><error code="100" description="Missing parameter"/>"#,
    )
    .await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    let r = send(&app, "GET", "/api/search-indexers?q=x&apikey=sabkey", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    let status = &r.json()["indexers"][0];
    assert_eq!(status["ok"], false);
    assert_eq!(status["error"], "[100] Missing parameter");
}

#[tokio::test]
async fn newznab_adapter_serves_caps_and_movie_feed_with_play_tokens() {
    let (addr, _targets) = newznab_server(RSS).await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    // Unknown token -> 404.
    let r = send(&app, "GET", "/adapters/newznab/nope/api?t=caps", &[]).await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);

    // caps advertises the limit.
    let r = send(&app, "GET", "/adapters/newznab/tok/api?t=caps", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(
        r.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/xml; charset=utf-8"
    );
    let xml = r.text();
    assert!(
        xml.contains(r#"<limits max="100" default="100"/>"#),
        "{xml}"
    );
    assert!(xml.contains(r#"<tv-search available="yes" supportedParams="imdbid,season,ep"/>"#));

    // t=movie with an imdb id runs the profile search and returns a feed with play-token links.
    let r = send(
        &app,
        "GET",
        "/adapters/newznab/tok/api?t=movie&imdbid=0133093",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let xml = r.text();
    assert!(
        xml.contains("<newznab:response offset=\"0\" total=\"2\"/>"),
        "{xml}"
    );
    assert!(xml.contains("Dune.2024.2160p.WEB-DL"), "{xml}");
    assert!(xml.contains("/api/search/tok/nzb/"), "{xml}");
    assert!(xml.contains(".nzb\""), "{xml}");

    // Unsupported op -> empty feed.
    let r = send(&app, "GET", "/adapters/newznab/tok/api?t=search&q=x", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    assert!(
        r.text()
            .contains(r#"<newznab:response offset="0" total="0"/>"#)
    );
}

// --- NZB proxy / lookup / failover_order ---

/// Loopback server that answers Newznab search queries with `rss` and `.nzb` fetches
/// with `nzb_body`.
async fn nzb_server(
    rss: impl FnOnce(SocketAddr) -> String,
    nzb_body: &'static str,
) -> (SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rss = rss(addr);
    let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
    let t = targets.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let t = t.clone();
            let rss = rss.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let target = head
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                t.lock().unwrap().push(target.clone());
                let body = if target.to_ascii_lowercase().ends_with(".nzb") {
                    nzb_body.as_bytes().to_vec()
                } else {
                    rss.clone().into_bytes()
                };
                // `403 <xml>` as the NZB body answers the download with that status.
                let (status, body) = match body.split_first_chunk::<4>() {
                    Some((&[a, b, c, b' '], rest)) if a.is_ascii_digit() => (
                        String::from_utf8_lossy(&[a, b, c]).into_owned(),
                        rest.to_vec(),
                    ),
                    _ => ("200".to_owned(), body),
                };
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(out.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    (addr, targets)
}

fn rss_pointing_at(addr: SocketAddr) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>"#,
            r#"<item><title>Dune.2024.2160p.WEB-DL</title><guid>g1</guid><link>http://{addr}/get/dune.nzb</link><pubDate>Fri, 09 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://{addr}/get/dune.nzb" length="5000"/><newznab:attr name="grabs" value="9"/></item>"#,
            r#"</channel></rss>"#
        ),
        addr = addr
    )
}

const NZB_BODY: &str = "<?xml version=\"1.0\"?><nzb><file poster=\"x\" subject=\"Dune\"/></nzb>";

/// Runs a movie search through the newznab adapter and returns the first play token.
async fn first_play_token(app: &Router) -> String {
    let r = send(
        app,
        "GET",
        "/adapters/newznab/tok/api?t=movie&imdbid=0133093",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let xml = r.text();
    let marker = "/api/search/tok/nzb/";
    let start = xml.find(marker).expect("feed has an nzb link") + marker.len();
    let rest = &xml[start..];
    let end = rest.find(".nzb<").expect("token terminated");
    rest[..end].to_owned()
}

/// A Stremio-only profile can fetch the NZB that its own `nzbUrl` stream variant points at
/// (#315): the play listing builds `/api/search/<token>/nzb/<playToken>.nzb`, and the route
/// answers for the `addon` adapter too, not only for `json`/`newznab`.
#[tokio::test]
async fn nzb_proxy_answers_for_an_addon_only_profile() {
    let (addr, _t) = nzb_server(rss_pointing_at, NZB_BODY).await;
    let (app, state) = build_app_with_state(
        &format!("http://{addr}/api"),
        r#"[{"token":"tok","name":"P","enabledAdapters":["addon"]}]"#,
    )
    .await;

    let tokens = state.service.cache().add_group(
        vec![infinidysk_profiles::cache::Candidate {
            indexer_name: "a".into(),
            indexer_user_agent: "ua".into(),
            nzb_url: format!("http://{addr}/get/dune.nzb"),
            title: "<release-name>".into(),
            size: 1000,
            posted: None,
            usenet_date: None,
            poster: None,
            grabs: None,
            password: None,
            proxy_url: None,
            source_indexer_name: None,
            language: None,
            subs: None,
            info_hash: None,
            verified_available: false,
            details_url: None,
            copy_of: None,
        }],
        "movie",
        "tok",
        "tt315",
        jiff::Timestamp::now(),
    );

    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/nzb/{}.nzb", tokens[0]),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.text(), NZB_BODY);
}

#[tokio::test]
async fn nzb_proxy_serves_the_source_nzb_as_attachment_and_expires_tokens() {
    let (addr, targets) = nzb_server(rss_pointing_at, NZB_BODY).await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    let token = first_play_token(&app).await;

    // Unknown token -> 404 with the v1 message.
    let r = send(&app, "GET", "/api/search/tok/nzb/deadbeefdeadbeef.nzb", &[]).await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
    assert_eq!(r.text(), "Link expired. Re-search to refresh.");

    // Token of another profile -> 404.
    let app2 = build_app(
        &format!("http://{addr}/api"),
        r#"[{"token":"other","name":"Other"}]"#,
    )
    .await;
    let r = send(
        &app2,
        "GET",
        &format!("/api/search/other/nzb/{token}.nzb"),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);

    // The real token fetches the NZB from the source indexer.
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/nzb/{token}.nzb"),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(
        r.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/x-nzb"
    );
    assert_eq!(
        r.headers.get(header::CONTENT_DISPOSITION).unwrap(),
        "attachment; filename=\"Dune.2024.2160p.WEB-DL.nzb\""
    );
    assert_eq!(r.text(), NZB_BODY);
    assert!(
        targets
            .lock()
            .unwrap()
            .iter()
            .any(|t| t.to_ascii_lowercase().ends_with("/get/dune.nzb")),
        "the source indexer was fetched: {:?}",
        targets.lock().unwrap()
    );

    // A second fetch is served from the coalescer cache (still one upstream hit).
    let r = send(
        &app,
        "GET",
        &format!("/api/search/tok/nzb/{token}.nzb"),
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(
        targets
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.to_ascii_lowercase().ends_with("/get/dune.nzb"))
            .count(),
        1
    );
}

/// The NZB proxy spends the indexer's download allowance like a play does, so it counts one
/// download hit per transfer: an answer from the fetch cache never reached the indexer.
#[tokio::test]
async fn nzb_proxy_counts_one_download_hit_per_transfer() {
    let (addr, targets) = nzb_server(rss_pointing_at, NZB_BODY).await;
    let (app, state) = build_app_with_state(&format!("http://{addr}/api"), PROFILES).await;
    let uri = format!("/api/search/tok/nzb/{}.nzb", first_play_token(&app).await);
    assert_eq!(download_hits(&state).await, 0, "a search is not a download");

    for _ in 0..2 {
        let r = send(&app, "GET", &uri, &[]).await;
        assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    }

    let transfers = targets
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.starts_with("/get/"))
        .count();
    assert_eq!(transfers, 1);
    assert_eq!(download_hits(&state).await, 1);
}

/// Download hits of indexer `a` in the current window, as the overview reads them.
async fn download_hits(state: &Search) -> i64 {
    let query = infinidysk_profiles::hits::UsageQuery {
        name: "a".into(),
        hit_limit: None,
        download_limit: None,
        reset_hour_utc: None,
    };
    state
        .service
        .hit_tracker()
        .get_usage(&[query], jiff::Timestamp::now())
        .await[0]
        .download_hits
}

#[tokio::test]
async fn lookup_serves_json_results_and_requires_type_and_id() {
    let (addr, _t) = newznab_server(RSS).await;
    let app = build_app(&format!("http://{addr}/api"), PROFILES).await;

    // OPTIONS preflight.
    let r = send(&app, "OPTIONS", "/api/search/tok/lookup", &[]).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert_eq!(
        r.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
        "*"
    );

    // Unknown token -> 404.
    let r = send(
        &app,
        "GET",
        "/api/search/nope/lookup?type=movie&id=tt1",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);

    // Missing type/id -> 400.
    let r = send(&app, "GET", "/api/search/tok/lookup", &[]).await;
    assert_eq!(r.code, StatusCode::BAD_REQUEST);
    assert!(
        r.json()["error"]
            .as_str()
            .is_some_and(|e| e.contains("type and id"))
    );

    // Movie lookup returns candidates with play urls.
    let r = send(
        &app,
        "GET",
        "/api/search/tok/lookup?type=movie&id=tt0133093",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let body = r.json();
    assert_eq!(body["profile"], "My Profile");
    assert_eq!(body["type"], "movie");
    assert_eq!(body["count"], 2);
    let first = &body["results"][0];
    assert_eq!(first["title"], "Dune.2024.2160p.WEB-DL");
    assert_eq!(first["indexer"], "a");
    assert!(
        first["playUrl"]
            .as_str()
            .unwrap()
            .contains("/api/search/tok/play/")
    );
    assert!(
        first["playUrl"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .ends_with(".mkv")
    );

    // Series with season+episode rewrites the id to "tt...:s:e" (visible via a 404 for a
    // malformed id vs. an empty-result 200 for a well-formed one).
    let r = send(
        &app,
        "GET",
        "/api/search/tok/lookup?type=series&id=tt123&season=1&episode=2",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(r.json()["id"], "tt123:1:2");
}

#[tokio::test]
async fn failover_order_reports_matched_streams_and_rejects_empty_body() {
    let (addr, _t) = newznab_server(RSS).await;
    let (app, state) = build_app_with_state(&format!("http://{addr}/api"), PROFILES).await;
    let token = first_play_token(&app).await;

    // OPTIONS preflight allows POST.
    let r = send(&app, "OPTIONS", "/adapters/addon/tok/failover_order", &[]).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert_eq!(
        r.headers.get(header::ACCESS_CONTROL_ALLOW_METHODS).unwrap(),
        "POST, OPTIONS"
    );

    // Unknown token -> 404.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/adapters/addon/nope/failover_order")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"order":["x"]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Empty body -> 400.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/adapters/addon/tok/failover_order")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"streams":[]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], false);

    // A real play token is matched and grouped by (type, id).
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/adapters/addon/tok/failover_order")
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"streams":[{{"name":"x","failoverId":"{token}"}},{{"failoverId":"unknown0000000"}}]}}"#
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["total"], 2);
    assert_eq!(v["matched"], 1);
    assert_eq!(v["unmatched"], 1);
    assert_eq!(v["titles"][0]["type"], "movie");
    assert_eq!(v["titles"][0]["count"], 1);

    // The reported order is now stored.
    let order = state
        .preferred_order
        .get_order("tok", "movie", "tt0133093")
        .expect("reported order stored");
    assert_eq!(order.len(), 1);
}

const TWO_PROFILES: &str = r#"[{"token":"other","name":"Other","indexerNames":["b"]},{"token":"tok","name":"My Profile","indexerNames":["a"]}]"#;

/// `PUT` with a JSON body, like the configure page sends.
async fn put_json(app: &Router, uri: &str, body: &str) -> Reply {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        code,
        headers,
        body,
    }
}

#[tokio::test]
async fn manifest_requires_the_configure_step_only_when_the_profile_opts_in() {
    let (addr, _t) = newznab_server(RSS).await;
    let app = build_app(
        &format!("http://{addr}/api"),
        r#"[{"token":"tok","name":"My Profile","requireAddonConfiguration":true}]"#,
    )
    .await;

    let r = send(&app, "GET", "/adapters/addon/tok/manifest.json", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    let m = r.json();
    assert_eq!(m["behaviorHints"]["configurationRequired"], true);
    assert_eq!(m["behaviorHints"]["configurable"], true);
}

#[tokio::test]
async fn configure_page_lists_the_profiles_and_stores_the_pick() {
    let (addr, _t) = newznab_server(RSS).await;
    let app = build_app(&format!("http://{addr}/api"), TWO_PROFILES).await;

    // CORS preflight, like the other adapter routes.
    let r = send(
        &app,
        "OPTIONS",
        "/adapters/addon/tok/configure/selection",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert_eq!(
        r.headers.get(header::ACCESS_CONTROL_ALLOW_METHODS).unwrap(),
        "GET, PUT, OPTIONS"
    );

    // Every configured profile is offered; nothing is picked yet.
    let r = send(&app, "GET", "/adapters/addon/tok/configure/profiles", &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    let body = r.json();
    assert_eq!(body["selected"], Value::Null);
    let profiles = body["profiles"].as_array().cloned().unwrap();
    let tokens: Vec<&str> = profiles
        .iter()
        .map(|p| p["token"].as_str().unwrap())
        .collect();
    assert_eq!(tokens, ["tok", "other"]);
    assert_eq!(profiles[1]["name"], "Other");
    assert_eq!(profiles[1]["indexerNames"], serde_json::json!(["b"]));

    // The pick is stored and read back.
    let r = put_json(
        &app,
        "/adapters/addon/tok/configure/selection",
        r#"{"token":"other"}"#,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["selected"], "other");
    let r = send(&app, "GET", "/adapters/addon/tok/configure/profiles", &[]).await;
    assert_eq!(r.json()["selected"], "other");

    // An unknown profile is refused, and nothing changes.
    let r = put_json(
        &app,
        "/adapters/addon/tok/configure/selection",
        r#"{"token":"nope"}"#,
    )
    .await;
    assert_eq!(r.code, StatusCode::BAD_REQUEST);
    let r = send(&app, "GET", "/adapters/addon/tok/configure/profiles", &[]).await;
    assert_eq!(r.json()["selected"], "other");

    // Picking the addon's own profile drops the pick, and so does an empty body.
    let r = put_json(
        &app,
        "/adapters/addon/tok/configure/selection",
        r#"{"token":"tok"}"#,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(r.json()["selected"], Value::Null);
    let r = put_json(
        &app,
        "/adapters/addon/tok/configure/selection",
        r#"{"token":"other"}"#,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let r = put_json(&app, "/adapters/addon/tok/configure/selection", "{}").await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(r.json()["selected"], Value::Null);
    let r = send(&app, "GET", "/adapters/addon/tok/configure/profiles", &[]).await;
    assert_eq!(r.json()["selected"], Value::Null);

    // Unknown addon tokens and profiles without the `addon` adapter are 404s.
    let r = send(&app, "GET", "/adapters/addon/nope/configure/profiles", &[]).await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
    let r = put_json(
        &app,
        "/adapters/addon/nope/configure/selection",
        r#"{"token":"other"}"#,
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
    let newznab_only = build_app(
        &format!("http://{addr}/api"),
        r#"[{"token":"tok","name":"P","enabledAdapters":["newznab"]}]"#,
    )
    .await;
    let r = send(
        &newznab_only,
        "GET",
        "/adapters/addon/tok/configure/profiles",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_pick_decides_which_profile_searches_and_keeps_the_addon_token() {
    let (first, first_targets) = newznab_server(RSS).await;
    let (second, second_targets) = newznab_server(RSS).await;
    let indexers = format!(
        r#"[{{"name":"a","url":"http://{first}/api","apiKey":"k","enabled":true}},
        {{"name":"b","url":"http://{second}/api","apiKey":"k","enabled":true}}]"#
    );
    let (app, state) = build_app_with_indexers(&indexers, TWO_PROFILES).await;

    // Nothing configured: the installation searches with its own profile's indexer.
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/catalog/movie/neodysk-tok/search=dune.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(first_targets.lock().unwrap().len(), 1);
    assert!(second_targets.lock().unwrap().is_empty());

    let r = put_json(
        &app,
        "/adapters/addon/tok/configure/selection",
        r#"{"token":"other"}"#,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());

    // The picked profile's indexers answer, and the addon token stays the token of what
    // the search produces (play tokens, the NZB proxy and the failover order key on it).
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/catalog/movie/neodysk-tok/search=dune.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["metas"].as_array().unwrap().len(), 2);
    assert_eq!(first_targets.lock().unwrap().len(), 1);
    assert_eq!(second_targets.lock().unwrap().len(), 1);

    let ct = tokio_util::sync::CancellationToken::new();
    let outcome = state
        .service
        .search_text("tok", "movie", "search:dune", "dune", None, &ct, false)
        .await
        .expect("search runs");
    assert_eq!(outcome.profile_token, "tok");
    assert!(
        !outcome.play_tokens.is_empty(),
        "the search resolved releases"
    );
    // The same search again within the result cache window (#761): no new indexer query.
    assert_eq!(second_targets.lock().unwrap().len(), 1);
    for token in &outcome.play_tokens {
        let entry = state
            .service
            .cache()
            .get(token)
            .expect("play token resolves");
        assert_eq!(entry.profile_token, "tok");
    }

    // A pick that names a profile removed since is ignored instead of breaking the addon.
    state
        .service
        .selections()
        .set("tok", Some("deleted"))
        .await
        .expect("store a stale pick");
    let r = send(
        &app,
        "GET",
        "/adapters/addon/tok/catalog/movie/neodysk-tok/search=dune.json",
        &[],
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    // Back on its own profile, whose first search is still in the result cache (#761).
    assert_eq!(second_targets.lock().unwrap().len(), 1);
    assert_eq!(first_targets.lock().unwrap().len(), 1);
}

/// One person's access token (#794): the adapter and the NZB links it hands out carry that
/// token, revoking it ends that person alone, and the profile token keeps working by default.
#[tokio::test]
async fn an_access_token_opens_the_adapter_and_ends_alone_when_revoked() {
    let (addr, _t) = nzb_server(rss_pointing_at, NZB_BODY).await;
    let (app, state) = build_app_with_state(&format!("http://{addr}/api"), PROFILES).await;
    let access = state.service.access();
    let (anna, anna_secret) = access.create("Anna", "tok", 1).await.unwrap();
    let (_, ben_secret) = access.create("Ben", "tok", 2).await.unwrap();

    // The feed Anna fetches links back through her own token, never the profile's.
    let feed = send(
        &app,
        "GET",
        &format!("/adapters/newznab/{anna_secret}/api?t=movie&imdbid=0133093"),
        &[],
    )
    .await;
    assert_eq!(feed.code, StatusCode::OK, "{}", feed.text());
    let xml = feed.text();
    assert!(
        xml.contains(&format!("/api/search/{anna_secret}/nzb/")),
        "{xml}"
    );
    assert!(!xml.contains("/api/search/tok/"), "{xml}");
    let marker = format!("/api/search/{anna_secret}/nzb/");
    let start = xml.find(&marker).unwrap() + marker.len();
    let play_token = xml[start..start + xml[start..].find(".nzb<").unwrap()].to_owned();
    let manifest = format!("/adapters/addon/{anna_secret}/manifest.json");
    assert_eq!(send(&app, "GET", &manifest, &[]).await.code, StatusCode::OK);

    // Existing installs keep working: the profile token still resolves.
    let by_profile = format!("/api/search/tok/nzb/{play_token}.nzb");
    assert_eq!(
        send(&app, "GET", &by_profile, &[]).await.code,
        StatusCode::OK
    );
    let by_anna = format!("/api/search/{anna_secret}/nzb/{play_token}.nzb");
    assert_eq!(send(&app, "GET", &by_anna, &[]).await.code, StatusCode::OK);

    // Revoking Anna's token ends her URLs, with the same 404 an unknown token gets.
    assert!(access.revoke(anna.id, 3).await.unwrap());
    for uri in [&by_anna, &manifest] {
        assert_eq!(
            send(&app, "GET", uri, &[]).await.code,
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
    let unknown = send(
        &app,
        "GET",
        &by_anna.replace(&anna_secret, "ndaddon_unknown"),
        &[],
    )
    .await;
    assert_eq!(unknown.code, StatusCode::NOT_FOUND);
    let revoked = send(&app, "GET", &by_anna, &[]).await;
    assert_eq!(
        (revoked.code, revoked.text()),
        (unknown.code, unknown.text())
    );
    // Ben's token and the profile token are untouched.
    let by_ben = format!("/api/search/{ben_secret}/nzb/{play_token}.nzb");
    assert_eq!(send(&app, "GET", &by_ben, &[]).await.code, StatusCode::OK);
    assert_eq!(
        send(&app, "GET", &by_profile, &[]).await.code,
        StatusCode::OK
    );
}

/// `addon.require_access_tokens` closes the bare profile token on the addon routes and leaves
/// the access tokens working.
#[tokio::test]
async fn requiring_access_tokens_refuses_the_profile_token() {
    let (addr, _t) = nzb_server(rss_pointing_at, NZB_BODY).await;
    let (app, state) = build_app_with_env(
        &format!(r#"[{{"name":"a","url":"http://{addr}/api","apiKey":"k","enabled":true}}]"#),
        PROFILES,
        &[("INFINIDYSK__ADDON__REQUIRE_ACCESS_TOKENS", "true")],
    )
    .await;
    let (_, secret) = state
        .service
        .access()
        .create("Anna", "tok", 1)
        .await
        .unwrap();
    let by_profile = send(&app, "GET", "/adapters/addon/tok/manifest.json", &[]).await;
    assert_eq!(by_profile.code, StatusCode::NOT_FOUND);
    let by_access = send(
        &app,
        "GET",
        &format!("/adapters/addon/{secret}/manifest.json"),
        &[],
    )
    .await;
    assert_eq!(by_access.code, StatusCode::OK);
}

/// #1139: with `profile`, only its indexers are asked; without it the answer is unchanged.
#[tokio::test]
async fn search_indexers_can_be_narrowed_to_a_profile() {
    let (addr_a, asked_a) = newznab_server(RSS).await;
    let (addr_b, asked_b) = newznab_server(RSS).await;
    let indexers = format!(
        r#"[{{"name":"a","url":"http://{addr_a}/api","apiKey":"k","enabled":true}},
            {{"name":"b","url":"http://{addr_b}/api","apiKey":"k","enabled":true}}]"#
    );
    let (app, _) = build_app_with_indexers(
        &indexers,
        r#"[{"token":"only-b","name":"B","indexerNames":["b"],"qualitySort":"ResolutionAndSource"}]"#,
    )
    .await;
    let get = async |query: &str| {
        let uri = format!("/api/search-indexers?q=dune&apikey=sabkey{query}");
        send(&app, "GET", &uri, &[]).await
    };

    let unknown = get("&profile=nope").await;
    assert_eq!(unknown.code, StatusCode::BAD_REQUEST);
    assert!(asked_a.lock().unwrap().is_empty() && asked_b.lock().unwrap().is_empty());

    let narrowed = get("&profile=only-b").await.json();
    assert_eq!(narrowed["indexers"].as_array().unwrap().len(), 1);
    assert_eq!(narrowed["indexers"][0]["name"], "b");
    assert!(asked_a.lock().unwrap().is_empty());
    assert!(narrowed["results"][0].get("resolution").is_none());

    let plain = get("").await.json();
    assert_eq!(plain["indexers"].as_array().unwrap().len(), 2);
    assert!(plain["results"][0].get("resolution").is_none());

    let parsed = get("&profile=only-b&quality=1").await.json();
    assert_eq!(parsed["results"][0]["resolution"], "2160p");
    assert_eq!(parsed["results"][1]["resolution"], "1080p");
}

#[tokio::test]
async fn a_refused_key_marks_the_indexer_as_failing_without_a_second_request() {
    const REFUSED: &str =
        r#"<?xml version="1.0"?><error code="100" description="Incorrect key sekrit"/>"#;
    let (addr, targets) = newznab_server(REFUSED).await;
    let (app, state) = build_app_with_state(&format!("http://{addr}/api"), PROFILES).await;
    for _ in 0..2 {
        send(
            &app,
            "GET",
            "/api/search/tok/lookup?type=movie&id=tt1375666",
            &[],
        )
        .await;
    }
    let failing = state.service.indexer_health().failing();
    assert_eq!(failing.len(), 1, "{failing:?}");
    assert_eq!(failing[0].indexer, "a");
    assert!(
        !failing[0].reason.contains("sekrit"),
        "{}",
        failing[0].reason
    );
    assert!(
        targets.lock().unwrap().len() <= 2,
        "only the searches themselves"
    );
}

/// #1376: the download path says as much about the indexer as a search does.
#[tokio::test]
async fn a_refused_nzb_download_marks_the_indexer_as_failing() {
    for (answer, failing) in [
        ("401 no", true),
        (
            r#"<?xml version="1.0"?><error code="100" description="no"/>"#,
            true,
        ),
        // A used-up limit is no fault, whatever status is around it.
        (r#"403 <error code="501" description="limit"/>"#, false),
        ("404 gone", false),
        // A login page says nothing at once, and it is no delivered NZB.
        ("<html>sign in</html>", false),
    ] {
        let (addr, _targets) = nzb_server(rss_pointing_at, answer).await;
        let (app, state) = build_app_with_state(&format!("http://{addr}/api"), PROFILES).await;
        let token = first_play_token(&app).await;
        send(
            &app,
            "GET",
            &format!("/api/search/tok/nzb/{token}.nzb"),
            &[],
        )
        .await;
        let marked = state.service.indexer_health().failing();
        assert_eq!(!marked.is_empty(), failing, "{answer}: {marked:?}");
    }
}

/// A loopback TMDB: two movies (one without a poster, one without an `IMDb` id is the
/// third) and one series for every query.
async fn tmdb_stub(status: StatusCode) -> Arc<Titles> {
    use axum::routing::get;
    let hits = r#"{"results":[
        {"id":1,"media_type":"movie","title":"Paper Harbor","release_date":"2031-05-02","poster_path":"/abc.jpg"},
        {"id":2,"media_type":"tv","name":"Glass Meridian","first_air_date":"2030-01-01","poster_path":"/def.jpg"},
        {"id":3,"media_type":"movie","title":"Quiet Lantern"},
        {"id":4,"media_type":"movie","title":"No Number","poster_path":"/ghi.jpg"}]}"#;
    let external = |imdb: &'static str| get(move || async move { imdb });
    let app = Router::new()
        .route(
            "/3/search/multi",
            get(move || async move { (status, hits) }),
        )
        .route(
            "/3/movie/1/external_ids",
            external(r#"{"imdb_id":"tt0000001"}"#),
        )
        .route(
            "/3/tv/2/external_ids",
            external(r#"{"imdb_id":"tt0000002"}"#),
        )
        .route(
            "/3/movie/3/external_ids",
            external(r#"{"imdb_id":"tt0000003"}"#),
        )
        .route("/3/movie/4/external_ids", external(r#"{"imdb_id":null}"#));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Arc::new(Titles::new(
        format!("http://{addr}/3"),
        format!("http://{addr}/img"),
    ))
}

async fn title_app(key: &str, status: StatusCode) -> Router {
    let indexers = r#"[{"name":"a","url":"http://127.0.0.1:9/api","apiKey":"k","enabled":true}]"#;
    build_app_with_titles(
        indexers,
        PROFILES,
        &[("INFINIDYSK__SEARCH__TMDB_API_KEY", key)],
        Some(tmdb_stub(status).await),
    )
    .await
    .0
}

fn catalog_ids(manifest: &Value) -> Vec<(String, String)> {
    manifest["catalogs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["type"].as_str().unwrap().to_owned(),
                c["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_manifest_offers_a_title_catalog_only_with_a_tmdb_key() {
    let path = "/adapters/addon/tok/manifest.json";
    let without = send(&title_app("", StatusCode::OK).await, "GET", path, &[]).await;
    let pairs = |ids: &[&str]| -> Vec<(String, String)> {
        ids.iter()
            .flat_map(|id| ["movie", "series"].map(|t| (t.to_owned(), (*id).to_owned())))
            .collect()
    };
    assert_eq!(catalog_ids(&without.json()), pairs(&["neodysk-tok"]));

    let with = send(&title_app("s3cret", StatusCode::OK).await, "GET", path, &[]).await;
    assert_eq!(
        catalog_ids(&with.json()),
        pairs(&["neodysk-titles-tok", "neodysk-tok"])
    );
    // Required, so no client shows an empty row on its home page.
    let extra = &with.json()["catalogs"][0]["extra"];
    assert_eq!(
        extra,
        &serde_json::json!([{"name":"search","isRequired":true}])
    );
    assert!(!with.text().contains("s3cret"));
}

#[tokio::test]
async fn the_title_catalog_lists_titles_of_the_asked_type_with_imdb_ids() {
    let app = title_app("s3cret", StatusCode::OK).await;
    let path = "/adapters/addon/tok/catalog/movie/neodysk-titles-tok/search=paper.json";
    let r = send(&app, "GET", path, &[]).await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.text());
    let metas = r.json()["metas"].clone();
    let movies = metas.as_array().unwrap();
    // The series is left out, and so is the movie without an IMDb id.
    assert_eq!(movies.len(), 2, "{metas}");
    assert_eq!(movies[0]["id"], "tt0000001");
    assert_eq!(movies[0]["type"], "movie");
    assert_eq!(movies[0]["name"], "Paper Harbor");
    assert_eq!(movies[0]["releaseInfo"], "2031");
    assert_eq!(movies[0]["posterShape"], "poster");
    assert_eq!(
        movies[0]["poster"],
        "https://image.tmdb.org/t/p/w342/abc.jpg"
    );
    assert_eq!(movies[1]["id"], "tt0000003");
    assert!(movies[1]["poster"].as_str().unwrap().ends_with("logo.png"));
    assert!(!r.text().contains("s3cret"));

    let path = "/adapters/addon/tok/catalog/series/neodysk-titles-tok/search=glass.json";
    let series = send(&app, "GET", path, &[]).await;
    assert_eq!(series.json()["metas"][0]["id"], "tt0000002");
    assert_eq!(series.json()["metas"].as_array().unwrap().len(), 1);

    // No second page, and no list without a query.
    for extras in ["search=glass&skip=1", "skip=0"] {
        let path = format!("/adapters/addon/tok/catalog/series/neodysk-titles-tok/{extras}.json");
        let r = send(&app, "GET", &path, &[]).await;
        assert_eq!(r.json(), serde_json::json!({"metas": []}), "{extras}");
    }
}

#[tokio::test]
async fn a_refused_tmdb_key_lists_nothing_and_no_key_means_no_catalog() {
    let path = "/adapters/addon/tok/catalog/movie/neodysk-titles-tok/search=paper.json";
    let refused = title_app("s3cret", StatusCode::UNAUTHORIZED).await;
    let r = send(&refused, "GET", path, &[]).await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(r.json(), serde_json::json!({"metas": []}));

    let off = title_app("", StatusCode::OK).await;
    assert_eq!(
        send(&off, "GET", path, &[]).await.code,
        StatusCode::NOT_FOUND
    );
}

const PATTERN_RSS: &str = concat!(
    r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/"><channel>"#,
    r#"<item><title>Sample.Feature.2024.2160p.WEB-DL</title><guid>g1</guid><link>http://nzb.example/a.nzb</link><pubDate>Fri, 09 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://nzb.example/a.nzb" length="5000"/><newznab:attr name="grabs" value="9"/></item>"#,
    r#"<item><title>Sample.Feature.2024.1080p.BluRay</title><guid>g2</guid><link>http://nzb.example/b.nzb</link><pubDate>Thu, 08 Jan 2026 12:00:00 +0000</pubDate><enclosure url="http://nzb.example/b.nzb" length="3000"/><newznab:attr name="grabs" value="3"/></item>"#,
    r#"</channel></rss>"#
);

/// #1382: a profile's name patterns order the Search page's results, say what matched and
/// leave out what scores below the minimum.
#[tokio::test]
async fn profile_patterns_order_and_explain_the_search_results() {
    let (addr, _t) = newznab_server(PATTERN_RSS).await;
    let indexers =
        format!(r#"[{{"name":"a","url":"http://{addr}/api","apiKey":"k","enabled":true}}]"#);
    let search = |profiles: &'static str| {
        let indexers = indexers.clone();
        async move {
            let (app, _) = build_app_with_indexers(&indexers, profiles).await;
            let r = send(
                &app,
                "GET",
                "/api/search-indexers?q=sample&apikey=sabkey&profile=p",
                &[],
            )
            .await;
            assert_eq!(r.code, StatusCode::OK, "{}", r.text());
            r.json()
        }
    };
    let plain = search(r#"[{"token":"p","name":"P"}]"#).await;
    let titles = |v: &Value| -> Vec<String> {
        v["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let before = titles(&plain);
    assert!(before.len() > 1 && plain["results"][0].get("score").is_none());

    // The last release of the plain list is the one the pattern prefers.
    let last = before.last().unwrap().clone();
    let profiles: &'static str = Box::leak(
        serde_json::json!([{
            "token": "p", "name": "P",
            "rules": {"patterns": [
                {"name": "wanted", "pattern": format!("^{}$", regex_escape(&last)), "score": 10}
            ]}
        }])
        .to_string()
        .into_boxed_str(),
    );
    let scored = search(profiles).await;
    assert_eq!(titles(&scored)[0], last);
    assert_eq!(scored["results"][0]["score"], 10);
    assert_eq!(
        scored["results"][0]["matched"],
        serde_json::json!(["wanted"])
    );
    assert_eq!(scored["results"][1]["score"], 0);

    let minimum: &'static str = Box::leak(
        profiles
            .replace(r#""rules":{"#, r#""rules":{"minScore":1,"#)
            .into_boxed_str(),
    );
    let only = search(minimum).await;
    assert_eq!(titles(&only), [last]);
    assert_eq!(only["leftOut"][0]["reason"]["rule"], "belowScore");
}

/// The characters a release name can hold that a pattern would read otherwise.
fn regex_escape(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let escape = "\\.+*?()|[]{}^$".contains(c);
            escape.then_some('\\').into_iter().chain([c])
        })
        .collect()
}
