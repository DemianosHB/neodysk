//! The SAB API as a download client drives it.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use infinidysk::auth::Auth;
use infinidysk::config::{ConfigStore, Provider as ConfigProvider};
use infinidysk::forkctx::AppForkContext;
use infinidysk::notifications::{EventKind, Notifier};
use infinidysk_core::{ItemId, ItemKind, JobId};
use infinidysk_db::{Db, HistoryEntry, Item, JobStatus};
use infinidysk_forkapi::sab::{self, Sab};
use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_queue::Queue;
use serde_json::Value;
use tokio::sync::RwLock;
use tower::ServiceExt;
use uuid::Uuid;

const NZB: &str = r#"<?xml version="1.0"?><nzb><file poster="p" date="0" subject="a.mkv"><groups><group>a.b</group></groups><segments><segment bytes="100" number="1">a@b</segment></segments></file></nzb>"#;

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let code = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (code, serde_json::from_slice(&body).unwrap())
}

fn get(query: &str) -> Request<Body> {
    Request::get(format!("/api?{query}&output=json"))
        .body(Body::empty())
        .unwrap()
}

/// A SAB API over a fresh database whose queue worker never runs.
async fn setup() -> (Router, Db) {
    setup_with(&[]).await
}

/// [`setup`] with extra `INFINIDYSK__…` environment overrides.
async fn setup_with(extra_env: &[(&str, &str)]) -> (Router, Db) {
    let (app, db, _) = setup_and_notifier(extra_env).await;
    (app, db)
}

/// [`setup_with`], also handing back the notifier the SAB API reads warnings from.
async fn setup_and_notifier(extra_env: &[(&str, &str)]) -> (Router, Db, Arc<Notifier>) {
    // A provider the client runs, and one configured but disabled.
    boot(
        vec![
            provider("news.example", Uuid::new_v4(), true, 1),
            provider("old.example", Uuid::new_v4(), false, 3),
        ],
        extra_env,
    )
    .await
}

/// [`setup`] over exactly `providers`, each enabled one running in the client.
async fn setup_with_providers(providers: Vec<ConfigProvider>) -> (Router, Db) {
    let (app, db, _) = boot(providers, &[]).await;
    (app, db)
}

/// A configured provider.
fn provider(name: &str, id: Uuid, enabled: bool, max_connections: u16) -> ConfigProvider {
    ConfigProvider {
        id,
        name: name.to_owned(),
        hostname: "127.0.0.1".to_owned(),
        max_connections,
        enabled,
        ..ConfigProvider::default()
    }
}

/// A SAB API over a fresh database and `providers`, whose queue worker never runs.
async fn boot(
    providers: Vec<ConfigProvider>,
    extra_env: &[(&str, &str)],
) -> (Router, Db, Arc<Notifier>) {
    let path = std::env::temp_dir().join(format!("infinidysk-sab-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let mut env = vec![
        (
            "INFINIDYSK__SAB__UNREAD_API_KEY".to_owned(),
            "cleanup".to_owned(),
        ),
        ("INFINIDYSK__SAB__API_KEY".to_owned(), "key".to_owned()),
        ("INFINIDYSK__MOUNT__DIR".to_owned(), "/mnt/x/".to_owned()),
    ];
    env.extend(
        extra_env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let mut config = ConfigStore::load(db.clone(), env).await.unwrap();
    let mut settings = config.settings().clone();
    settings.providers = providers.clone();
    config.save(settings).await.unwrap();
    // Never contacted: the queue worker is not running.
    let endpoint =
        Endpoint::new("127.0.0.1", 9, TlsMode::Plain, None, Duration::from_secs(1)).unwrap();
    let client = Arc::new(Client::new(
        providers
            .iter()
            .filter(|provider| provider.enabled)
            .map(|provider| Provider {
                pool: Pool::new(
                    endpoint.clone(),
                    PoolConfig {
                        max_connections: usize::from(provider.max_connections),
                        pipeline_depth: 1,
                        idle_timeout: Duration::from_secs(1),
                        min_connections: 0,
                    },
                    Downloads::new(1),
                )
                .unwrap(),
                key: provider.id.to_string(),
                name: provider.name.clone(),
                priority: provider.priority,
                backbone: provider.backbone.clone(),
            })
            .collect::<Vec<_>>(),
    ));
    let queue = Arc::new(Queue::new(db.clone(), Arc::clone(&client)));
    let search = Arc::new(infinidysk::search::service_from_settings(
        &config.settings().clone(),
    ));
    let config = Arc::new(RwLock::new(config));
    let notifier = Arc::new(Notifier::new(Arc::clone(&config), db.clone()).unwrap());
    let auth = Arc::new(Auth::load(db.clone(), Arc::clone(&config)).await.unwrap());
    let fork_ctx = Arc::new(AppForkContext::new(
        Arc::clone(&config),
        auth,
        Arc::clone(&search),
        Arc::new(infinidysk::nzb_fetch::NzbFetchCoalescer::new()),
        Arc::clone(&notifier),
    )) as Arc<dyn infinidysk_forkapi::ForkContext>;
    let sab = Sab::new(sab::Parts {
        queue,
        client,
        search,
        ctx: fork_ctx,
    });
    (sab::router(Arc::new(sab)), db, notifier)
}

#[tokio::test]
async fn the_sabnzbd_url_base_answers_like_the_root() {
    let (app, _db) = setup().await;
    let root = send(&app, get("mode=version")).await;
    let based = Request::get("/sabnzbd/api?mode=version&output=json")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, based).await, root);
    let req = Request::post("/sabnzbd/api?mode=queue&apikey=key")
        .body(Body::empty())
        .unwrap();
    let (code, body) = send(&app, req).await;
    assert_eq!(code, StatusCode::OK);
    assert!(body["queue"].is_object());
}

