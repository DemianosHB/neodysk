//! Watchtower integration tests: the admin API (`forkapi::watchtower::router`) end to end
//! against SQLite — list sources, wanted items, the mutate actions and catalog discovery —
//! plus the cycle loop pausing while the benchmark gate is held. The handlers are private,
//! so they are exercised through the router. The pure unit tests live in `forkapi`.

#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use infinidysk::auth::Auth;
use infinidysk::config::{AuthMode, ConfigStore, Secret};
use infinidysk_core::gate::BenchmarkGate;
use infinidysk_db::Db;
use infinidysk_db::watchtower::{
    KIND_MANUAL, KIND_STREMIO_CATALOG, KIND_URL_LIST, ListSourceRow, STATE_EXPANDER, STATE_PARKED,
    STATE_READY, STATE_SCOUTING, STATE_UNAVAILABLE, WantedItemRow,
};
use infinidysk_forkapi::watchtower::{self, Watchtower};
use infinidysk_stream::GeometryCache;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

const API_KEY: &str = "watchtower-test-key";

/// A wired watchtower over its own SQLite file, with the admin API key set and the cycle
/// loop stopped, so only the test's own requests touch the database. Dropping it removes
/// the database file and its journals, so a run leaves nothing behind in the temp directory.
struct Harness {
    watchtower: Arc<Watchtower>,
    db: Db,
    path: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut file = self.path.clone().into_os_string();
            file.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(file));
        }
    }
}

async fn harness() -> Harness {
    let path = std::env::temp_dir().join(format!(
        "infinidysk-watchtower-api-{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), std::iter::empty::<(String, String)>())
            .await
            .expect("config"),
    ));
    let mut store = config.write().await;
    let mut settings = store.settings().clone();
    settings.watchtower.enabled = true;
    settings.auth.mode = AuthMode::Required;
    settings.auth.api_key = Secret(API_KEY.to_owned());
    store.save(settings).await.expect("save");
    drop(store);
    let auth = Arc::new(
        Auth::load(db.clone(), Arc::clone(&config))
            .await
            .expect("auth"),
    );
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone())
            .expect("notifier"),
    );
    let service = Arc::new(infinidysk::search::service_from_settings(
        config.read().await.settings(),
    ));
    let fork_ctx_impl = Arc::new(infinidysk::forkctx::AppForkContext::new(
        Arc::clone(&config),
        Arc::clone(&auth),
        Arc::clone(&service),
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        Arc::clone(&notifier),
    ));
    let fork_ctx = fork_ctx_impl.clone() as Arc<dyn infinidysk_forkapi::ForkContext>;
    let search =
        infinidysk_forkapi::search::build_with_service(Arc::clone(&fork_ctx), Arc::clone(&service));
    let warden = infinidysk_forkapi::warden::build(db.clone(), Arc::clone(&fork_ctx));
    let watchtower = watchtower::build(
        fork_ctx,
        db.clone(),
        search,
        Arc::new(GeometryCache::new(Duration::from_secs(60))),
        warden,
        BenchmarkGate::new(),
    )
    .await;
    Harness {
        watchtower,
        db,
        path,
    }
}

impl Harness {
    /// One request through the real router; returns the status and the raw body.
    async fn raw(
        &self,
        method: &str,
        uri: &str,
        key: Option<&str>,
        form: Option<&str>,
    ) -> (StatusCode, String) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(key) = key {
            builder = builder.header("x-api-key", key);
        }
        let body = match form {
            Some(form) => {
                builder = builder.header("content-type", "application/x-www-form-urlencoded");
                Body::from(form.to_owned())
            }
            None => Body::empty(),
        };
        let response = watchtower::router(Arc::clone(&self.watchtower))
            .oneshot(builder.body(body).expect("request"))
            .await
            .expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Like [`Self::raw`], with the JSON body parsed.
    async fn request(
        &self,
        method: &str,
        uri: &str,
        key: Option<&str>,
        form: Option<&str>,
    ) -> (StatusCode, Value) {
        let (status, raw) = self.raw(method, uri, key, form).await;
        (status, serde_json::from_str(&raw).unwrap_or(Value::Null))
    }

    async fn get(&self, uri: &str) -> Value {
        let (status, body) = self.request("GET", uri, Some(API_KEY), None).await;
        assert_eq!(status, StatusCode::OK, "{uri} returned {body}");
        body
    }

    /// A POST that carries its parameters in the query string, like the catalog discovery.
    async fn post_query(&self, uri: &str) -> (StatusCode, Value) {
        self.request("POST", uri, Some(API_KEY), None).await
    }

    async fn mutate(&self, fields: &[(&str, &str)]) -> (StatusCode, Value) {
        self.request(
            "POST",
            "/api/watchtower-mutate",
            Some(API_KEY),
            Some(&form(fields)),
        )
        .await
    }

