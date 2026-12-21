//! `inventory::files`: an Arr's whole library, batched per profile, and refused when any
//! answer is incomplete.
#![allow(clippy::disallowed_methods)] // Tests talk to loopback servers directly (#630).
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::Request;
use infinidysk_arr::inventory::{self, LibraryFile};
use infinidysk_arr::{Arr, Error, Profile};
use serde_json::{Value, json};
use tokio::net::TcpListener;

type Log = Arc<Mutex<Vec<String>>>;

/// An Arr that answers `GET` through `answer`; every request is logged as `path?query`.
async fn arr(
    profile: Profile,
    answer: impl Fn(&str, &str) -> Value + Clone + Send + Sync + 'static,
) -> (Arr, Log) {
    let log: Log = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handler = {
        let log = Arc::clone(&log);
        move |req: Request| {
            let log = Arc::clone(&log);
            let answer = answer.clone();
            async move {
                let path = req.uri().path().to_owned();
                let query = req.uri().query().unwrap_or_default().to_owned();
                if query.is_empty() {
                    log.lock().unwrap().push(path.clone());
                } else {
                    log.lock().unwrap().push(format!("{path}?{query}"));
                }
                Json(answer(&path, &query))
            }
        }
    };
    tokio::spawn(async move { axum::serve(listener, axum::Router::new().fallback(handler)).await });
    let arr = Arr {
        id: uuid::Uuid::new_v4(),
        name: "arr".to_owned(),
        profile,
        url,
        api_key: "k".to_owned(),
    };
    (arr, log)
}

