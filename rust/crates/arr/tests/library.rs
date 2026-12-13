//! Searching a library file's media again without dropping the Arr's record of it.
#![allow(clippy::disallowed_methods)] // Tests talk to loopback servers directly (#630).
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use infinidysk_arr::library::{self, Media};
use infinidysk_arr::{Arr, Profile};
use serde_json::{Value, json};
use tokio::net::TcpListener;

type Log = Arc<Mutex<Vec<(String, Value)>>>;

/// Answers `GET /api` as Sonarr v4 does and every other call with `answer`; logs the calls
/// that change something with their body.
async fn sonarr(
    answer: impl Fn(&str, &str) -> Value + Clone + Send + Sync + 'static,
) -> (Arr, Log) {
    let log: Log = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/sonarr", listener.local_addr().unwrap());
    let handler = {
        let log = Arc::clone(&log);
        move |req: Request| {
            let log = Arc::clone(&log);
            let answer = answer.clone();
            async move {
                assert_eq!(req.headers()["X-Sonarr-Client"], "infinidysk");
                let path = req.uri().path().trim_start_matches("/sonarr").to_owned();
                let method = req.method().to_string();
                if path == "/api" {
                    return Json(json!({ "current": "v3", "deprecated": [] })).into_response();
                }
                if method != "GET" {
                    let body: Value = serde_json::from_slice(
                        &axum::body::to_bytes(req.into_body(), usize::MAX)
                            .await
                            .unwrap(),
                    )
                    .unwrap_or(Value::Null);
                    log.lock().unwrap().push((format!("{method} {path}"), body));
                    return Json(json!({ "id": 7 })).into_response();
                }
                let response: Response =
                    Json(answer(&path, req.uri().query().unwrap_or_default())).into_response();
                response
            }
        }
    };
    let app = axum::Router::new().fallback(handler);
    tokio::spawn(async move { axum::serve(listener, app).await });
    let arr = Arr {
        id: uuid::Uuid::nil(),
        name: "sonarr".to_owned(),
        profile: Profile::Sonarr,
        url,
        api_key: "k".to_owned(),
    };
    (arr, log)
}

fn calls(log: &Log) -> Vec<(String, Value)> {
    std::mem::take(&mut *log.lock().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn searching_the_media_again_keeps_the_library_file() {
    let http = reqwest::Client::new();
    let (arr, log) = sonarr(|path, _query| match path {
        "/api/v3/episode" => json!([
            { "id": 101, "episodeFileId": 9, "monitored": true },
            { "id": 102, "episodeFileId": 10, "monitored": true },
        ]),
        _ => json!({}),
    })
    .await;

    let media = Media::Series(5);
    let monitored = library::monitored(&http, &arr, media).await.unwrap();
    let ids: Vec<i64> = monitored
        .iter()
        .filter(|(_, file)| *file == 9)
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(ids, [101]);

    library::search_media(&http, &arr, media, &ids)
        .await
        .unwrap();
    assert_eq!(
        calls(&log),
        [(
            "POST /api/v3/command".to_owned(),
            json!({ "name": "EpisodeSearch", "episodeIds": [101] })
        )],
        "a search, and no call that drops the file record"
    );

    // Nothing monitored points at the file: no command is sent.
    library::search_media(&http, &arr, media, &[])
        .await
        .unwrap();
    assert_eq!(calls(&log), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn searching_a_movie_again_uses_the_movie_command() {
    let http = reqwest::Client::new();
    let (arr, log) = sonarr(|_path, _query| json!({})).await;

    library::search_media(&http, &arr, Media::Movie(12), &[34])
        .await
        .unwrap();
    assert_eq!(
        calls(&log),
        [(
            "POST /api/v3/command".to_owned(),
            json!({ "name": "MoviesSearch", "movieIds": [34] })
        )]
    );
}