    async fn mutate_ok(&self, fields: &[(&str, &str)]) {
        let (status, body) = self.mutate(fields).await;
        assert_eq!(status, StatusCode::OK, "{fields:?} returned {body}");
        assert_eq!(body["status"], json!(true));
    }

    async fn sources(&self) -> Vec<ListSourceRow> {
        self.db.list_sources_all().await.expect("sources")
    }

    async fn item(&self, key: &str) -> Option<WantedItemRow> {
        self.db.wanted_by_key(key).await.expect("item")
    }

    async fn seed_source(&self, name: &str, kind: &str, url: Option<&str>) -> ListSourceRow {
        let row = ListSourceRow {
            id: uuid::Uuid::new_v4(),
            kind: kind.to_owned(),
            name: name.to_owned(),
            url: url.map(str::to_owned),
            enabled: true,
            cap: 0,
            series_scope: None,
            created_at: 1_700_000_000,
            last_synced_at: None,
            last_sync_error: None,
        };
        self.db.upsert_source(&row).await.expect("seed source");
        row
    }

    async fn seed_item(&self, row: WantedItemRow) -> WantedItemRow {
        self.db.insert_wanted(&row).await.expect("seed item");
        row
    }
}

/// A wanted-item row as the cycle would store it, for the tests to seed.
fn item(
    key: &str,
    r#type: &str,
    content_id: &str,
    title: &str,
    state: &str,
    provenance: &[String],
    updated_at: i64,
) -> WantedItemRow {
    WantedItemRow {
        id: uuid::Uuid::new_v4(),
        key: key.to_owned(),
        r#type: r#type.to_owned(),
        content_id: content_id.to_owned(),
        title: title.to_owned(),
        state: state.to_owned(),
        provenance: serde_json::to_string(provenance).expect("provenance"),
        shortlist: "[]".to_owned(),
        winner_nzb: None,
        responder_host: None,
        fail_reason: None,
        created_at: 1_700_000_000,
        updated_at,
        last_resolved_at: None,
        last_verified_at: None,
        next_check_at: Some(1_700_000_000),
    }
}

