//! Indexer feeds (#580): the poller lists each release once, respects the poll interval and
//! lets a failing feed warn without holding up the others.

#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use infinidysk::config::FeedSource;
use infinidysk::feeds::Feeds;
use infinidysk_db::Db;
use infinidysk_http::policy::Policy;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn rss(items: &[(&str, &str)]) -> String {
    use std::fmt::Write as _;
    let mut listed = String::new();
    for (guid, title) in items {
        write!(
            listed,
            "<item><title>{title}</title><guid>{guid}</guid>\
             <link>http://indexer.invalid/getnzb/{guid}.nzb</link></item>"
        )
        .unwrap();
    }
    let items = listed;
    format!(
        "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>t</title>{items}</channel></rss>"
    )
}

#[derive(Clone, Default)]
struct Served {
    body: Arc<Mutex<String>>,
    hits: Arc<AtomicUsize>,
}

async fn serve(path: &'static str, served: Served) -> SocketAddr {
    async fn feed(State(s): State<Served>) -> (StatusCode, String) {
        s.hits.fetch_add(1, Ordering::SeqCst);
        (StatusCode::OK, s.body.lock().unwrap().clone())
    }
    let app = Router::new().route(path, get(feed)).with_state(served);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

async fn db() -> Db {
    Db::connect(&format!(
        "sqlite:{}",
        std::env::temp_dir()
            .join(format!("infinidysk-feeds-{}.sqlite", Uuid::new_v4()))
            .display()
    ))
    .await
    .unwrap()
}

fn policy() -> Policy {
    Policy {
        allow_private: true,
        ..Policy::default()
    }
}

fn source(category: &str, url: String, include: &str, exclude: &str) -> FeedSource {
    FeedSource {
        id: category.to_owned(),
        category: category.to_owned(),
        url: infinidysk::config::Secret(url),
        poll_interval_minutes: 5,
        include_regex: include.to_owned(),
        exclude_regex: exclude.to_owned(),
    }
}

#[tokio::test]
async fn a_release_lists_once_across_polls_and_filters_apply() {
    let served = Served::default();
    *served.body.lock().unwrap() = rss(&[
        ("g1", "Alpha.2160p"),
        ("g2", "Beta.720p"),
        ("g3", "Gamma.2160p.Sample"),
    ]);
    let addr = serve("/rss", served.clone()).await;
    let feeds = vec![source(
        "tv",
        format!("http://{addr}/rss"),
        "2160p",
        "sample",
    )];
    let poller = Arc::new(Feeds::new(db().await));
    let cancel = CancellationToken::new();
    let t0 = Instant::now();

    poller.poll_due(&feeds, &policy(), t0, &cancel).await;
    let first = poller.matches(&feeds, "tv").await.unwrap();
    assert_eq!(first.len(), 1, "include and exclude patterns apply");
    assert_eq!(first[0].guid, "g1");
    assert!(first[0].first_seen_ms.is_some());

    // A later poll that lists the same release again lists nothing new.
    *served.body.lock().unwrap() = rss(&[("g1", "Alpha.2160p"), ("g4", "Delta.2160p")]);
    poller
        .poll_due(&feeds, &policy(), t0 + Duration::from_secs(301), &cancel)
        .await;
    let guids: Vec<String> = poller
        .matches(&feeds, "tv")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.guid)
        .collect();
    assert_eq!(guids.len(), 2);
    assert!(guids.contains(&"g1".to_owned()) && guids.contains(&"g4".to_owned()));
    assert!(poller.matches(&feeds, "movies").await.unwrap().is_empty());
}