fn file(id: i64) -> LibraryFile {
    LibraryFile {
        id,
        path: format!("/media/{id}.mkv"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_radarr_library_is_listed_in_batches_of_one_hundred_movies() {
    let (radarr, log) = arr(Profile::Radarr, |path, query| match path {
        "/api/v3/system/status" => json!({ "appName": "Radarr", "version": "5.2.0" }),
        "/api/v3/movie" => Value::Array((1..=150).map(|id| json!({ "id": id })).collect()),
        "/api/v3/moviefile" => Value::Array(
            query
                .split('&')
                .filter_map(|pair| pair.strip_prefix("movieId="))
                .map(|id| {
                    let id: i64 = id.parse().unwrap();
                    json!({ "id": id, "path": format!("/media/{id}.mkv") })
                })
                .collect(),
        ),
        other => panic!("unexpected {other}"),
    })
    .await;

    let files = inventory::files(&reqwest::Client::new(), &radarr)
        .await
        .expect("inventory")
        .expect("movies");

    assert_eq!(files.len(), 150);
    assert_eq!(files.first(), Some(&file(1)));
    assert_eq!(files.last(), Some(&file(150)));
    let calls = log.lock().unwrap().clone();
    assert_eq!(calls[0], "/api/v3/system/status");
    assert_eq!(calls[1], "/api/v3/movie");
    assert_eq!(calls[2].matches("movieId=").count(), 100);
    assert_eq!(calls[3].matches("movieId=").count(), 50);
    assert_eq!(calls.len(), 4, "{calls:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sonarr_library_walks_series_then_their_episode_files() {
    let (sonarr, log) = arr(Profile::Sonarr, |path, _query| match path {
        "/api" => json!({ "current": "v3", "deprecated": [] }),
        "/api/v3/system/status" => json!({ "appName": "Sonarr", "version": "4.0.0" }),
        "/api/v3/series" => json!([{ "id": 7 }, { "id": 8 }]),
        "/api/v3/episodefile" => json!([
            { "id": 100, "path": "/tv/show/s01e01.mkv" },
            { "id": 101, "path": "/tv/show/s01e02.mkv" }
        ]),
        other => panic!("unexpected {other}"),
    })
    .await;

    let files = inventory::files(&reqwest::Client::new(), &sonarr)
        .await
        .expect("inventory")
        .expect("series");

    assert_eq!(
        files.first().map(|f| f.path.as_str()),
        Some("/tv/show/s01e01.mkv")
    );
    assert_eq!(files.len(), 4);
    assert_eq!(
        *log.lock().unwrap(),
        [
            "/api/v3/system/status",
            "/api",
            "/api/v3/series",
            "/api/v3/episodefile?seriesId=7",
            "/api/v3/episodefile?seriesId=8",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lidarr_and_chaptarr_ask_their_own_parent_endpoint() {
    let (lidarr, lidarr_log) = arr(Profile::Lidarr, |path, query| match path {
        "/api/v1/system/status" => json!({ "appName": "Lidarr", "version": "2.0.0" }),
        "/api/v1/artist" => json!([{ "id": 3 }]),
        "/api/v1/trackfile" => {
            assert_eq!(query, "artistId=3");
            json!([{ "id": 30, "path": "/music/a.flac" }])
        }
        other => panic!("unexpected {other}"),
    })
    .await;
    let files = inventory::files(&reqwest::Client::new(), &lidarr)
        .await
        .expect("inventory")
        .expect("tracks");
    assert_eq!(
        files,
        [LibraryFile {
            id: 30,
            path: "/music/a.flac".to_owned()
        }]
    );
    assert_eq!(
        *lidarr_log.lock().unwrap(),
        [
            "/api/v1/system/status",
            "/api/v1/artist",
            "/api/v1/trackfile?artistId=3"
        ]
    );

    let (chaptarr, chaptarr_log) = arr(Profile::Chaptarr, |path, query| match path {
        "/api/v1/system/status" => json!({ "appName": "Chaptarr", "version": "1.1.0" }),
        "/api/v1/author" => json!([{ "id": 4 }]),
        "/api/v1/bookfile" => {
            assert_eq!(query, "authorId=4");
            json!([{ "id": 40, "path": "/books/a.epub" }])
        }
        other => panic!("unexpected {other}"),
    })
    .await;
    let files = inventory::files(&reqwest::Client::new(), &chaptarr)
        .await
        .expect("inventory")
        .expect("books");
    assert_eq!(
        files,
        [LibraryFile {
            id: 40,
            path: "/books/a.epub".to_owned()
        }]
    );
    assert_eq!(
        *chaptarr_log.lock().unwrap(),
        [
            "/api/v1/system/status",
            "/api/v1/author",
            "/api/v1/bookfile?authorId=4"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn whisparr_from_v3_holds_movies_and_before_that_series() {
    let (whisparr, log) = arr(Profile::Whisparr, |path, _query| match path {
        "/api/v3/system/status" => json!({ "appName": "Whisparr", "version": "3.1.0" }),
        "/api/v3/movie" => json!([{ "id": 5 }]),
        "/api/v3/moviefile" => json!([{ "id": 50, "path": "/movies/a.mkv" }]),
        other => panic!("unexpected {other}"),
    })
    .await;
    let files = inventory::files(&reqwest::Client::new(), &whisparr)
        .await
        .expect("inventory")
        .expect("movies");
    assert_eq!(files.len(), 1);
    assert_eq!(
        *log.lock().unwrap(),
        [
            "/api/v3/system/status",
            "/api/v3/movie",
            "/api/v3/moviefile?movieId=5"
        ]
    );

    let (whisparr, log) = arr(Profile::Whisparr, |path, query| match path {
        "/api/v3/system/status" => json!({ "appName": "Whisparr", "version": "2.2.0" }),
        "/api/v3/series" => json!([{ "id": 6 }]),
        "/api/v3/episodefile" => {
            assert_eq!(query, "seriesId=6");
            json!([{ "id": 60, "path": "/scenes/a.mkv" }])
        }
        other => panic!("unexpected {other}"),
    })
    .await;
    let files = inventory::files(&reqwest::Client::new(), &whisparr)
        .await
        .expect("inventory")
        .expect("series");
    assert_eq!(files.len(), 1);
    assert_eq!(
        *log.lock().unwrap(),
        [
            "/api/v3/system/status",
            "/api/v3/series",
            "/api/v3/episodefile?seriesId=6"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sportarr_has_no_file_listing_at_all() {
    let (sportarr, log) = arr(Profile::Sportarr, |path, _query| match path {
        "/api/v3/system/status" => json!({ "appName": "Sportarr", "sportarrVersion": "1.0.0" }),
        other => panic!("unexpected {other}"),
    })
    .await;

    assert!(
        inventory::files(&reqwest::Client::new(), &sportarr)
            .await
            .expect("inventory")
            .is_none()
    );
    assert_eq!(*log.lock().unwrap(), ["/api/v3/system/status"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_library_entry_without_an_id_is_refused() {
    let (radarr, _log) = arr(Profile::Radarr, |path, _query| match path {
        "/api/v3/system/status" => json!({ "appName": "Radarr", "version": "5.2.0" }),
        "/api/v3/movie" => json!([{ "title": "no id" }]),
        "/api/v3/moviefile" => json!([]),
        other => panic!("unexpected {other}"),
    })
    .await;

    let error = inventory::files(&reqwest::Client::new(), &radarr)
        .await
        .expect_err("a partial inventory would look like deleted files");
    assert!(
        matches!(error, Error::Unexpected("library entry without id")),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_library_file_without_a_path_is_refused() {
    let (radarr, _log) = arr(Profile::Radarr, |path, _query| match path {
        "/api/v3/system/status" => json!({ "appName": "Radarr", "version": "5.2.0" }),
        "/api/v3/movie" => json!([{ "id": 1 }]),
        "/api/v3/moviefile" => json!([{ "id": 9 }]),
        other => panic!("unexpected {other}"),
    })
    .await;

    let error = inventory::files(&reqwest::Client::new(), &radarr)
        .await
        .expect_err("a file without a path is not a library file");
    assert!(
        matches!(error, Error::Unexpected("library file without path")),
        "{error}"
    );
}