fn form(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A loopback server answering every path with `manifest`, standing in for a Stremio addon.
async fn manifest_server(manifest: Value) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("addr");
    let app = Router::new().fallback(serve_manifest).with_state(manifest);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn serve_manifest(State(manifest): State<Value>) -> axum::Json<Value> {
    axum::Json(manifest)
}

#[tokio::test]
async fn the_api_key_gate_guards_every_watchtower_route() {
    let harness = harness().await;
    let (status, body) = harness.raw("GET", "/api/get-watchtower", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, "API Key Required");

    let (status, _) = harness
        .request(
            "GET",
            &format!("/api/get-watchtower?apikey={API_KEY}"),
            None,
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the query parameter is accepted too"
    );

    let (status, _) = harness
        .request(
            "POST",
            &format!("/api/watchtower-mutate?apikey={API_KEY}"),
            None,
            Some("action=recheck-by-filter"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = harness
        .request(
            "POST",
            "/api/watchtower-mutate",
            Some("wrong"),
            Some("action=recheck-by-filter"),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_watchtower_reports_sources_stats_and_item_pages() {
    let harness = harness().await;
    let source = harness
        .seed_source(
            "My catalogs",
            KIND_STREMIO_CATALOG,
            Some("http://addon.example"),
        )
        .await;
    let source_id = source.id.as_simple().to_string();
    harness
        .seed_source(
            "Other list",
            KIND_URL_LIST,
            Some("http://list.example/list.txt"),
        )
        .await;
    harness
        .seed_item(item(
            "movie:603",
            "movie",
            "603",
            "Sample Movie",
            STATE_READY,
            std::slice::from_ref(&source_id),
            1_700_000_001,
        ))
        .await;
    harness
        .seed_item(item(
            "movie:604",
            "movie",
            "604",
            "Second Movie",
            STATE_SCOUTING,
            std::slice::from_ref(&source_id),
            1_700_000_002,
        ))
        .await;
    harness
        .seed_item(item(
            "movie:605",
            "movie",
            "605",
            "Third Movie",
            STATE_PARKED,
            std::slice::from_ref(&source_id),
            1_700_000_003,
        ))
        .await;
    harness
        .seed_item(item(
            "series:1234567",
            "series",
            "1234567",
            "Sample Show",
            STATE_EXPANDER,
            std::slice::from_ref(&source_id),
            1_700_000_004,
        ))
        .await;
    harness
        .seed_item(item(
            "series:1234567:1:1",
            "series",
            "1234567:1:1",
            "Sample Show S01E01",
            STATE_READY,
            &["exp:series:1234567".to_owned()],
            1_700_000_005,
        ))
        .await;
    harness
        .seed_item(item(
            "series:1234567:1:2",
            "series",
            "1234567:1:2",
            "Sample Show S01E02",
            STATE_UNAVAILABLE,
            &["exp:series:1234567".to_owned()],
            1_700_000_006,
        ))
        .await;

    let stats = harness.get("/api/get-watchtower?statsOnly=true").await;
    assert_eq!(stats["status"], json!(true));
    assert_eq!(stats["enabled"], json!(true));
    assert_eq!(stats["sources"].as_array().expect("sources").len(), 2);
    let source_dtos = stats["sources"].as_array().expect("sources");
    let dto = source_dtos
        .iter()
        .find(|s| s["name"] == json!("My catalogs"))
        .expect("the catalog source is listed");
    assert_eq!(dto["kind"], json!(KIND_STREMIO_CATALOG));
    assert_eq!(dto["url"], json!("http://addon.example"));
    assert_eq!(dto["enabled"], json!(true));
    assert_eq!(stats["items"], json!([]));
    assert_eq!(stats["shows"], json!([]));
    assert_eq!(
        stats["total"],
        json!(6),
        "every wanted item, expanders included"
    );
    assert_eq!(stats["stats"]["expanders"], json!(1));
    assert_eq!(stats["stats"]["ready"], json!(2));
    assert_eq!(stats["stats"]["scouting"], json!(1));
    assert_eq!(stats["stats"]["parked"], json!(1));
    assert_eq!(stats["stats"]["unavailable"], json!(1));

    let page = harness.get("/api/get-watchtower").await;
    assert_eq!(page["total"], json!(5), "the expander is not a leaf item");
    assert_eq!(page["items"].as_array().expect("items").len(), 5);
    assert_eq!(page["hasMore"], json!(false));
    assert_eq!(
        page["shows"].as_array().expect("shows").len(),
        1,
        "the show list holds the expanders"
    );
    let show = &page["shows"][0];
    assert_eq!(show["key"], json!("series:1234567"));
    assert_eq!(show["childTotal"], json!(2));
    assert_eq!(show["childReady"], json!(1));
    assert_eq!(show["childUnavailable"], json!(1));

    let ready = harness.get("/api/get-watchtower?state=ready").await;
    assert_eq!(ready["items"].as_array().expect("items").len(), 2);
    assert_eq!(
        ready["shows"].as_array().expect("shows").len(),
        1,
        "a show with a matching child stays in the list"
    );
    assert_eq!(ready["shows"][0]["childReady"], json!(1));

    let filtered = harness.get("/api/get-watchtower?q=third").await;
    assert_eq!(filtered["items"].as_array().expect("items").len(), 1);
    assert_eq!(filtered["items"][0]["title"], json!("Third Movie"));
    assert_eq!(filtered["shows"], json!([]), "a search hides the show list");

    let first = harness.get("/api/get-watchtower?limit=2").await;
    assert_eq!(first["items"].as_array().expect("items").len(), 2);
    assert_eq!(first["hasMore"], json!(true));
    let last = harness.get("/api/get-watchtower?limit=2&offset=4").await;
    assert_eq!(last["items"].as_array().expect("items").len(), 1);
    assert_eq!(last["hasMore"], json!(false));
    assert_eq!(
        last["shows"],
        json!([]),
        "only the first page carries the shows"
    );

    let shows = harness.get("/api/get-watchtower?state=expander").await;
    assert_eq!(shows["items"], json!([]), "browsing shows pages no leaves");
    assert_eq!(shows["shows"].as_array().expect("shows").len(), 1);

    let children = harness
        .get("/api/get-watchtower?expander=series:1234567")
        .await;
    assert_eq!(children["items"].as_array().expect("items").len(), 2);
    assert_eq!(children["shows"], json!([]));
    assert_eq!(children["items"][0]["expanderKey"], json!("series:1234567"));
}

#[tokio::test]
async fn mutate_add_source_validates_the_kind_url_and_scope() {
    let harness = harness().await;

    let (status, body) = harness
        .mutate(&[("action", "add-source"), ("kind", "bogus")])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("Unknown source kind: 'bogus'"));

    let (status, body) = harness
        .mutate(&[("action", "add-source"), ("kind", KIND_URL_LIST)])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        json!("A URL is required for this source kind.")
    );

    harness
        .mutate_ok(&[
            ("action", "add-source"),
            ("kind", KIND_URL_LIST),
            ("url", "http://list.example/list.txt"),
            ("name", "  My list  "),
            ("cap", "-5"),
            ("seriesScope", "recent"),
        ])
        .await;
    let sources = harness.sources().await;
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "My list");
    assert_eq!(
        sources[0].url.as_deref(),
        Some("http://list.example/list.txt")
    );
    assert_eq!(sources[0].cap, 0, "a negative cap becomes unlimited");
    assert_eq!(
        sources[0].series_scope.as_deref(),
        Some("recent"),
        "the scope is normalized into the stored form"
    );
    assert!(sources[0].enabled);

    harness
        .mutate_ok(&[("action", "add-source"), ("kind", KIND_MANUAL)])
        .await;
    let sources = harness.sources().await;
    let manual = sources
        .iter()
        .find(|s| s.kind == KIND_MANUAL)
        .expect("manual");
    assert_eq!(manual.name, "Manual");
    assert_eq!(manual.url, None, "a manual source carries no URL");

    harness
        .mutate_ok(&[
            ("action", "add-source"),
            ("kind", KIND_STREMIO_CATALOG),
            ("url", "http://addon.example/catalog/movie/top.json"),
            ("cap", "50"),
        ])
        .await;
    let sources = harness.sources().await;
    let catalog = sources
        .iter()
        .find(|s| s.kind == KIND_STREMIO_CATALOG)
        .expect("catalog");
    assert_eq!(catalog.name, "http://addon.example/catalog/movie/top.json");
    assert_eq!(catalog.cap, 50);
}

#[tokio::test]
async fn mutate_add_sources_skips_blank_invalid_and_duplicate_catalogs() {
    let harness = harness().await;
    harness
        .seed_source(
            "Existing",
            KIND_STREMIO_CATALOG,
            Some("http://addon.example/taken.json"),
        )
        .await;

    let (status, body) = harness
        .mutate(&[("action", "add-sources"), ("sources", "  ")])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("No catalogs were selected."));

    let (status, body) = harness
        .mutate(&[("action", "add-sources"), ("sources", "not json")])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("Invalid catalog selection:")),
        "{body}"
    );

    let (status, body) = harness
        .mutate(&[("action", "add-sources"), ("sources", "[]")])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("No catalogs were selected."));

    let payload = json!([
        {"url": "  ", "name": "no url"},
        {"url": "http://addon.example/taken.json"},
        {"url": "http://addon.example/new.json", "name": "  ", "cap": 0},
        {"url": "http://addon.example/scoped.json", "cap": 3, "series_scope": "all-aired"},
        {"url": "http://addon.example/bulk.json"}
    ])
    .to_string();
    harness
        .mutate_ok(&[
            ("action", "add-sources"),
            ("sources", &payload),
            ("seriesScope", "recent"),
        ])
        .await;

    let sources = harness.sources().await;
    assert_eq!(
        sources.len(),
        4,
        "the blank and the duplicate url are skipped"
    );
    let new = sources
        .iter()
        .find(|s| s.url.as_deref() == Some("http://addon.example/new.json"))
        .expect("new");
    assert_eq!(
        new.name, "http://addon.example/new.json",
        "an empty name falls back to the url"
    );
    assert_eq!(new.cap, 0, "a zero cap stays unlimited");
    assert_eq!(
        new.series_scope.as_deref(),
        Some("recent"),
        "the bulk scope applies"
    );
    let scoped = sources
        .iter()
        .find(|s| s.url.as_deref() == Some("http://addon.example/scoped.json"))
        .expect("scoped");
    assert_eq!(scoped.cap, 3);
    assert_eq!(
        scoped.series_scope.as_deref(),
        Some("all-aired"),
        "a per-catalog scope wins over the bulk one"
    );
}