/// A queued job the importer gave up on, forwarded to an external SABnzbd.
async fn forwarded_job(db: &Db, name: &str) -> infinidysk_db::QueueEntry {
    let job = infinidysk_db::QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: format!("{name}.nzb"),
        job_name: name.into(),
        category: "tv".into(),
        priority: 0,
        post_processing: 3,
        nzb_blob: infinidysk_core::BlobId::new(),
        nzb_size: 3,
        total_bytes: 1_000_000,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&job, b"nzb").await.unwrap();
    assert!(db.start_forward(job.id, "solid archive", 7).await.unwrap());
    job
}

#[tokio::test]
async fn forwarded_jobs_look_like_active_downloads_and_completed_ones_keep_their_storage() {
    let (app, db) = setup().await;
    let job = forwarded_job(&db, "forwarded").await;

    // Not at the external SABnzbd yet: queued, never failed.
    let (_, body) = send(&app, get("mode=queue&apikey=key")).await;
    let slot = &body["queue"]["slots"][0];
    assert_eq!(
        (slot["status"].as_str(), slot["percentage"].as_str()),
        (Some("Queued"), Some("0"))
    );

    // Downloading there: 25 %.
    assert!(db.forward_sent(job.id, "nzo_ext", 8).await.unwrap());
    db.forward_progress(job.id, "Downloading", Some(250))
        .await
        .unwrap();
    let (_, body) = send(&app, get("mode=queue&apikey=key")).await;
    let slot = &body["queue"]["slots"][0];
    assert_eq!(
        (
            slot["status"].as_str(),
            slot["percentage"].as_str(),
            slot["mb"].as_str(),
            slot["mbleft"].as_str(),
        ),
        (Some("Downloading"), Some("25"), Some("0.95"), Some("0.72"))
    );
    let (_, body) = send(&app, get("mode=queue&status=downloading&apikey=key")).await;
    assert_eq!(body["queue"]["noofslots"], 1);

    // Finished: Completed with the external folder, though no download folder exists.
    let entry = HistoryEntry {
        id: job.id,
        created_at: 9_000,
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        category: job.category.clone(),
        status: JobStatus::Completed,
        total_bytes: job.total_bytes,
        download_seconds: 3,
        fail_message: None,
        download_dir: None,
        nzb_blob: Some(job.nzb_blob),
        storage: Some("/mnt/sab/forwarded".into()),
        indexer_name: None,
        external_id: Some("nzo_ext".into()),
    };
    assert!(db.finish_job(&entry, &[], &[], &[], &[]).await.unwrap());
    let (_, body) = send(&app, get("mode=history&apikey=key")).await;
    let slot = &body["history"]["slots"][0];
    assert_eq!(
        (
            slot["status"].as_str(),
            slot["storage"].as_str(),
            slot["fail_message"].as_str(),
        ),
        (Some("Completed"), Some("/mnt/sab/forwarded"), Some(""))
    );

    // An Arr that removes the download with its files asks the external SABnzbd to do so.
    let (code, _) = send(
        &app,
        get(&format!(
            "mode=history&name=delete&value={}&del_files=1&apikey=key",
            job.id
        )),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let owed = db.forward_deletes().await.unwrap();
    assert_eq!(
        (owed[0].external_id.as_str(), owed[0].del_files),
        ("nzo_ext", true)
    );
    // Without the flag the files stay.
    db.forward_delete_done("nzo_ext").await.unwrap();
    let again = forwarded_job(&db, "second").await;
    assert!(db.forward_sent(again.id, "nzo_two", 8).await.unwrap());
    let entry = HistoryEntry {
        id: again.id,
        external_id: Some("nzo_two".into()),
        file_name: again.file_name.clone(),
        job_name: again.job_name.clone(),
        nzb_blob: Some(again.nzb_blob),
        ..entry
    };
    assert!(db.finish_job(&entry, &[], &[], &[], &[]).await.unwrap());
    send(
        &app,
        get(&format!(
            "mode=history&name=delete&value={}&apikey=key",
            again.id
        )),
    )
    .await;
    let owed = db.forward_deletes().await.unwrap();
    assert_eq!(
        (owed[0].external_id.as_str(), owed[0].del_files),
        ("nzo_two", false)
    );
}

#[tokio::test]
async fn deleting_a_forwarded_queue_job_through_the_api_owes_the_external_delete() {
    let (app, db) = setup().await;
    let job = forwarded_job(&db, "forwarded").await;
    assert!(db.forward_sent(job.id, "nzo_ext", 8).await.unwrap());
    let (code, _) = send(
        &app,
        get(&format!(
            "mode=queue&name=delete&value={}&apikey=key",
            job.id
        )),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(db.queue().await.unwrap().len(), 0);
    let owed = db.forward_deletes().await.unwrap();
    assert_eq!(
        (
            owed[0].external_id.as_str(),
            owed[0].target,
            owed[0].del_files
        ),
        ("nzo_ext", infinidysk_db::DeleteTarget::Queue, true)
    );
}

#[tokio::test]
async fn queue_reports_sab_fields_and_totals_before_filtering_and_paging() {
    let (app, db) = setup().await;
    let (code, body) = send(&app, get("mode=queue&limit=50&apikey=key")).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["status"], true);
    assert_eq!(body.get("error"), Some(&Value::Null));
    let queue = &body["queue"];
    assert_eq!(queue["version"], "4.5.1");
    assert_eq!(queue["status"], "Idle");
    assert_eq!(queue["slots"], serde_json::json!([]));
    assert_eq!(queue["limit"], 50);
    assert_eq!(queue["finish"], 50);
    assert_eq!(queue["noofslots_total"], 0);
    assert_eq!(queue["mb"], "0.00");
    assert_eq!(queue["sizeleft"], "0 B");
    assert_eq!(queue["have_quota"], false);
    for field in ["quota", "left_quota", "diskspace1_norm", "diskspace2_norm"] {
        assert_eq!(queue[field], "0 ", "{field}");
    }
    for field in [
        "diskspace1",
        "diskspace2",
        "diskspacetotal1",
        "diskspacetotal2",
    ] {
        assert_eq!(queue[field], "0.00", "{field}");
    }
    assert_eq!(queue["paused_all"], false);
    assert_eq!(queue["have_warnings"], "0");
    assert_eq!(queue["cache_art"], "0");
    assert_eq!(queue["cache_size"], "0 B");
    assert_eq!(queue.get("finishaction"), Some(&Value::Null));

    // Seed the stored values directly, including the 1.x default for post-processing.
    for (i, (category, total_bytes, post_processing, paused)) in [
        ("tv", 150, 2, false),
        ("tv", 1_572_864, -1, false),
        // All 150 bytes of the first job bring the total just above the rounding boundary.
        ("other", 529_400, 0, false),
        ("other", 1_048_576, 0, true),
    ]
    .into_iter()
    .enumerate()
    {
        let job = infinidysk_db::QueueEntry {
            id: JobId::new(),
            created_at: 1_700_000_000_123 + i64::try_from(i).unwrap(),
            file_name: format!("job-{i}.nzb"),
            job_name: format!("job-{i}"),
            category: category.into(),
            priority: 0,
            post_processing,
            nzb_blob: infinidysk_core::BlobId::new(),
            nzb_size: 0,
            total_bytes,
            paused,
            retry_at: None,
            attempts: 0,
            stuck_count: 0,
            last_error: None,
            content_hash: None,
            indexer_name: None,
            content_group_key: None,
        };
        db.enqueue(&job, &[]).await.unwrap();
    }
    let (_, body) = send(&app, get("mode=queue&apikey=key")).await;
    let slot = &body["queue"]["slots"][0];
    assert_eq!(slot["size"], "150 B");
    assert_eq!(slot["sizeleft"], "150 B");
    assert_eq!(slot["time_added"], 1_700_000_000);
    assert_eq!(slot["unpackopts"], "2");
    assert_eq!(slot["avg_age"], "-");
    assert_eq!(slot["script"], "None");
    assert_eq!(slot["labels"], serde_json::json!([]));
    assert_eq!(slot["password"], "");
    assert_eq!(slot["mbmissing"], "0.00");
    assert_eq!(slot.get("direct_unpack"), Some(&Value::Null));

    send(&app, get("mode=pause&apikey=key")).await;
    let (_, body) = send(&app, get("mode=queue&cat=tv&start=1&limit=1&apikey=key")).await;
    let queue = &body["queue"];
    assert_eq!(queue["status"], "Paused");
    assert_eq!(queue["paused"], true);
    assert_eq!(queue["start"], 1);
    assert_eq!(queue["finish"], 2);
    assert_eq!(queue["noofslots_total"], 3);
    assert_eq!(queue["noofslots"], 2);
    assert_eq!(queue["slots"].as_array().unwrap().len(), 1);
    assert_eq!(queue["slots"][0]["size"], "1.5 MB");
    assert_eq!(queue["slots"][0]["unpackopts"], "0");
    assert_eq!(queue["mb"], "2.01");
    assert_eq!(queue["mbleft"], "2.01");
    assert_eq!(queue["size"], "2.0 MB");
    assert_eq!(queue["sizeleft"], "2.0 MB");
}

/// The fork's external `SABnzbd`: its jobs count in the totals with its own progress.
#[tokio::test]
async fn queue_totals_count_forwarded_jobs_with_their_remote_progress() {
    let (app, db) = setup().await;
    let job = forwarded_job(&db, "forwarded").await;
    assert!(db.forward_sent(job.id, "nzo_ext", 8).await.unwrap());
    db.forward_progress(job.id, "Downloading", Some(250))
        .await
        .unwrap();
    let (_, body) = send(&app, get("mode=queue&apikey=key")).await;
    let queue = &body["queue"];
    assert_eq!(queue["status"], "Downloading");
    assert_eq!(queue["noofslots_total"], 1);
    assert_eq!(
        (&queue["mb"], &queue["mbleft"]),
        (&"0.95".into(), &"0.72".into())
    );
    assert_eq!(queue["slots"][0]["sizeleft"], "732 KB");
}

#[tokio::test]
async fn add_list_report_storage_and_delete() {
    let (app, db) = setup().await;

    let (code, body) = send(&app, get("mode=version")).await;
    assert_eq!(
        (code, body["version"].as_str()),
        (StatusCode::OK, Some("4.5.1"))
    );
    let (code, body) = send(&app, get("mode=queue&apikey=nope")).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "API Key Incorrect");
    let (code, _) = send(&app, get("mode=bogus&apikey=key")).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (code, body) = send(&app, get("mode=config&name=speedlimit&value=50&apikey=key")).await;
    assert_eq!(
        (code, body["status"].as_bool()),
        (StatusCode::OK, Some(true))
    );

    let multipart = format!(
        "--b\r\nContent-Disposition: form-data; name=\"nzbfile\"; filename=\"job.nzb.gz\"\r\n\r\n{NZB}\r\n--b--\r\n"
    );
    let req = Request::post("/api?mode=addfile&CAT=tv&priority=1&apikey=key")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=b")
        .body(Body::from(multipart))
        .unwrap();
    let (code, body) = send(&app, req).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let id = body["nzo_ids"][0].as_str().unwrap().to_owned();

    let (_, body) = send(&app, get("mode=queue&cat=tv&apikey=key")).await;
    let slot = &body["queue"]["slots"][0];
    assert_eq!(body["queue"]["noofslots"], 1);
    assert_eq!(
        (
            slot["nzo_id"].as_str(),
            slot["filename"].as_str(),
            slot["priority"].as_str()
        ),
        (Some(id.as_str()), Some("job"), Some("High"))
    );

    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let dir = Item::child(&tv, "done", ItemKind::Directory).unwrap();
    let kept_dir = Item::child(&tv, "kept", ItemKind::Directory).unwrap();
    db.insert(&[tv, dir.clone(), kept_dir.clone()], &[])
        .await
        .unwrap();
    let done = HistoryEntry {
        id: JobId::new(),
        created_at: 5_000,
        file_name: "done.nzb".into(),
        job_name: "done".into(),
        category: "tv".into(),
        status: JobStatus::Completed,
        total_bytes: 10,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    let gone = HistoryEntry {
        id: JobId::new(),
        created_at: 6_000,
        download_dir: None,
        ..done.clone()
    };
    // Handed off elsewhere (an import from C#): reported as stored.
    let kept = HistoryEntry {
        id: JobId::new(),
        created_at: 4_000,
        download_dir: Some(kept_dir.id),
        storage: Some("/data/completed-downloads/tv/kept".into()),
        ..done.clone()
    };
    db.add_history(&done, &[], &[]).await.unwrap();
    db.add_history(&gone, &[], &[]).await.unwrap();
    db.add_history(&kept, &[], &[]).await.unwrap();

    let (_, body) = send(&app, get("mode=history&limit=1&apikey=key")).await;
    let slots = body["history"]["slots"].as_array().unwrap();
    assert_eq!(slots.len(), 3, "limit is ignored");
    assert_eq!(slots[0]["status"], "Failed");
    assert_eq!(
        slots[0]["fail_message"],
        "Download folder no longer exists."
    );
    assert_eq!(slots[1]["storage"], "/mnt/x/completed-symlinks/tv/done");
    assert_eq!(slots[1]["completed"], 5);
    assert_eq!(slots[2]["storage"], "/data/completed-downloads/tv/kept");

    let (_, body) = send(&app, get("mode=history&failed_only=1&apikey=key")).await;
    assert_eq!(body["history"]["noofslots"], 1);

    // A failed job is queued again from its stored NZB; a completed one is not.
    let queued = db.queue().await.unwrap().remove(0);
    let failed = HistoryEntry {
        id: queued.id,
        status: JobStatus::Failed,
        file_name: queued.file_name.clone(),
        nzb_blob: Some(queued.nzb_blob),
        download_dir: None,
        ..done.clone()
    };
    assert!(db.finish_job(&failed, &[], &[], &[], &[]).await.unwrap());
    let (code, body) = send(
        &app,
        get(&format!("mode=retry&value={id},{}&apikey=key", done.id)),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(
        body["failed"][0]["error"],
        "Only failed history items can be retried."
    );
    let id = body["nzo_id"].as_str().unwrap().to_owned();
    let requeued = db.queue().await.unwrap();
    assert_eq!(
        (requeued.len(), requeued[0].file_name.as_str()),
        (1, "job.nzb")
    );
    assert_eq!(requeued[0].id.to_string(), id);

    let req = Request::post("/api?mode=queue&name=delete&apikey=key")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("value={id}")))
        .unwrap();
    send(&app, req).await;
    let (_, body) = send(&app, get("mode=history&name=delete&value=all&apikey=key")).await;
    assert_eq!(body["status"], true);
    assert_eq!(db.queue().await.unwrap().len(), 0);
    assert_eq!(db.history().await.unwrap().len(), 0);
    assert!(
        db.item(dir.id).await.unwrap().is_some(),
        "downloads outlive history"
    );
}

