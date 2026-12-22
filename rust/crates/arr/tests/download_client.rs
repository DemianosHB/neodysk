//! Creating this install as a SABnzbd download client from the schema each Arr returns.
#![allow(clippy::disallowed_methods)] // Tests talk to loopback servers directly (#630).
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use infinidysk_arr::{Arr, Error, NewSabClient, Profile, add_sab_client};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// The bodies of the clients the mock was asked to create.
type Created = Arc<Mutex<Vec<Value>>>;

/// An Arr offering `schema`, holding one client named `neodysk`, and answering a create
/// with `refusal` when there is one.
async fn arr(profile: Profile, schema: Value, refusal: Option<Value>) -> (Arr, Created) {
    let created: Created = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::clone(&created);
    let app = axum::Router::new().fallback(move |req: Request| {
        let (log, schema, refusal) = (Arc::clone(&log), schema.clone(), refusal.clone());
        async move {
            let path = req.uri().path().to_owned();
            let response: Response = if path.ends_with("/downloadclient/schema") {
                Json(schema).into_response()
            } else if path.ends_with("/downloadclient") && req.method() == Method::GET {
                Json(json!([{ "id": 1, "name": "neodysk" }])).into_response()
            } else if path.ends_with("/downloadclient") {
                let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap();
                log.lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap());
                match refusal {
                    Some(refusal) => (StatusCode::BAD_REQUEST, Json(refusal)).into_response(),
                    None => (StatusCode::CREATED, Json(json!({ "id": 2 }))).into_response(),
                }
            } else {
                StatusCode::NOT_FOUND.into_response()
            };
            response
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    let arr = Arr {
        id: uuid::Uuid::nil(),
        name: "arr".to_owned(),
        profile,
        url,
        api_key: "k".to_owned(),
    };
    (arr, created)
}

fn schema(category_fields: &[&str]) -> Value {
    let mut fields: Vec<Value> = ["host", "port", "useSsl", "urlBase", "apiKey", "username"]
        .iter()
        .map(|name| json!({ "name": name, "value": null }))
        .collect();
    fields.extend(
        category_fields
            .iter()
            .map(|name| json!({ "name": name, "value": "default" })),
    );
    json!([
        { "implementation": "Nzbget", "fields": [] },
        { "implementation": "Sabnzbd", "configContract": "SabnzbdSettings", "protocol": "usenet",
          "fields": fields, "presets": [] },
    ])
}

fn ours() -> NewSabClient {
    NewSabClient {
        host: "neodysk".to_owned(),
        port: 3000,
        use_ssl: false,
        url_base: "/nd".to_owned(),
        api_key: "sab-secret".to_owned(),
        category: "tv".to_owned(),
    }
}

fn field<'a>(client: &'a Value, name: &str) -> &'a Value {
    &client["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == name)
        .unwrap()["value"]
}

#[tokio::test]
async fn every_servarr_profile_gets_a_client_built_from_its_schema() {
    // Sonarr's `GET /api` is not found here, which selects its v3 API.
    for (profile, categories) in [
        (Profile::Sonarr, &["tvCategory"][..]),
        (Profile::Radarr, &["movieCategory"]),
        (Profile::Lidarr, &["musicCategory"]),
        (Profile::Whisparr, &["movieCategory"]),
        (Profile::Chaptarr, &["audiobookCategory", "ebookCategory"]),
    ] {
        let (arr, created) = arr(profile, schema(categories), None).await;
        let name = add_sab_client(&reqwest::Client::new(), &arr, &ours())
            .await
            .unwrap();
        // The name the user's own client has is left to it.
        assert_eq!(name, "neodysk 2", "{profile:?}");
        let created = created.lock().unwrap().clone();
        assert_eq!(created.len(), 1, "{profile:?}");
        let client = &created[0];
        assert_eq!(client["name"], "neodysk 2");
        assert_eq!(client["enable"], true);
        assert_eq!(client["configContract"], "SabnzbdSettings");
        assert_eq!(field(client, "host"), "neodysk");
        assert_eq!(field(client, "port"), 3000);
        assert_eq!(field(client, "useSsl"), false);
        assert_eq!(field(client, "urlBase"), "/nd");
        assert_eq!(field(client, "apiKey"), "sab-secret");
        for category in categories {
            assert_eq!(field(client, category), "tv", "{profile:?} {category}");
        }
    }
}

#[tokio::test]
async fn the_arrs_own_test_is_returned_without_the_key() {
    let refusal = json!([{ "propertyName": "Host", "errorMessage": "Unable to connect with sab-secret",
        "attemptedValue": "sab-secret" }]);
    let (arr, _) = arr(Profile::Sonarr, schema(&["tvCategory"]), Some(refusal)).await;
    let error = add_sab_client(&reqwest::Client::new(), &arr, &ours())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Unable to connect"), "{error}");
    assert!(!error.contains("sab-secret"), "{error}");
}

#[tokio::test]
async fn a_schema_without_sabnzbd_creates_nothing() {
    let (arr, created) = arr(
        Profile::Radarr,
        json!([{ "implementation": "Nzbget" }]),
        None,
    )
    .await;
    let result = add_sab_client(&reqwest::Client::new(), &arr, &ours()).await;
    assert!(matches!(result, Err(Error::Unexpected(_))), "{result:?}");
    assert!(created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sportarr_is_left_to_the_user() {
    let (arr, created) = arr(Profile::Sportarr, schema(&["category"]), None).await;
    let result = add_sab_client(&reqwest::Client::new(), &arr, &ours()).await;
    assert!(matches!(result, Err(Error::Unexpected(_))), "{result:?}");
    assert!(created.lock().unwrap().is_empty());
}