#[tokio::test]
async fn mutate_remove_source_detaches_the_items_it_alone_claimed() {
    let harness = harness().await;
    let doomed = harness
        .seed_source("Doomed", KIND_URL_LIST, Some("http://l/1"))
        .await;
    let keeper = harness
        .seed_source("Keeper", KIND_URL_LIST, Some("http://l/2"))
        .await;
    let (doomed_id, keeper_id) = (
        doomed.id.as_simple().to_string(),
        keeper.id.as_simple().to_string(),
    );
    harness
        .seed_item(item(
            "movie:603",
            "movie",
            "603",
            "Sample Movie",
            STATE_READY,
            &[doomed_id.clone(), keeper_id.clone()],
            1_700_000_001,
        ))
        .await;
    harness
        .seed_item(item(
            "movie:604",
            "movie",
            "604",
            "Second Movie",
            STATE_READY,
            std::slice::from_ref(&doomed_id),
            1_700_000_002,
        ))
        .await;

    let (status, body) = harness
        .mutate(&[("action", "remove-source"), ("id", "not-a-uuid")])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("Invalid source id."));

    harness
        .mutate_ok(&[("action", "remove-source"), ("id", &doomed.id.to_string())])
        .await;

    let sources = harness.sources().await;
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].id, keeper.id);
    let kept = harness.item("movie:603").await.expect("item 603");
    assert_eq!(
        kept.provenance,
        serde_json::to_string(&[keeper_id]).expect("provenance"),
        "the source is gone from the provenance"
    );
    assert!(
        harness.item("movie:604").await.is_none(),
        "an item the removed source alone claimed goes with it"
    );
}