#[tokio::test]
async fn addurl_names_the_job_from_the_best_usable_source() {
    use axum::response::Redirect;
    use axum::routing::get as route;
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

    let both = [
        ("x-dnzb-name", "dnzb-name"),
        (
            "content-disposition",
            r#"attachment; filename="disposition.nzb""#,
        ),
    ];
    let long = "x".repeat(300);
    let indexer = Router::new()
        .route("/both", route(move || async move { (both, NZB) }))
        .route(
            "/unsafe/job.nzb",
            route(move || async move {
                let headers = [
                    ("x-dnzb-name", long),
                    (
                        "content-disposition",
                        "attachment; filename*=UTF-8''..%2Fescape.nzb".to_owned(),
                    ),
                ];
                (headers, NZB)
            }),
        )
        .route(
            "/fetch",
            route(|| async { Redirect::to("/files/redirected.nzb") }),
        )
        .route("/files/redirected.nzb", route(|| async { NZB }))
        .route("/dl/packed.NZB.gz", route(|| async { NZB }))
        .route(
            "/latin1",
            route(|| async {
                let name = axum::http::HeaderValue::from_bytes(b"caf\xe9")
                    .expect("obs-text is a valid header byte");
                ([("x-dnzb-name", name)], NZB)
            }),
        )
        .route(
            "/twice",
            route(|| async {
                let disposition = r#"attachment; filename="twice.gz.gz""#;
                ([("content-disposition", disposition)], NZB)
            }),
        )
        .route("/api", route(|| async { NZB }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, indexer).await });

    for (path, extra, expected) in [
        ("/both", "", "dnzb-name.nzb"),
        ("/both", "&nzbname=given", "given.nzb"),
        ("/unsafe/job.nzb", "", "job.nzb"),
        ("/fetch?t=get&id=1", "", "redirected.nzb"),
        ("/dl/packed.NZB.gz", "", "packed.NZB"),
        // Latin-1 header bytes are kept, as SABnzbd keeps them.
        ("/latin1", "", "caf\u{e9}.nzb"),
        // One compression suffix is dropped, as for an upload of the same name.
        ("/twice", "", "twice.gz.nzb"),
        ("/api?t=get&id=abc&apikey=secret", "", "Unnamed NZB "),
    ] {
        let (app, db) = setup_with(&[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")]).await;
        let url = utf8_percent_encode(&format!("{base}{path}"), NON_ALPHANUMERIC).to_string();
        let query = format!("mode=addurl&name={url}{extra}&apikey=key");
        let (code, body) = send(&app, get(&query)).await;
        assert_eq!(code, StatusCode::OK, "{path}: {body}");
        let queued = db.queue().await.unwrap();
        let name = queued[0].file_name.as_str();
        if expected == "Unnamed NZB " {
            // Named by time only: nothing from the query string.
            let stamp = name
                .strip_prefix(expected)
                .and_then(|n| n.strip_suffix(".nzb"))
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
            assert!(stamp.is_some(), "{path}: {name}");
        } else {
            assert_eq!(name, expected, "{path}");
        }
    }
}

#[tokio::test]
async fn addurl_uses_the_saved_user_agent_on_every_hop() {
    use axum::middleware::{Next, from_fn};
    use axum::response::Redirect;
    use axum::routing::get as route;

    for (saved, sent) in [("MyClient/1.0", "MyClient/1.0"), (" ", "SABnzbd/5.2.0")] {
        let indexer = Router::new()
            .route("/start", route(|| async { Redirect::to("/job.nzb") }))
            .route("/job.nzb", route(|| async { NZB }))
            .layer(from_fn(move |req: Request<Body>, next: Next| async move {
                if !req.headers().get_all(header::USER_AGENT).iter().eq([sent]) {
                    return Err(StatusCode::FORBIDDEN);
                }
                Ok(next.run(req).await)
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, indexer).await });
        let (app, db) = setup_with(&[
            ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
            ("INFINIDYSK__SEARCH__USER_AGENT", saved),
        ])
        .await;

        let query = format!("mode=addurl&name={base}/start&apikey=key");
        let (code, body) = send(&app, get(&query)).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(db.queue().await.unwrap().len(), 1, "{saved:?}");
    }
}

#[tokio::test]
async fn addurl_follows_redirects_and_records_failures() {
    use axum::response::Redirect;
    use axum::routing::get as route;

    let indexer = Router::new()
        .route(
            "/r",
            route(|| async { Redirect::to("/get/job.nzb?apikey=secret") }),
        )
        .route(
            "/get/job.nzb",
            route(|headers: header::HeaderMap| async move {
                if headers
                    .get(header::USER_AGENT)
                    .is_some_and(|ua| ua == "SABnzbd/5.2.0")
                {
                    Ok(NZB)
                } else {
                    Err(StatusCode::FORBIDDEN)
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, indexer).await });
    // The test indexer runs on loopback, which needs the explicit opt-in.
    let (app, db) = setup_with(&[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")]).await;

    let (code, body) = send(&app, get(&format!("mode=addurl&name={base}/r&apikey=key"))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let queued = db.queue().await.unwrap();
    assert_eq!((queued.len(), queued[0].file_name.as_str()), (1, "job.nzb"));
    assert_eq!(
        body["nzo_ids"][0].as_str(),
        Some(queued[0].id.to_string().as_str())
    );

    for (url, reason) in [
        (
            "http://169.254.169.254/latest".to_owned(),
            "The URL points to a link-local or cloud-metadata address.",
        ),
        (
            format!("{base}/gone"),
            "The indexer answered 404 Not Found.",
        ),
    ] {
        let (code, body) = send(&app, get(&format!("mode=addurl&name={url}&apikey=key"))).await;
        assert_eq!(
            (code, &body["status"]),
            (StatusCode::OK, &Value::Bool(true))
        );
        let id = body["nzo_ids"][0].as_str().unwrap();
        let history = db.history().await.unwrap();
        let (failed, _) = history
            .iter()
            .find(|(h, _)| h.id.to_string() == id)
            .unwrap();
        assert_eq!(
            (failed.status, failed.fail_message.as_deref()),
            (JobStatus::Failed, Some(reason))
        );
    }
}

#[tokio::test]
async fn an_unnamed_addurl_takes_the_nzbs_own_meta_name() {
    use axum::routing::get as route;

    const NAMED_NZB: &str = r#"<?xml version="1.0"?><nzb><head><meta type="name">Meta Named Job</meta></head><file poster="p" date="0" subject="a.mkv"><groups><group>a.b</group></groups><segments><segment bytes="100" number="1">a@b</segment></segments></file></nzb>"#;
    let indexer = Router::new().route("/get", route(|| async { NAMED_NZB }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, indexer).await });
    // The test indexer runs on loopback, which needs the explicit opt-in.
    let (app, db) = setup_with(&[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")]).await;

    // No nzbname, and the URL path carries no .nzb file name either.
    let (code, body) = send(
        &app,
        get(&format!("mode=addurl&name={base}/get&apikey=key")),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let queued = db.queue().await.unwrap();
    assert_eq!(
        (
            queued.len(),
            queued[0].file_name.as_str(),
            queued[0].job_name.as_str()
        ),
        (1, "Meta Named Job.nzb", "Meta Named Job")
    );
}

/// The failure reason an `addurl` job lands in history with.
async fn addurl_failure(app: &Router, db: &Db, url: &str) -> String {
    let (code, body) = send(app, get(&format!("mode=addurl&name={url}&apikey=key"))).await;
    assert_eq!(
        (code, &body["status"]),
        (StatusCode::OK, &Value::Bool(true))
    );
    let id = body["nzo_ids"][0].as_str().unwrap();
    let history = db.history().await.unwrap();
    let (failed, _) = history
        .iter()
        .find(|(h, _)| h.id.to_string() == id)
        .unwrap();
    assert_eq!(failed.status, JobStatus::Failed);
    failed.fail_message.clone().unwrap()
}

#[tokio::test]
async fn addurl_refuses_local_addresses_until_opted_in() {
    use axum::routing::get as route;

    const PRIVATE_REFUSED: &str = "The URL points to a local or private address; Fetch NZBs from local addresses \
         (network.fetch_allow_private) is off.";
    let indexer = Router::new().route("/job.nzb", route(|| async { NZB }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, indexer).await });
    let (app, db) = setup().await;
    // A literal loopback address is refused before any DNS lookup or connection.
    assert_eq!(
        addurl_failure(&app, &db, &format!("http://{addr}/job.nzb")).await,
        PRIVATE_REFUSED
    );
    // A name resolving to loopback is refused in the resolver, before connecting.
    assert_eq!(
        addurl_failure(
            &app,
            &db,
            &format!("http://localhost:{}/job.nzb", addr.port())
        )
        .await,
        PRIVATE_REFUSED
    );
    // Link-local stays refused even with the opt-in.
    let (app, db) = setup_with(&[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")]).await;
    assert_eq!(
        addurl_failure(&app, &db, "http://169.254.169.254/latest").await,
        "The URL points to a link-local or cloud-metadata address."
    );
}

#[tokio::test]
async fn addurl_goes_only_to_allowlisted_hosts_while_the_allowlist_is_on() {
    use axum::routing::get as route;

    const ALLOWLIST_REFUSED: &str = "The host is not on the NZB-fetch allowlist.";
    let indexer = Router::new().route("/job.nzb", route(|| async { NZB }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, indexer).await });
    let url = format!("http://{addr}/job.nzb");

    // On with an empty list: nothing is fetched, not even the opted-in local address.
    let (app, db) = setup_with(&[
        ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
        ("INFINIDYSK__NETWORK__FETCH_ALLOWLIST_ENABLED", "true"),
    ])
    .await;
    assert_eq!(addurl_failure(&app, &db, &url).await, ALLOWLIST_REFUSED);

    // A manual entry admits the host.
    let (app, db) = setup_with(&[
        ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
        ("INFINIDYSK__NETWORK__FETCH_ALLOWLIST_ENABLED", "true"),
        ("INFINIDYSK__NETWORK__FETCH_ALLOW_HOSTS", r#"["127.0.0.1"]"#),
    ])
    .await;
    let (code, body) = send(&app, get(&format!("mode=addurl&name={url}&apikey=key"))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(db.queue().await.unwrap().len(), 1);

    // An enabled indexer's host needs no manual entry.
    let indexers =
        format!(r#"[{{"name":"local","url":"http://{addr}/","apiKey":"k","enabled":true}}]"#);
    let (app, db) = setup_with(&[
        ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
        ("INFINIDYSK__NETWORK__FETCH_ALLOWLIST_ENABLED", "true"),
        ("INFINIDYSK__INDEXERS__INDEXERS", &indexers),
    ])
    .await;
    let (code, body) = send(&app, get(&format!("mode=addurl&name={url}&apikey=key"))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(db.queue().await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_allowlisted_fetch_refuses_a_redirect_to_a_host_off_the_list() {
    use axum::response::Redirect;
    use axum::routing::get as route;

    const ALLOWLIST_REFUSED: &str = "The host is not on the NZB-fetch allowlist.";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let indexer = Router::new()
        .route(
            "/r",
            route(move || {
                let to = format!("http://127.0.0.1:{port}/job.nzb");
                async move { Redirect::to(&to) }
            }),
        )
        .route("/job.nzb", route(|| async { NZB }));
    tokio::spawn(async move { axum::serve(listener, indexer).await });

    // Every hop is checked: `localhost` is on the list, the address it redirects to is not.
    let (app, db) = setup_with(&[
        ("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true"),
        ("INFINIDYSK__NETWORK__FETCH_ALLOWLIST_ENABLED", "true"),
        ("INFINIDYSK__NETWORK__FETCH_ALLOW_HOSTS", r#"["localhost"]"#),
    ])
    .await;
    assert_eq!(
        addurl_failure(&app, &db, &format!("http://localhost:{port}/r")).await,
        ALLOWLIST_REFUSED
    );
}

/// An upload that carries `body` as `filename`, as a download client posts it.
fn upload(filename: &str, body: &[u8]) -> Request<Body> {
    let multipart = [
        format!(
            "--b\r\nContent-Disposition: form-data; name=\"nzbfile\"; filename=\"{filename}\"\r\n\r\n"
        )
        .as_bytes(),
        body,
        b"\r\n--b--\r\n",
    ]
    .concat();
    Request::post("/api?mode=addfile&cat=tv&apikey=key")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=b")
        .body(Body::from(multipart))
        .unwrap()
}

/// Two NZBs that differ, so both queue rather than one answering as a duplicate.
fn two_nzbs() -> [String; 2] {
    [
        NZB.replace("a.mkv", "one.mkv").replace("a@b", "one@b"),
        NZB.replace("a.mkv", "two.mkv").replace("a@b", "two@b"),
    ]
}

fn zip_of(members: &[(&str, &str)]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(&mut out);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, body) in members {
        writer.start_file(*name, options).unwrap();
        std::io::Write::write_all(&mut writer, body.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
    out.into_inner()
}

#[tokio::test]
async fn an_uploaded_zip_queues_one_job_per_nzb_it_holds() {
    let (app, db) = setup().await;
    let [one, two] = two_nzbs();
    let archive = zip_of(&[("one.nzb", &one), ("sub/two.nzb", &two)]);
    let (code, body) = send(&app, upload("nzbs.zip", &archive)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["nzo_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2, "{body}");

    let mut jobs = db.queue().await.unwrap();
    jobs.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    let [first, second] = &jobs[..] else {
        panic!(
            "{:?}",
            jobs.iter().map(|j| &j.file_name).collect::<Vec<_>>()
        )
    };
    assert_eq!(
        (first.file_name.as_str(), first.job_name.as_str()),
        ("one.nzb", "one")
    );
    // A member inside a folder is named by its own file name.
    assert_eq!(
        (second.file_name.as_str(), second.job_name.as_str()),
        ("two.nzb", "two")
    );
    let queued: Vec<String> = ids.into_iter().map(str::to_owned).collect();
    assert_eq!(queued, [first.id.to_string(), second.id.to_string()]);
}

#[tokio::test]
async fn a_member_that_does_not_parse_is_reported_failed_not_queued() {
    let (app, db) = setup().await;
    let [one, _] = two_nzbs();
    let archive = zip_of(&[("one.nzb", &one), ("broken.nzb", "<nzb>not xml")]);
    let (code, body) = send(&app, upload("nzbs.zip", &archive)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    // The member that did not parse is not an id the client is told it queued.
    assert_eq!(body["nzo_ids"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(db.queue().await.unwrap().len(), 1);
    let history = db.history().await.unwrap();
    assert_eq!(history.len(), 1, "{:?}", history.len());
    assert_eq!(history[0].0.status, JobStatus::Failed);
    assert_eq!(history[0].0.file_name, "broken.nzb");
}

#[tokio::test]
async fn a_broken_container_is_refused_and_lands_in_history_as_failed() {
    let (app, db) = setup().await;
    let (code, body) = send(&app, upload("nzbs.zip", b"PK\x03\x04 not really a zip")).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["status"], false);
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("archive")),
        "{body}"
    );
    assert_eq!(db.queue().await.unwrap(), []);
    let history = db.history().await.unwrap();
    assert_eq!(history.len(), 1, "{:?}", history.len());
    assert_eq!(history[0].0.status, JobStatus::Failed);
}

#[tokio::test]
async fn a_bzip2_upload_is_queued_and_stored_like_a_plain_one() {
    use std::io::Write as _;

    let (app, db) = setup().await;
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    bz.write_all(NZB.as_bytes()).unwrap();
    let multipart = [
        &b"--b\r\nContent-Disposition: form-data; name=\"nzbfile\"; filename=\"job.nzb.BZ2\"\r\n\r\n"[..],
        &bz.finish().unwrap(),
        b"\r\n--b--\r\n",
    ]
    .concat();
    let req = Request::post("/api?mode=addfile&cat=tv&apikey=key")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=b")
        .body(Body::from(multipart))
        .unwrap();
    let (code, body) = send(&app, req).await;
    assert_eq!(code, StatusCode::OK, "{body}");

    let (_, body) = send(&app, get("mode=queue&cat=tv&apikey=key")).await;
    assert_eq!(body["queue"]["slots"][0]["filename"], "job");
    let job = db.queue().await.unwrap().remove(0);
    assert_eq!(job.file_name, "job.nzb");
    let stored = db.blob(job.nzb_blob).await.unwrap().unwrap();
    assert_eq!(
        infinidysk_core::blob::decode_nzb(&stored).unwrap(),
        NZB.as_bytes()
    );
}

#[tokio::test]
async fn shared_category_consent_follows_all_submitters_after_history_pruning() {
    let indexer = Router::new().route("/job", axum::routing::get(|| async { NZB }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/job", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, indexer).await });

    for (keys, consent) in [
        (vec!["cleanup"], true),
        (vec!["key", "cleanup"], false),
        (vec!["cleanup", "key"], false),
    ] {
        // The test indexer runs on loopback, which needs the explicit opt-in.
        let (app, db) = setup_with(&[("INFINIDYSK__NETWORK__FETCH_ALLOW_PRIVATE", "true")]).await;
        for key in keys {
            let (_, body) = send(
                &app,
                get(&format!("mode=addurl&cat=Movies&name={url}&apikey={key}")),
            )
            .await;
            assert_eq!(body["status"], true, "{body}");
        }
        let (_, listing) = send(&app, get("mode=queue&apikey=cleanup")).await;
        assert!(listing["queue"]["slots"].is_array());
        let (_, denied) = send(&app, get("mode=queue&name=delete&apikey=cleanup")).await;
        assert_eq!(denied["error"], "API Key Incorrect");
        let jobs = db.queue().await.unwrap();
        assert_eq!(jobs.len(), 1);
        let job = &jobs[0];
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let category = Item::child(&content, "Movies", ItemKind::Directory).unwrap();
        let dir = Item::child(&category, "job", ItemKind::Directory).unwrap();
        let history = HistoryEntry {
            id: job.id,
            category: job.category.clone(),
            created_at: 1,
            file_name: job.file_name.clone(),
            job_name: job.job_name.clone(),
            status: JobStatus::Completed,
            total_bytes: 1,
            download_seconds: 1,
            fail_message: None,
            download_dir: Some(dir.id),
            nzb_blob: Some(job.nzb_blob),
            storage: None,
            indexer_name: None,
            external_id: None,
        };
        assert!(
            db.finish_job(&history, &[category, dir], &[], &[], &[])
                .await
                .unwrap()
        );
        assert_eq!(db.prune_history(2).await.unwrap(), 1);
        let roots = db.unread_roots(i64::MAX).await.unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].unread_consent, consent);
    }
}

#[tokio::test]
async fn legacy_external_nzo_id_works_for_queue_and_history_lookup_and_responses() {
    let (app, db) = setup().await;
    let multipart = format!(
        "--b\r\nContent-Disposition: form-data; name=\"nzbfile\"; filename=\"job.nzb\"\r\n\r\n{NZB}\r\n--b--\r\n"
    );
    let req = Request::post("/api?mode=addfile&cat=tv&apikey=key")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=b")
        .body(Body::from(multipart))
        .unwrap();
    let (_, body) = send(&app, req).await;
    assert_eq!(body["status"], true, "{body}");
    let job = db.queue().await.unwrap().remove(0);
    let ext_id = "custom-arr-nzo-42";
    db.import_legacy_job_ids(&[(ext_id.to_owned(), job.id)])
        .await
        .unwrap();

    // Queue listing reports the preserved external nzo_id verbatim.
    let (_, body) = send(&app, get("mode=queue&apikey=key")).await;
    assert_eq!(body["queue"]["slots"][0]["nzo_id"], ext_id);

    // Pausing by the external nzo_id succeeds and echoes it back.
    let (_, body) = send(
        &app,
        get(&format!("mode=queue&name=pause&value={ext_id}&apikey=key")),
    )
    .await;
    assert_eq!(body["status"], true, "{body}");
    assert_eq!(body["nzo_ids"], serde_json::json!([ext_id]));
    assert!(db.queue().await.unwrap()[0].paused);

    // Move the job to history and verify nzo_ids filter, response, and delete all work.
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let category = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let dir = Item::child(&category, "job", ItemKind::Directory).unwrap();
    let history = HistoryEntry {
        id: job.id,
        category: job.category.clone(),
        created_at: 1,
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        status: JobStatus::Completed,
        total_bytes: 1,
        download_seconds: 1,
        fail_message: None,
        download_dir: Some(dir.id),
        nzb_blob: Some(job.nzb_blob),
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    assert!(
        db.finish_job(&history, &[category, dir], &[], &[], &[])
            .await
            .unwrap()
    );

    let (code, body) = send(
        &app,
        get(&format!("mode=history&nzo_ids={ext_id}&apikey=key")),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["history"]["slots"].as_array().unwrap().len(), 1);
    assert_eq!(body["history"]["slots"][0]["nzo_id"], ext_id);

    let (_, body) = send(
        &app,
        get(&format!(
            "mode=history&name=delete&value={ext_id}&apikey=key"
        )),
    )
    .await;
    assert_eq!(body["status"], true, "{body}");
    assert_eq!(db.history().await.unwrap().len(), 0);
}

#[tokio::test]
async fn server_stats_and_status_report_every_configured_provider() {
    let (app, _db) = setup().await;
    let (code, body) = send(&app, get("mode=server_stats&apikey=key")).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    // The disabled provider is configured too, so it keeps its entry.
    assert_eq!(body["servers"].as_object().unwrap().len(), 2, "{body}");
    for field in ["day", "week", "month", "total"] {
        assert!(body[field].is_u64(), "{field}: {body}");
    }
    for name in ["news.example", "old.example"] {
        let server = &body["servers"][name];
        for field in [
            "day",
            "week",
            "month",
            "total",
            "daily",
            "articles_tried",
            "articles_success",
            "articles_failed",
        ] {
            assert!(!server[field].is_null(), "{field} missing from {body}");
        }
        // No metrics history in this app, so no window traffic is reported rather than
        // zeroes standing in for a store that never ran.
        assert!(server["daily"].as_object().unwrap().is_empty(), "{body}");
        assert_eq!(server["total"], 0);
    }

    let (code, body) = send(&app, get("mode=status&apikey=key")).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let servers = body["status"]["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2, "{body}");
    assert_eq!(servers[0]["servername"], "news.example");
    assert_eq!(servers[0]["serveractive"], true);
    assert_eq!(servers[0]["servertotalconn"], 1);
    assert_eq!(servers[0]["serveractiveconn"], 0);
    assert_eq!(servers[0]["serverbps"], "0");
    assert_eq!(servers[0]["serveroptional"], 0);
    // A configured but disabled provider keeps its settings and runs no connections.
    assert_eq!(servers[1]["servername"], "old.example");
    assert_eq!(servers[1]["serveractive"], false);
    assert_eq!(servers[1]["servertotalconn"], 3);
    assert_eq!(servers[1]["serveractiveconn"], 0);
}

/// SABnzbd lists a server under its name, so two providers sharing one would collapse into
/// a single entry; the second carries its id instead and both stay in the answer.
#[tokio::test]
async fn a_repeated_provider_name_keeps_both_servers_and_their_sums() {
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    let (app, _db) = setup_with_providers(vec![
        provider("news.example", first, true, 2),
        provider("news.example", second, true, 5),
    ])
    .await;

    let (code, body) = send(&app, get("mode=server_stats&apikey=key")).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let servers = body["servers"].as_object().unwrap();
    assert_eq!(servers.len(), 2, "{body}");
    // The first provider keeps the plain name; the second one names its id.
    let named = format!("news.example ({})", &second.to_string()[..8]);
    for name in ["news.example", named.as_str()] {
        let server = &servers[name];
        assert!(server.is_object(), "{name} missing from {body}");
        for field in [
            "day",
            "week",
            "month",
            "total",
            "daily",
            "articles_tried",
            "articles_success",
            "articles_failed",
        ] {
            assert!(!server[field].is_null(), "{field} missing from {body}");
        }
        assert_eq!(server["total"], 0, "{body}");
    }
    // Both providers count towards the sums above the entries, once each.
    assert_eq!(body["total"], 0, "{body}");

    let (code, body) = send(&app, get("mode=status&apikey=key")).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let servers = body["status"]["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2, "{body}");
    for server in servers {
        assert_eq!(server["servername"], "news.example");
        assert_eq!(server["serveractive"], true);
    }
    assert_eq!(
        [
            servers[0]["servertotalconn"].as_u64(),
            servers[1]["servertotalconn"].as_u64()
        ],
        [Some(2), Some(5)],
        "{body}"
    );
}

#[tokio::test]
async fn warnings_report_the_newest_events_first_and_clear() {
    let (app, _db, notifier) = setup_and_notifier(&[]).await;
    let (code, body) = send(&app, get("mode=warnings&apikey=key")).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(body["warnings"].as_array().unwrap().is_empty(), "{body}");

    notifier.emit(
        EventKind::HealthFailed,
        "Health check failed: the article is gone",
        Some("file".to_owned()),
    );
    notifier.emit(
        EventKind::HealthRepaired,
        "A broken file was replaced.",
        None,
    );
    let (_, body) = send(&app, get("mode=warnings&apikey=key")).await;
    let warnings = body["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{body}");
    assert_eq!(warnings[0]["text"], "A broken file was replaced.");
    assert_eq!(warnings[0]["type"], "WARNING");
    assert_eq!(
        warnings[1]["text"],
        "Health check failed: the article is gone"
    );
    assert_eq!(warnings[1]["type"], "ERROR");
    assert!(warnings[0]["time"].as_i64().unwrap() > 0, "{body}");

    let (code, body) = send(&app, get("mode=warnings&name=clear&apikey=key")).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(body["warnings"].as_array().unwrap().is_empty(), "{body}");
    let (_, body) = send(&app, get("mode=warnings&apikey=key")).await;
    assert!(body["warnings"].as_array().unwrap().is_empty(), "{body}");
}