#[tokio::test]
async fn a_release_queued_from_the_list_leaves_it_for_good() {
    let served = Served::default();
    *served.body.lock().unwrap() = rss(&[("g1", "Alpha"), ("g2", "Beta")]);
    let addr = serve("/rss", served.clone()).await;
    let feeds = vec![source("tv", format!("http://{addr}/rss"), "", "")];
    let database = db().await;
    let poller = Arc::new(Feeds::new(database.clone()));
    let cancel = CancellationToken::new();
    let t0 = Instant::now();
    poller.poll_due(&feeds, &policy(), t0, &cancel).await;

    database
        .mark_feed_item_enqueued("tv", "g1", "Alpha", Some("hash"), 1)
        .await
        .unwrap();
    let after: Vec<String> = poller
        .matches(&feeds, "tv")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.guid)
        .collect();
    assert_eq!(after, ["g2"]);
    // The feed keeps listing it; it stays out.
    poller
        .poll_due(&feeds, &policy(), t0 + Duration::from_secs(301), &cancel)
        .await;
    assert_eq!(poller.matches(&feeds, "tv").await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_release_already_queued_by_name_is_not_listed() {
    use infinidysk_core::JobId;
    let served = Served::default();
    *served.body.lock().unwrap() = rss(&[("g1", "Alpha"), ("g2", "Beta")]);
    let addr = serve("/rss", served).await;
    let feeds = vec![source("tv", format!("http://{addr}/rss"), "", "")];
    let database = db().await;
    let entry = infinidysk_db::QueueEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "alpha.nzb".to_owned(),
        job_name: "Alpha".to_owned(),
        category: "tv".to_owned(),
        priority: 0,
        post_processing: 0,
        nzb_blob: infinidysk_core::BlobId::new(),
        nzb_size: 1,
        total_bytes: 1,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    database.enqueue(&entry, b"x").await.unwrap();
    let poller = Arc::new(Feeds::new(database));
    poller
        .poll_due(&feeds, &policy(), Instant::now(), &CancellationToken::new())
        .await;
    let titles: Vec<String> = poller
        .matches(&feeds, "tv")
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.title)
        .collect();
    assert_eq!(titles, ["Beta"]);
}

#[tokio::test]
async fn the_poll_interval_is_respected_and_a_failing_feed_does_not_block_others() {
    let good = Served::default();
    *good.body.lock().unwrap() = rss(&[("g1", "Alpha")]);
    let good_addr = serve("/rss", good.clone()).await;
    let broken = Served::default();
    *broken.body.lock().unwrap() = "<rss><channel>".to_owned();
    let broken_addr = serve("/rss", broken.clone()).await;
    let feeds = vec![
        source("tv", format!("http://{broken_addr}/rss"), "", ""),
        source("movies", format!("http://{good_addr}/rss"), "", ""),
    ];
    let poller = Arc::new(Feeds::new(db().await));
    let cancel = CancellationToken::new();
    let t0 = Instant::now();

    poller.poll_due(&feeds, &policy(), t0, &cancel).await;
    assert_eq!(good.hits.load(Ordering::SeqCst), 1);
    assert_eq!(broken.hits.load(Ordering::SeqCst), 1);
    assert_eq!(poller.matches(&feeds, "movies").await.unwrap().len(), 1);
    let views = poller.views(&feeds);
    assert!(views[0].error.is_some(), "the broken feed reports why");
    assert!(
        !views[0].error.as_ref().unwrap().contains("127.0.0.1"),
        "the address stays out of the message"
    );
    assert!(views[1].error.is_none());

    // Before the interval is over nothing is polled; after it, both are.
    poller
        .poll_due(&feeds, &policy(), t0 + Duration::from_secs(299), &cancel)
        .await;
    assert_eq!(good.hits.load(Ordering::SeqCst), 1);
    poller
        .poll_due(&feeds, &policy(), t0 + Duration::from_secs(301), &cancel)
        .await;
    assert_eq!(good.hits.load(Ordering::SeqCst), 2);
    assert_eq!(broken.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_feed_on_a_private_address_is_refused_by_the_network_policy() {
    let served = Served::default();
    *served.body.lock().unwrap() = rss(&[("g1", "Alpha")]);
    let addr = serve("/rss", served.clone()).await;
    let feeds = vec![source("tv", format!("http://{addr}/rss"), "", "")];
    let poller = Arc::new(Feeds::new(db().await));
    poller
        .poll_due(
            &feeds,
            &Policy::default(),
            Instant::now(),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(served.hits.load(Ordering::SeqCst), 0, "never connected");
    assert!(poller.views(&feeds)[0].error.is_some());
    assert!(poller.matches(&feeds, "tv").await.unwrap().is_empty());
}