#[tokio::test]
async fn mutate_toggle_source_enables_it_or_detaches_its_items() {
    let harness = harness().await;
    let source = harness
        .seed_source("Toggle", KIND_URL_LIST, Some("http://l/1"))
        .await;
    let source_id = source.id.as_simple().to_string();
    harness
        .db
        .update_source_sync(source.id, 1_700_000_500, Some("last attempt failed"))
        .await
        .expect("sync bookkeeping");
    harness
        .seed_item(item(
            "movie:603",
            "movie",
            "603",
            "Sample Movie",
            STATE_READY,
            std::slice::from_ref(&source_id),
            1_700_000_001,
        ))
        .await;

    harness
        .mutate_ok(&[
            ("action", "toggle-source"),
            ("id", &source.id.to_string()),
            ("enabled", "true"),
        ])
        .await;
    let sources = harness.sources().await;
    assert!(sources[0].enabled);
    assert_eq!(
        sources[0].last_synced_at, None,
        "re-enabling clears the sync stamp so the next cycle runs"
    );
    assert_eq!(
        sources[0].last_sync_error.as_deref(),
        Some("last attempt failed")
    );
    assert!(
        harness.item("movie:603").await.is_some(),
        "enabling detaches nothing"
    );

    harness
        .mutate_ok(&[
            ("action", "toggle-source"),
            ("id", &source.id.to_string()),
            ("enabled", "false"),
        ])
        .await;
    let sources = harness.sources().await;
    assert!(!sources[0].enabled);
    assert!(
        harness.item("movie:603").await.is_none(),
        "disabling detaches the items only this source claimed"
    );

    harness
        .mutate_ok(&[
            ("action", "toggle-source"),
            ("id", &uuid::Uuid::new_v4().to_string()),
            ("enabled", "false"),
        ])
        .await;
    harness
        .mutate_ok(&[
            ("action", "set-source-scope"),
            ("id", &uuid::Uuid::new_v4().to_string()),
            ("seriesScope", "all-aired"),
        ])
        .await;
}

#[tokio::test]
async fn mutate_set_source_scope_reschedules_its_expanders() {
    let harness = harness().await;
    let source = harness
        .seed_source("Scope", KIND_STREMIO_CATALOG, Some("http://a/1"))
        .await;
    let source_id = source.id.as_simple().to_string();
    let mut expander = harness
        .seed_item(item(
            "series:1234567",
            "series",
            "1234567",
            "Sample Show",
            STATE_EXPANDER,
            std::slice::from_ref(&source_id),
            1_700_000_001,
        ))
        .await;
    let leaf = harness
        .seed_item(item(
            "movie:603",
            "movie",
            "603",
            "Sample Movie",
            STATE_READY,
            std::slice::from_ref(&source_id),
            1_700_000_002,
        ))
        .await;
    expander.next_check_at = Some(1_600_000_000);
    harness.db.update_wanted(&expander).await.expect("expander");

    harness
        .mutate_ok(&[
            ("action", "set-source-scope"),
            ("id", &source.id.to_string()),
            ("seriesScope", "recent"),
        ])
        .await;

    let sources = harness.sources().await;
    assert_eq!(sources[0].series_scope.as_deref(), Some("recent"));
    let rescheduled = harness.item("series:1234567").await.expect("expander");
    assert!(
        rescheduled.next_check_at.expect("next check") > 1_600_000_000,
        "the expander is due again so the new scope applies"
    );
    let untouched = harness.item("movie:603").await.expect("leaf");
    assert_eq!(
        untouched.updated_at, leaf.updated_at,
        "leaves keep their schedule"
    );
}

#[tokio::test]
async fn mutate_add_item_creates_scouting_and_expander_rows() {
    let harness = harness().await;

    let (status, body) = harness
        .mutate(&[("action", "add-item"), ("type", "movie")])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        json!("A content id (e.g. an imdb id) is required.")
    );

    harness
        .mutate_ok(&[
            ("action", "add-item"),
            ("type", "movie"),
            ("id", "603"),
            ("title", "Sample Movie"),
        ])
        .await;
    let movie = harness.item("movie:603").await.expect("movie");
    assert_eq!(movie.state, STATE_SCOUTING);
    assert_eq!(movie.title, "Sample Movie");
    let sources = harness.sources().await;
    let manual = sources
        .iter()
        .find(|s| s.kind == KIND_MANUAL)
        .expect("manual source");
    assert_eq!(
        movie.provenance,
        serde_json::to_string(&[manual.id.as_simple().to_string()]).expect("provenance"),
        "the item hangs off the manual source"
    );

    harness
        .mutate_ok(&[
            ("action", "add-item"),
            ("type", "series"),
            ("id", "1234567"),
            ("title", "Sample Show"),
        ])
        .await;
    assert_eq!(
        harness.item("series:1234567").await.expect("series").state,
        STATE_EXPANDER,
        "a bare series starts as an expander"
    );

    harness
        .mutate_ok(&[
            ("action", "add-item"),
            ("type", "movie"),
            ("id", "604"),
            ("title", "Second Movie"),
        ])
        .await;
    harness
        .mutate_ok(&[
            ("action", "add-item"),
            ("type", "movie"),
            ("id", "604"),
            ("title", "Second Movie"),
        ])
        .await;
    let again = harness.item("movie:604").await.expect("movie");
    assert_eq!(
        again.provenance,
        serde_json::to_string(&[manual.id.as_simple().to_string()]).expect("provenance"),
        "adding the same item twice does not duplicate its provenance"
    );

    harness
        .seed_item(item(
            "movie:605",
            "movie",
            "605",
            "Third Movie",
            STATE_READY,
            &["some-other-source".to_owned()],
            1_700_000_001,
        ))
        .await;
    harness
        .mutate_ok(&[
            ("action", "add-item"),
            ("type", "movie"),
            ("id", "605"),
            ("title", "Third Movie"),
        ])
        .await;
    let claimed = harness.item("movie:605").await.expect("movie");
    let provenance: Vec<String> =
        serde_json::from_str(&claimed.provenance).expect("provenance json");
    assert_eq!(
        provenance,
        vec![
            "some-other-source".to_owned(),
            manual.id.as_simple().to_string()
        ],
        "the manual source is appended to an existing item's provenance"
    );
    assert_eq!(
        claimed.state, STATE_READY,
        "an existing item keeps its state"
    );
}

#[tokio::test]
async fn mutate_removes_and_rechecks_items_by_key_and_filter() {
    let harness = harness().await;
    for (key, id, title, state, stamp) in [
        (
            "movie:603",
            "603",
            "Sample Movie",
            STATE_PARKED,
            1_700_000_001,
        ),
        (
            "movie:604",
            "604",
            "Second Movie",
            STATE_READY,
            1_700_000_002,
        ),
        (
            "movie:605",
            "605",
            "Third Movie",
            STATE_UNAVAILABLE,
            1_700_000_003,
        ),
    ] {
        harness
            .seed_item(item(
                key,
                "movie",
                id,
                title,
                state,
                &["src".to_owned()],
                stamp,
            ))
            .await;
    }

    let (status, body) = harness.mutate(&[("action", "remove-item")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("An item key is required."));
    let (status, body) = harness.mutate(&[("action", "recheck-item")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("An item key is required."));

    harness
        .mutate_ok(&[("action", "remove-item"), ("key", "movie:does-not-exist")])
        .await;

    harness
        .mutate_ok(&[("action", "remove-item"), ("key", "movie:603")])
        .await;
    assert!(harness.item("movie:603").await.is_none());

    harness
        .mutate_ok(&[
            ("action", "remove-items"),
            ("keys", "movie:604\n\n  movie:604  \n"),
        ])
        .await;
    assert!(
        harness.item("movie:604").await.is_none(),
        "keys are trimmed and deduplicated"
    );

    harness
        .seed_item(item(
            "movie:606",
            "movie",
            "606",
            "Fourth Movie",
            STATE_PARKED,
            &["src".to_owned()],
            1_700_000_006,
        ))
        .await;
    harness
        .mutate_ok(&[("action", "recheck-item"), ("key", "movie:606")])
        .await;
    let rechecked = harness.item("movie:606").await.expect("movie");
    assert_eq!(
        rechecked.state, STATE_SCOUTING,
        "a recheck re-queues a parked item"
    );
    assert!(rechecked.next_check_at.expect("next check") > 1_700_000_000);

    harness
        .mutate_ok(&[("action", "recheck-items"), ("keys", "movie:606")])
        .await;
    harness
        .mutate_ok(&[("action", "recheck-by-filter"), ("state", "scouting")])
        .await;
    harness
        .mutate_ok(&[("action", "remove-by-filter"), ("state", "scouting")])
        .await;
    assert!(harness.item("movie:606").await.is_none());
    assert!(
        harness.item("movie:605").await.is_some(),
        "the filter left the unavailable item alone"
    );

    harness
        .mutate_ok(&[("action", "remove-by-filter"), ("q", "third")])
        .await;
    assert!(harness.item("movie:605").await.is_none());
}

#[tokio::test]
async fn mutate_rejects_an_unknown_action() {
    let harness = harness().await;
    let (status, body) = harness.mutate(&[("action", "frobnicate")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        json!("Unknown watchtower action: 'frobnicate'")
    );

    let (status, _) = harness.mutate(&[]).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an empty action is unknown too"
    );
}

#[tokio::test]
async fn mutate_sync_source_clears_the_sync_stamp() {
    let harness = harness().await;
    let source = harness
        .seed_source("Sync", KIND_URL_LIST, Some("http://l/1"))
        .await;
    harness
        .db
        .update_source_sync(source.id, 1_700_000_500, None)
        .await
        .expect("sync bookkeeping");

    let (status, body) = harness
        .mutate(&[("action", "sync-source"), ("id", "nope")])
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("Invalid source id."));

    harness
        .mutate_ok(&[("action", "sync-source"), ("id", &source.id.to_string())])
        .await;
    let sources = harness.sources().await;
    assert_eq!(
        sources[0].last_synced_at, None,
        "the next cycle re-syncs the source"
    );
}

#[tokio::test]
async fn discover_catalogs_reads_a_manifest_from_query_or_form() {
    let harness = harness().await;
    let manifest = json!({
        "id": "org.example.addon",
        "name": "Sample Addon",
        "catalogs": [
            {"type": "movie", "id": "top", "name": "Top Movies",
             "extra": [{"name": "genre", "isRequired": true}, {"name": "skip", "isRequired": true}]},
            {"type": "series", "id": "new", "extraRequired": ["genre", "skip"]},
            {"type": "", "id": "skipped"},
            {"type": "movie"}
        ]
    });
    let addon = manifest_server(manifest).await;

    let (status, from_query) = harness
        .post_query(&format!(
            "/api/watchtower-discover-catalogs?url={}",
            encode(&addon)
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{from_query}");
    assert_eq!(from_query["status"], json!(true));
    assert_eq!(from_query["addonName"], json!("Sample Addon"));
    let catalogs = from_query["catalogs"].as_array().expect("catalogs");
    assert_eq!(catalogs.len(), 2, "the two unusable entries are dropped");
    assert_eq!(catalogs[0]["type"], json!("movie"));
    assert_eq!(catalogs[0]["id"], json!("top"));
    assert_eq!(catalogs[0]["name"], json!("Top Movies"));
    assert_eq!(
        catalogs[0]["url"],
        json!(format!("{addon}/catalog/movie/top.json"))
    );
    assert_eq!(
        catalogs[0]["extraRequired"],
        json!("genre"),
        "skip is not reported as a required extra"
    );
    assert_eq!(
        catalogs[1]["name"],
        json!("series · new"),
        "an unnamed catalog is labelled"
    );
    assert_eq!(catalogs[1]["extraRequired"], json!("genre"));

    let (status, body) = harness
        .request(
            "POST",
            "/api/watchtower-discover-catalogs",
            Some(API_KEY),
            Some(&form(&[("url", &format!("{addon}/manifest.json"))])),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["catalogs"].as_array().expect("catalogs").len(), 2);

    let (status, body) = harness
        .request(
            "POST",
            "/api/watchtower-discover-catalogs",
            Some(API_KEY),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("A manifest URL is required."));

    let catalog_server = manifest_server(json!({"metas": []})).await;
    let (status, catalog_endpoint) = harness
        .post_query(&format!(
            "/api/watchtower-discover-catalogs?url={}",
            encode(&format!("{catalog_server}/catalog/movie/top.json"))
        ))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(catalog_endpoint["status"], json!(false));
    assert!(
        catalog_endpoint["error"]
            .as_str()
            .is_some_and(|e| e.contains("catalog endpoint, not a manifest")),
        "{catalog_endpoint}"
    );

    let (status, unreachable) = harness
        .post_query("/api/watchtower-discover-catalogs?url=http://127.0.0.1:1/addon")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(unreachable["status"], json!(false));
}

#[tokio::test]
async fn cycles_pause_while_the_benchmark_gate_is_held() {
    let harness = harness().await;
    let guard = harness.watchtower.benchmark.enter();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(Arc::clone(&harness.watchtower).run(cancel.clone()));
    let hold_until = tokio::time::Instant::now() + Duration::from_secs(1);
    while tokio::time::Instant::now() < hold_until {
        assert_eq!(
            harness.watchtower.cycles.load(Ordering::Relaxed),
            0,
            "cycles ran while the benchmark gate was held"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(guard);
    let resumed = tokio::time::timeout(Duration::from_secs(30), async {
        while harness.watchtower.cycles.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        resumed.is_ok(),
        "no cycle ran within 30 s of the benchmark gate being released"
    );
    cancel.cancel();
    let _ = task.await;
    harness.db.close().await;
}

/// Warming the preflight cache from a ready wanted item measures the posted geometry of the
/// winner's file, so the click that follows starts with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warming_a_ready_item_measures_its_winners_geometry() {
    use infinidysk::preflight::{
        CandidateNegativeCache, FastVerifier, Orchestrator, Parts, PreflightCache, SessionRegistry,
    };
    use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_testkit::{LoopbackServer, placed};

    const ARTICLE: usize = 1000;
    const PARTS: usize = 3;
    let articles: Vec<_> = (0..PARTS)
        .map(|i| {
            let id = format!("warm{i}@t");
            placed(
                &id,
                i + 1,
                PARTS,
                PARTS * ARTICLE,
                i * ARTICLE,
                &[7; ARTICLE],
            )
        })
        .collect();
    // A quorum of two providers, and an NZB that claims the first segment a little short.
    let a = LoopbackServer::start(articles.clone()).await.unwrap();
    let b = LoopbackServer::start(articles).await.unwrap();
    let provider = |server: &LoopbackServer| {
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let pool = Pool::new(
            endpoint,
            PoolConfig {
                max_connections: 2,
                pipeline_depth: 1,
                idle_timeout: Duration::from_secs(5),
                min_connections: 0,
            },
            Downloads::new(4),
        )
        .unwrap();
        Provider {
            pool,
            key: server.addr().port().to_string(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }
    };
    let nntp = Arc::new(Client::new([provider(&a), provider(&b)]));
    let segments: String = [996, 1000, 1000]
        .iter()
        .enumerate()
        .map(|(i, bytes)| {
            format!(
                "<segment bytes=\"{bytes}\" number=\"{}\">warm{i}@t</segment>",
                i + 1
            )
        })
        .collect::<Vec<_>>()
        .concat();
    let nzb = format!(
        "<?xml version=\"1.0\"?><nzb><file poster=\"p\" date=\"0\" subject=\"warm.mkv yEnc\"><groups><group>a.b</group></groups><segments>{segments}</segments></file></nzb>"
    )
    .into_bytes();

    let path = std::env::temp_dir().join(format!(
        "infinidysk-watchtower-warm-{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .expect("connect");
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), std::iter::empty::<(String, String)>())
            .await
            .expect("config"),
    ));
    let auth = Arc::new(
        Auth::load(db.clone(), Arc::clone(&config))
            .await
            .expect("auth"),
    );
    let notifier = Arc::new(
        infinidysk::notifications::Notifier::new(Arc::clone(&config), db.clone())
            .expect("notifier"),
    );
    let service = Arc::new(infinidysk::search::service_from_settings(
        config.read().await.settings(),
    ));
    let coalescer = Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new());
    let fork_ctx_impl = Arc::new(infinidysk::forkctx::AppForkContext::new(
        Arc::clone(&config),
        auth,
        Arc::clone(&service),
        Arc::clone(&coalescer),
        notifier,
    ));
    let fork_ctx = fork_ctx_impl.clone() as Arc<dyn infinidysk_forkapi::ForkContext>;
    let search =
        infinidysk_forkapi::search::build_with_service(Arc::clone(&fork_ctx), Arc::clone(&service));
    let warden = infinidysk_forkapi::warden::build(db.clone(), Arc::clone(&fork_ctx));
    fork_ctx_impl.set_preflight(Orchestrator::new(Parts {
        config: Arc::clone(&config),
        cache: Arc::new(PreflightCache::new()),
        sessions: Arc::new(SessionRegistry::new()),
        verifier: Arc::new(FastVerifier::new(nntp)),
        coalescer,
        warden: Arc::clone(&warden),
        negative: Arc::new(CandidateNegativeCache::new()),
        search: Arc::clone(&service),
    }));
    let geometry = Arc::new(GeometryCache::new(Duration::from_secs(60)));
    let watchtower = watchtower::build(
        fork_ctx,
        db.clone(),
        search,
        Arc::clone(&geometry),
        warden,
        BenchmarkGate::new(),
    )
    .await;

    let mut ready = item(
        "movie:tt900",
        "movie",
        "tt900",
        "Title",
        "ready",
        &[],
        1_700_000_000,
    );
    ready.shortlist = json!([{
        "NzbUrl": "https://nzb.invalid/warm",
        "IndexerName": "idx",
        "Title": "Title",
        "Size": 3000,
        "Verdict": "available"
    }])
    .to_string();
    ready.winner_nzb = Some(nzb.clone());
    db.insert_wanted(&ready).await.expect("seed item");

    watchtower.try_warm_cache("movie", "tt900").await;

    let key = infinidysk::preflight::geometry_key(&nzb).expect("a streamable file");
    let measured = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(found) = geometry.get(&key) {
                break found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the winner's geometry is measured");
    assert_eq!(measured.file_size, (PARTS * ARTICLE) as u64);
    let _ = std::fs::remove_file(path);
}
