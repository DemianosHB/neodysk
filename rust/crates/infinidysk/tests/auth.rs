//! The admin login lifecycle: setup, sessions, password change and the admin API key.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use infinidysk::auth::{Auth, router};
use infinidysk::config::ConfigStore;
use infinidysk_core::ItemId;
use infinidysk_db::Db;
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tower::ServiceExt;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::prelude::{
    CreationChallengeResponse, RequestChallengeResponse, Url,
};
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

struct Reply {
    code: StatusCode,
    cookie: Option<String>,
    /// The full `Set-Cookie` header, attributes included.
    set_cookie: Option<String>,
    body: Value,
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    auth: Option<(&str, &str)>,
    body: &str,
) -> Reply {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some((name, value)) = auth {
        req = req.header(name, value);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let code = res.status();
    let set_cookie = res
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().to_owned());
    let cookie = set_cookie
        .as_deref()
        .map(|v| v.split(';').next().unwrap().to_owned());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Reply {
        code,
        cookie,
        set_cookie,
        body,
    }
}

#[tokio::test]
async fn setup_login_password_change_and_api_key() {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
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
    ];
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let app = router(Arc::new(Auth::load(db.clone(), config).await.unwrap()));
    let change = r#"{"current_password":"password1","password":"password2"}"#;

    let r = send(&app, "GET", "/api/v1/auth", None, "").await;
    assert_eq!(
        (r.body["setup_required"].as_bool(), r.body["user"].is_null()),
        (Some(true), true)
    );
    let r = send(&app, "PUT", "/api/v1/auth/password", None, change).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    let short = r#"{"username":"admin","password":"short"}"#;
    assert_eq!(
        send(&app, "POST", "/api/v1/auth/setup", None, short)
            .await
            .code,
        StatusCode::BAD_REQUEST
    );

    let first = r#"{"username":"admin","password":"password1"}"#;
    let r = send(&app, "POST", "/api/v1/auth/setup", None, first).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let session = r.cookie.unwrap();
    let r = send(&app, "POST", "/api/v1/auth/setup", None, first).await;
    assert_eq!(r.code, StatusCode::CONFLICT);
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &session)), "").await;
    assert_eq!(r.body["user"], "admin");

    let wrong = r#"{"username":"other","password":"password1"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, wrong).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["error"], "wrong username or password");

    let r = send(
        &app,
        "PUT",
        "/api/v1/auth/password",
        Some(("cookie", &session)),
        change,
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let renewed = r.cookie.unwrap();
    // The old cookie was signed over the old password hash.
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &session)), "").await;
    assert!(r.body["user"].is_null());
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &renewed)), "").await;
    assert_eq!(r.body["user"], "admin");

    let old = send(&app, "POST", "/api/v1/auth/login", None, first).await;
    assert_eq!(old.code, StatusCode::UNAUTHORIZED);
    let new = r#"{"username":"admin","password":"password2"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, new).await;
    assert!(r.code == StatusCode::NO_CONTENT && r.cookie.is_some());

    let back = r#"{"current_password":"password2","password":"password1"}"#;
    let r = send(
        &app,
        "PUT",
        "/api/v1/auth/password",
        Some(("x-api-key", "nope")),
        back,
    )
    .await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    let r = send(
        &app,
        "PUT",
        "/api/v1/auth/password",
        Some(("x-api-key", "adminkey")),
        back,
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    // Survives a restart.
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), []).await.unwrap(),
    ));
    let app = router(Arc::new(Auth::load(db, config).await.unwrap()));
    assert_eq!(
        send(&app, "POST", "/api/v1/auth/login", None, first)
            .await
            .code,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn a_csharp_admin_password_signs_in_once_then_is_rehashed() {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    // C# PBKDF2-HMAC-SHA256 of "hunter2!" + salt "pepper".
    let csharp =
        "AQAAAAEAAAPoAAAAEAABAgMEBQYHCAkKCwwNDg9jYQWw1WgkjgmoogcR/ruPfjli4Hi9Uv0XM22X8Y5naw==";
    db.create_admin("admin", &infinidysk_import::legacy_hash(csharp, "pepper"))
        .await
        .unwrap();
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), []).await.unwrap(),
    ));
    let app = router(Arc::new(Auth::load(db.clone(), config).await.unwrap()));
    let login = r#"{"username":"admin","password":"hunter2!"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, login).await;
    assert!(r.code == StatusCode::NO_CONTENT && r.cookie.is_some());
    let (_, hash) = db.admin().await.unwrap().unwrap();
    assert!(hash.starts_with("$argon2"), "replaced by our own hash");
    // C# lowercased usernames on sign-in, so users may type any case.
    let login = r#"{"username":"Admin","password":"hunter2!"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, login).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn auth_mode_exempts_clients() {
    let app = |mode: &str| {
        let env = [("INFINIDYSK__AUTH__MODE".to_owned(), mode.to_owned())];
        async move {
            let path =
                std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
            let db = Db::connect(&format!("sqlite:{}", path.display()))
                .await
                .unwrap();
            let config = Arc::new(RwLock::new(
                ConfigStore::load(db.clone(), env).await.unwrap(),
            ));
            router(Arc::new(Auth::load(db, config).await.unwrap()))
        }
    };
    let required = |app: Router,
                    peer: Option<&'static str>,
                    header: Option<(&'static str, &'static str)>| async move {
        let mut req = Request::builder().uri("/api/v1/auth");
        if let Some(peer) = peer {
            req = req.extension(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 1)));
        }
        if let Some((name, value)) = header {
            req = req.header(name, value);
        }
        let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&bytes).unwrap()["required"].as_bool()
    };

    let disabled = app("disabled").await;
    assert_eq!(required(disabled.clone(), None, None).await, Some(false));
    let first = r#"{"username":"admin","password":"password1"}"#;
    send(&disabled, "POST", "/api/v1/auth/setup", None, first).await;
    // Past the middleware: only the wrong current password is refused.
    let change = r#"{"current_password":"wrong","password":"password2"}"#;
    let r = send(&disabled, "PUT", "/api/v1/auth/password", None, change).await;
    assert_eq!(r.code, StatusCode::BAD_REQUEST);

    let local = app("local").await;
    for (peer, header, want) in [
        (Some("127.0.0.1"), None, false),
        (Some("192.168.1.5"), None, false),
        (Some("::ffff:10.1.2.3"), None, false),
        (Some("203.0.113.9"), None, true),
        (
            Some("127.0.0.1"),
            Some(("x-forwarded-for", "192.168.1.5")),
            false,
        ),
        // A local reverse proxy forwarding a remote client.
        (
            Some("127.0.0.1"),
            Some(("x-forwarded-for", "203.0.113.9")),
            true,
        ),
        (Some("127.0.0.1"), Some(("x-real-ip", "127.0.0.1")), true),
        // Only local proxies are trusted by default.
        (
            Some("203.0.113.9"),
            Some(("x-forwarded-for", "127.0.0.1")),
            true,
        ),
        (None, None, true),
    ] {
        assert_eq!(
            required(local.clone(), peer, header).await,
            Some(want),
            "{peer:?} {header:?}"
        );
    }
    assert_eq!(
        required(app("required").await, Some("127.0.0.1"), None).await,
        Some(true)
    );
}

async fn app_with_env(env: [(&'static str, &'static str); 2]) -> Router {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let env = env.map(|(k, v)| (k.to_owned(), v.to_owned()));
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    router(Arc::new(Auth::load(db, config).await.unwrap()))
}

#[tokio::test]
async fn login_is_throttled_after_repeated_failures() {
    let app = app_with_env([
        ("INFINIDYSK__AUTH__SESSION_KEY", "signing"),
        ("INFINIDYSK__AUTH__API_KEY", "adminkey"),
    ])
    .await;
    let setup = r#"{"username":"admin","password":"password1"}"#;
    let r = send(&app, "POST", "/api/v1/auth/setup", None, setup).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);

    let wrong = r#"{"username":"admin","password":"wrong-password"}"#;
    for _ in 0..5 {
        let r = send(&app, "POST", "/api/v1/auth/login", None, wrong).await;
        assert_eq!(r.code, StatusCode::UNAUTHORIZED);
        assert_eq!(r.body["error"], "wrong username or password");
    }
    // Past the limit the client is locked out: even the right password is refused.
    for body in [wrong, setup] {
        let r = send(&app, "POST", "/api/v1/auth/login", None, body).await;
        assert_eq!(r.code, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            r.body["error"],
            "too many failed sign-in attempts; try again later"
        );
    }
}

#[tokio::test]
async fn session_cookie_is_secure_when_the_public_url_is_https() {
    let app = app_with_env([
        ("INFINIDYSK__AUTH__SESSION_KEY", "signing"),
        (
            "INFINIDYSK__NETWORK__PUBLIC_URL",
            "https://media.example.com",
        ),
    ])
    .await;
    let setup = r#"{"username":"admin","password":"password1"}"#;
    let r = send(&app, "POST", "/api/v1/auth/setup", None, setup).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert!(
        r.set_cookie.as_deref().unwrap().contains("; Secure"),
        "https public_url sets Secure: {}",
        r.set_cookie.as_deref().unwrap()
    );
    // Without an https public URL and no trusted proxy, the header stays off even when a
    // client asks for it.
    let app = app_with_env([
        ("INFINIDYSK__AUTH__SESSION_KEY", "signing"),
        ("INFINIDYSK__AUTH__API_KEY", "adminkey"),
    ])
    .await;
    let r = send(&app, "POST", "/api/v1/auth/setup", None, setup).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert!(!r.set_cookie.as_deref().unwrap().contains("Secure"));
    // A client-supplied X-Forwarded-Proto from an untrusted peer must not set Secure.
    let r = send(
        &app,
        "POST",
        "/api/v1/auth/login",
        Some(("x-forwarded-proto", "https")),
        setup,
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert!(
        !r.set_cookie.as_deref().unwrap().contains("Secure"),
        "untrusted X-Forwarded-Proto must not set Secure: {}",
        r.set_cookie.as_deref().unwrap()
    );
}

#[tokio::test]
async fn read_only_account_browses_but_never_mutates() {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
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
    ];
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let auth = Arc::new(Auth::load(db.clone(), config).await.unwrap());
    // A tiny stand-in for the admin router, to exercise the middleware's method split.
    let guarded = Router::new()
        .route("/read", axum::routing::get(|| async { "ok" }))
        .route("/write", axum::routing::put(|| async { "ok" }))
        .route(
            "/api/v1/settings/keys/x",
            axum::routing::get(|| async { "secret" }),
        )
        .route("/api/v1/queue", axum::routing::post(|| async { "queued" }))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&auth),
            infinidysk::auth::require,
        ))
        .with_state(Arc::clone(&auth));
    let app = router(auth);

    let setup = r#"{"username":"admin","password":"password1"}"#;
    let r = send(&app, "POST", "/api/v1/auth/setup", None, setup).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let admin = r.cookie.unwrap();

    // Only an admin can manage accounts; a read-only role is the default and the only
    // role that can be created.
    let create = r#"{"username":"reader","password":"password2"}"#;
    let r = send(
        &app,
        "POST",
        "/api/v1/auth/users",
        Some(("cookie", &admin)),
        create,
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let as_admin = r#"{"username":"other","password":"password3","role":"admin"}"#;
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v1/auth/users",
            Some(("cookie", &admin)),
            as_admin,
        )
        .await
        .code,
        StatusCode::BAD_REQUEST
    );
    let r = send(
        &app,
        "GET",
        "/api/v1/auth/users",
        Some(("cookie", &admin)),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    assert_eq!(r.body[0]["role"], "admin");
    assert_eq!(r.body[1]["username"], "reader");
    assert_eq!(r.body[1]["role"], "read_only");
    assert!(r.body[1].get("password_hash").is_none(), "no hashes leak");

    // The read-only account signs in and gets a read-only session.
    let login = r#"{"username":"reader","password":"password2"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, login).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let reader = r.cookie.unwrap();
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &reader)), "").await;
    assert_eq!(r.body["user"], "reader");
    assert_eq!(r.body["role"], "read_only");

    // Read routes accept the read-only session; mutating routes and the user management
    // API refuse it with 403; the admin API key stays full admin.
    let req = Request::builder()
        .method("GET")
        .uri("/read")
        .header(header::COOKIE, &reader)
        .body(Body::empty())
        .unwrap();
    let res = guarded.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    for (method, uri) in [
        ("PUT", "/write"),
        ("GET", "/api/v1/settings/keys/x"),
        ("PUT", "/api/v1/auth/password"),
        ("POST", "/api/v1/auth/users"),
        ("GET", "/api/v1/auth/users"),
        ("DELETE", "/api/v1/auth/users/reader"),
    ] {
        let app = if uri.starts_with("/api/v1/auth") {
            app.clone()
        } else {
            guarded.clone()
        };
        let body = if uri == "/api/v1/auth/password" {
            r#"{"current_password":"password2","password":"password9"}"#
        } else if uri == "/api/v1/auth/users" {
            create
        } else {
            ""
        };
        let r = send(&app, method, uri, Some(("cookie", &reader)), body).await;
        assert_eq!(r.code, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let r = send(&guarded, "PUT", "/write", Some(("cookie", &admin)), "").await;
    assert_eq!(r.code, StatusCode::OK);
    let r = send(
        &guarded,
        "PUT",
        "/write",
        Some(("x-api-key", "adminkey")),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let r = send(&guarded, "GET", "/read", None, "").await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);

    // Deleting the account ends its sessions: the cookie no longer resolves (fail closed).
    let r = send(
        &app,
        "DELETE",
        "/api/v1/auth/users/reader",
        Some(("cookie", &admin)),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &reader)), "").await;
    assert!(r.body["user"].is_null());
    // The admin account cannot be deleted or recreated as a user.
    assert_eq!(
        send(
            &app,
            "DELETE",
            "/api/v1/auth/users/admin",
            Some(("cookie", &admin)),
            ""
        )
        .await
        .code,
        StatusCode::BAD_REQUEST
    );
    let again = r#"{"username":"reader","password":"password2"}"#;
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v1/auth/users",
            Some(("cookie", &admin)),
            again,
        )
        .await
        .code,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v1/auth/users",
            Some(("cookie", &admin)),
            again,
        )
        .await
        .code,
        StatusCode::CONFLICT
    );

    // A `user` account can be created, signs in as `user` and may queue, but still cannot
    // touch anything that is not on the allow-list.
    let family = r#"{"username":"family","password":"password4","role":"user"}"#;
    let r = send(
        &app,
        "POST",
        "/api/v1/auth/users",
        Some(("cookie", &admin)),
        family,
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let login = r#"{"username":"family","password":"password4"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, login).await;
    let member = r.cookie.unwrap();
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &member)), "").await;
    assert_eq!(r.body["role"], "user");
    let r = send(
        &guarded,
        "POST",
        "/api/v1/queue",
        Some(("cookie", &member)),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    // The first reader was deleted and recreated, so its old cookie is gone.
    let relogin = r#"{"username":"reader","password":"password2"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, relogin).await;
    let reader = r.cookie.unwrap();
    let r = send(
        &guarded,
        "POST",
        "/api/v1/queue",
        Some(("cookie", &reader)),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::FORBIDDEN, "read-only cannot queue");
    for (method, uri) in [
        ("PUT", "/write"),
        ("GET", "/api/v1/settings/keys/x"),
        ("POST", "/api/v1/auth/users"),
        ("GET", "/api/v1/auth/users"),
        ("DELETE", "/api/v1/auth/users/family"),
    ] {
        let app = if uri.starts_with("/api/v1/auth") {
            app.clone()
        } else {
            guarded.clone()
        };
        let body = if uri == "/api/v1/auth/users" {
            create
        } else {
            ""
        };
        let r = send(&app, method, uri, Some(("cookie", &member)), body).await;
        assert_eq!(r.code, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

fn code_for(secret: &str, step_offset: i64) -> String {
    use infinidysk::auth::totp;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let step = totp::step_of(now).checked_add_signed(step_offset).unwrap();
    totp::code_at(&totp::unbase32(secret).unwrap(), step)
}

fn login_code(pending: &str, code: &str) -> String {
    format!(r#"{{"pending":"{pending}","code":"{code}"}}"#)
}

/// Signs in `admin` and turns two-factor on; returns the session, secret, recovery codes,
/// the old session and the code that confirmed the setup.
async fn enrol(app: &Router) -> (String, String, Vec<String>, String, String) {
    let setup = r#"{"username":"admin","password":"password1"}"#;
    let r = send(app, "POST", "/api/v1/auth/setup", None, setup).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let session = r.cookie.unwrap();
    let before = session.clone();
    let cookie = Some(("cookie", session.as_str()));
    let r = send(app, "GET", "/api/v1/auth/totp", cookie, "").await;
    assert_eq!(r.body["enabled"], false);
    let r = send(app, "POST", "/api/v1/auth/totp/setup", cookie, "").await;
    assert_eq!(r.code, StatusCode::OK);
    let secret = r.body["secret"].as_str().unwrap().to_owned();
    let uri = r.body["uri"].as_str().unwrap();
    assert!(
        uri.starts_with("otpauth://totp/neodysk:admin?secret="),
        "{uri}"
    );
    // A wrong code leaves two-factor off.
    let r = send(
        app,
        "POST",
        "/api/v1/auth/totp/confirm",
        cookie,
        r#"{"code":"000000"}"#,
    )
    .await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    let r = send(app, "GET", "/api/v1/auth/totp", cookie, "").await;
    assert_eq!(r.body["enabled"], false);
    let used = code_for(&secret, 0);
    let confirm = format!(r#"{{"code":"{used}"}}"#);
    let r = send(app, "POST", "/api/v1/auth/totp/confirm", cookie, &confirm).await;
    assert_eq!(r.code, StatusCode::OK);
    let codes: Vec<String> = r.body["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(codes.len(), 10);
    // Turning it on ends the other sessions of the account; the caller gets a fresh cookie.
    let r2 = send(app, "GET", "/api/v1/auth", cookie, "").await;
    assert!(r2.body["user"].is_null(), "the old session ends");
    (r.cookie.unwrap(), secret, codes, before, used)
}

async fn two_step_app() -> Router {
    app_with_env([
        ("INFINIDYSK__AUTH__SESSION_KEY", "signing"),
        ("INFINIDYSK__AUTH__API_KEY", "adminkey"),
    ])
    .await
}

#[tokio::test]
async fn totp_sign_in_needs_a_code_that_works_once() {
    let app = two_step_app().await;
    let (session, secret, _, _, used) = enrol(&app).await;
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &session)), "").await;
    assert_eq!(
        (r.body["user"].as_str(), r.body["totp"].as_bool()),
        (Some("admin"), Some(true))
    );

    // Password only: no session, a second factor is asked for.
    let password = r#"{"username":"admin","password":"password1"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, password).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["second_factor"], "totp");
    assert!(r.cookie.is_none());
    let pending = r.body["pending"].as_str().unwrap().to_owned();

    // A wrong code, a forged token and a replay of the enrollment code all fail.
    let wrong = send(
        &app,
        "POST",
        "/api/v1/auth/login/totp",
        None,
        &login_code(&pending, "000000"),
    )
    .await;
    assert_eq!((wrong.code, wrong.cookie), (StatusCode::UNAUTHORIZED, None));
    let forged = login_code(&format!("{pending}x"), &code_for(&secret, 1));
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &forged).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    let replay = login_code(&pending, &used);
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &replay).await;
    assert_eq!(
        r.code,
        StatusCode::UNAUTHORIZED,
        "the code that confirmed the setup is used"
    );

    // The next step is inside the skew window and works once.
    let next = login_code(&pending, &code_for(&secret, 1));
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &next).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let cookie = r.cookie.unwrap();
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &cookie)), "").await;
    assert_eq!(r.body["user"], "admin");
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &next).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED, "a code is used once");
}

#[tokio::test]
async fn a_recovery_code_signs_in_once() {
    let app = two_step_app().await;
    let (_, _, codes, _, _) = enrol(&app).await;
    let password = r#"{"username":"admin","password":"password1"}"#;
    let pending = send(&app, "POST", "/api/v1/auth/login", None, password)
        .await
        .body["pending"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = login_code(&pending, &codes[3].to_uppercase());
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &body).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &body).await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    // The others still work.
    let body = login_code(&pending, &codes[4]);
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &body).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn failed_codes_are_counted_and_lock_the_sign_in() {
    let app = two_step_app().await;
    let (_, secret, _, _, _) = enrol(&app).await;
    let password = r#"{"username":"admin","password":"password1"}"#;
    let pending = send(&app, "POST", "/api/v1/auth/login", None, password)
        .await
        .body["pending"]
        .as_str()
        .unwrap()
        .to_owned();
    for _ in 0..5 {
        let r = send(
            &app,
            "POST",
            "/api/v1/auth/login/totp",
            None,
            &login_code(&pending, "000000"),
        )
        .await;
        assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    }
    let good = login_code(&pending, &code_for(&secret, 1));
    let r = send(&app, "POST", "/api/v1/auth/login/totp", None, &good).await;
    assert_eq!(
        r.code,
        StatusCode::TOO_MANY_REQUESTS,
        "even the right code waits"
    );
}

#[tokio::test]
async fn an_admin_reset_removes_two_factor_and_ends_the_sessions() {
    let app = two_step_app().await;
    let (session, _, _, before, _) = enrol(&app).await;
    let key = Some(("x-api-key", "adminkey"));
    // A session of a read-only role may not reset; the API key may.
    let r = send(&app, "DELETE", "/api/v1/auth/users/nobody/totp", key, "").await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
    let r = send(&app, "DELETE", "/api/v1/auth/users/Admin/totp", key, "").await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &session)), "").await;
    assert!(r.body["user"].is_null(), "its sessions end");
    // A cookie from before the enrollment does not come back to life with the reset.
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &before)), "").await;
    assert!(
        r.body["user"].is_null(),
        "a pre-enrollment session stays dead"
    );
    let password = r#"{"username":"admin","password":"password1"}"#;
    let r = send(&app, "POST", "/api/v1/auth/login", None, password).await;
    assert_eq!(
        r.code,
        StatusCode::NO_CONTENT,
        "password alone signs in again"
    );
    let r = send(&app, "DELETE", "/api/v1/auth/users/admin/totp", key, "").await;
    assert_eq!(r.code, StatusCode::NOT_FOUND, "nothing left to reset");
}

#[tokio::test]
async fn turning_two_factor_off_needs_the_password_and_a_code() {
    let app = two_step_app().await;
    let (session, secret, codes, _, _) = enrol(&app).await;
    let cookie = Some(("cookie", session.as_str()));
    let off =
        |password: &str, code: &str| format!(r#"{{"password":"{password}","code":"{code}"}}"#);
    let r = send(
        &app,
        "DELETE",
        "/api/v1/auth/totp",
        cookie,
        &off("wrong-password", &codes[0]),
    )
    .await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    let r = send(
        &app,
        "DELETE",
        "/api/v1/auth/totp",
        cookie,
        &off("password1", &code_for(&secret, 1)),
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let fresh = r.cookie.unwrap();
    let r = send(&app, "GET", "/api/v1/auth", Some(("cookie", &fresh)), "").await;
    assert_eq!(
        (r.body["user"].as_str(), r.body["totp"].as_bool()),
        (Some("admin"), Some(false))
    );
    let password = r#"{"username":"admin","password":"password1"}"#;
    assert_eq!(
        send(&app, "POST", "/api/v1/auth/login", None, password)
            .await
            .code,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn a_read_only_account_can_turn_two_factor_on() {
    let app = two_step_app().await;
    let setup = r#"{"username":"admin","password":"password1"}"#;
    let admin = send(&app, "POST", "/api/v1/auth/setup", None, setup)
        .await
        .cookie
        .unwrap();
    let user = r#"{"username":"reader","password":"password2"}"#;
    let r = send(
        &app,
        "POST",
        "/api/v1/auth/users",
        Some(("cookie", &admin)),
        user,
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let reader = send(&app, "POST", "/api/v1/auth/login", None, user)
        .await
        .cookie
        .unwrap();
    let r = send(
        &app,
        "POST",
        "/api/v1/auth/totp/setup",
        Some(("cookie", &reader)),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let secret = r.body["secret"].as_str().unwrap().to_owned();
    let confirm = format!(r#"{{"code":"{}"}}"#, code_for(&secret, 0));
    let r = send(
        &app,
        "POST",
        "/api/v1/auth/totp/confirm",
        Some(("cookie", &reader)),
        &confirm,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK);
    let r = send(
        &app,
        "GET",
        "/api/v1/auth/users",
        Some(("cookie", &admin)),
        "",
    )
    .await;
    let totp: Vec<_> = r
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["username"].as_str().unwrap(),
                u["totp"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(totp, [("admin", false), ("reader", true)]);
    // No session, no enrollment.
    let r = send(&app, "POST", "/api/v1/auth/totp/setup", None, "").await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
}

// ---- passkeys ----

const ORIGIN: &str = "https://neodysk.example";

async fn call(app: &Router, method: &str, uri: &str, cookie: Option<&str>, body: &Value) -> Reply {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, ORIGIN);
    if let Some(cookie) = cookie {
        req = req.header(header::COOKIE, cookie);
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let code = res.status();
    let set_cookie = res
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().to_owned());
    let cookie = set_cookie
        .as_deref()
        .map(|v| v.split(';').next().unwrap().to_owned());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Reply {
        code,
        cookie,
        set_cookie,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

/// Signs `admin` up and adds a passkey on `key`; returns the session that did it.
async fn add_passkey(app: &Router, key: &mut SoftPasskey, label: &str) -> (String, Value) {
    let setup = json!({"username": "admin", "password": "password1"});
    let r = call(app, "POST", "/api/v1/auth/setup", None, &setup).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let session = r.cookie.unwrap();
    let info = register(app, &session, key, label).await;
    (session, info)
}

async fn register(app: &Router, session: &str, key: &mut SoftPasskey, label: &str) -> Value {
    let start = json!({"label": label, "password": "password1"});
    let r = call(
        app,
        "POST",
        "/api/v1/auth/passkeys/register/start",
        Some(session),
        &start,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.body);
    let options: CreationChallengeResponse =
        serde_json::from_value(r.body["options"].clone()).unwrap();
    let credential = key
        .do_registration(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    let finish = json!({"ceremony": r.body["ceremony"], "credential": credential});
    let r = call(
        app,
        "POST",
        "/api/v1/auth/passkeys/register/finish",
        Some(session),
        &finish,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.body);
    r.body
}

async fn sign_in(app: &Router, key: &mut SoftPasskey) -> Reply {
    let (reply, _) = sign_in_with(app, key).await;
    reply
}

/// Returns the finish reply and the finish body, so a test can replay it.
async fn sign_in_with(app: &Router, key: &mut SoftPasskey) -> (Reply, Value) {
    let start = json!({"username": "admin"});
    let r = call(
        app,
        "POST",
        "/api/v1/auth/login/passkey/start",
        None,
        &start,
    )
    .await;
    assert_eq!(r.code, StatusCode::OK, "{}", r.body);
    let options: RequestChallengeResponse =
        serde_json::from_value(r.body["options"].clone()).unwrap();
    let credential = key
        .do_authentication(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    let finish = json!({"ceremony": r.body["ceremony"], "credential": credential});
    let reply = call(
        app,
        "POST",
        "/api/v1/auth/login/passkey/finish",
        None,
        &finish,
    )
    .await;
    (reply, finish)
}

#[tokio::test]
async fn a_passkey_signs_in_without_password_or_code_and_works_with_a_counter() {
    let app = two_step_app().await;
    let mut key = SoftPasskey::new(true);
    let (session, info) = add_passkey(&app, &mut key, "Laptop").await;
    assert_eq!(info["label"], "Laptop");

    let r = call(
        &app,
        "GET",
        "/api/v1/auth/passkeys",
        Some(&session),
        &json!(null),
    )
    .await;
    assert_eq!(r.body["rp_id"], "neodysk.example");
    assert_eq!(r.body["passkeys"].as_array().unwrap().len(), 1);

    // Twice in a row: the signature counter advances and is stored.
    for _ in 0..2 {
        let r = sign_in(&app, &mut key).await;
        assert_eq!(r.code, StatusCode::NO_CONTENT);
        let cookie = r.cookie.unwrap();
        let me = call(&app, "GET", "/api/v1/auth", Some(&cookie), &json!(null)).await;
        assert_eq!(me.body["user"], "admin");
    }
    let r = call(
        &app,
        "GET",
        "/api/v1/auth/passkeys",
        Some(&session),
        &json!(null),
    )
    .await;
    assert!(r.body["passkeys"][0]["last_used_at"].is_i64());
}

#[tokio::test]
async fn a_passkey_ceremony_works_once_and_a_foreign_key_is_refused() {
    let app = two_step_app().await;
    let mut key = SoftPasskey::new(true);
    add_passkey(&app, &mut key, "Laptop").await;

    // The finished answer cannot be replayed.
    let (first, finish) = sign_in_with(&app, &mut key).await;
    assert_eq!(first.code, StatusCode::NO_CONTENT);
    let replay = call(
        &app,
        "POST",
        "/api/v1/auth/login/passkey/finish",
        None,
        &finish,
    )
    .await;
    assert_eq!(replay.code, StatusCode::UNAUTHORIZED);

    // Another authenticator that was never registered does not get in.
    let mut stranger = SoftPasskey::new(true);
    let start = json!({"username": "admin"});
    let r = call(
        &app,
        "POST",
        "/api/v1/auth/login/passkey/start",
        None,
        &start,
    )
    .await;
    let options: RequestChallengeResponse =
        serde_json::from_value(r.body["options"].clone()).unwrap();
    // The stranger holds no key for the allowed credential id.
    assert!(
        stranger
            .do_authentication(Url::parse(ORIGIN).unwrap(), options)
            .is_err()
    );
}

#[tokio::test]
async fn unknown_accounts_and_accounts_without_passkeys_answer_like_a_wrong_password() {
    let app = two_step_app().await;
    let setup = json!({"username": "admin", "password": "password1"});
    call(&app, "POST", "/api/v1/auth/setup", None, &setup).await;
    for name in ["admin", "nobody"] {
        let r = call(
            &app,
            "POST",
            "/api/v1/auth/login/passkey/start",
            None,
            &json!({"username": name}),
        )
        .await;
        assert_eq!(r.code, StatusCode::UNAUTHORIZED, "{name}");
        assert_eq!(r.body["error"], "wrong username or password", "{name}");
    }
}

#[tokio::test]
async fn adding_a_passkey_needs_the_password() {
    let app = two_step_app().await;
    let setup = json!({"username": "admin", "password": "password1"});
    let session = call(&app, "POST", "/api/v1/auth/setup", None, &setup)
        .await
        .cookie
        .unwrap();
    let start = json!({"label": "Laptop", "password": "wrong password"});
    let r = call(
        &app,
        "POST",
        "/api/v1/auth/passkeys/register/start",
        Some(&session),
        &start,
    )
    .await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    let r = call(
        &app,
        "GET",
        "/api/v1/auth/passkeys",
        Some(&session),
        &json!(null),
    )
    .await;
    assert_eq!(r.body["passkeys"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn removing_a_passkey_ends_the_sessions_and_an_admin_reset_clears_them() {
    let app = two_step_app().await;
    let mut key = SoftPasskey::new(true);
    let (session, info) = add_passkey(&app, &mut key, "Laptop").await;
    let other = sign_in(&app, &mut key).await.cookie.unwrap();

    let id = info["id"].as_str().unwrap();
    let r = call(
        &app,
        "DELETE",
        &format!("/api/v1/auth/passkeys/{id}"),
        Some(&session),
        &json!(null),
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let fresh = r.cookie.unwrap();
    // Every other session ended; the caller keeps one.
    let me = call(&app, "GET", "/api/v1/auth", Some(&other), &json!(null)).await;
    assert!(me.body["user"].is_null());
    let me = call(&app, "GET", "/api/v1/auth", Some(&fresh), &json!(null)).await;
    assert_eq!(me.body["user"], "admin");
    // The credential is gone, so signing in with it starts nothing.
    let start = json!({"username": "admin"});
    let r = call(
        &app,
        "POST",
        "/api/v1/auth/login/passkey/start",
        None,
        &start,
    )
    .await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);

    // A passkey added again is cleared by the admin reset, which also ends sessions.
    let session = fresh;
    register(&app, &session, &mut key, "Second").await;
    let reset = call(
        &app,
        "DELETE",
        "/api/v1/auth/users/admin/totp",
        Some(session.as_str()),
        &json!(null),
    )
    .await;
    assert_eq!(reset.code, StatusCode::NO_CONTENT, "{}", reset.body);
    let start = json!({"username": "admin"});
    let r = call(
        &app,
        "POST",
        "/api/v1/auth/login/passkey/start",
        None,
        &start,
    )
    .await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);
    let me = call(&app, "GET", "/api/v1/auth", Some(&session), &json!(null)).await;
    assert!(me.body["user"].is_null(), "the reset ends the sessions");
}

#[tokio::test]
async fn open_registrations_cannot_push_an_account_past_ten_passkeys() {
    let app = two_step_app().await;
    let mut first = SoftPasskey::new(true);
    let (session, _) = add_passkey(&app, &mut first, "key 1").await;
    for n in 2..=9 {
        register(
            &app,
            &session,
            &mut SoftPasskey::new(true),
            &format!("key {n}"),
        )
        .await;
    }
    // Two ceremonies are started while nine exist; only the first to finish fits.
    let mut ceremonies = Vec::new();
    for n in [10, 11] {
        let start = json!({"label": format!("key {n}"), "password": "password1"});
        let r = call(
            &app,
            "POST",
            "/api/v1/auth/passkeys/register/start",
            Some(&session),
            &start,
        )
        .await;
        assert_eq!(r.code, StatusCode::OK, "{}", r.body);
        let options: CreationChallengeResponse =
            serde_json::from_value(r.body["options"].clone()).unwrap();
        let credential = SoftPasskey::new(true)
            .do_registration(Url::parse(ORIGIN).unwrap(), options)
            .unwrap();
        ceremonies.push(json!({"ceremony": r.body["ceremony"], "credential": credential}));
    }
    let uri = "/api/v1/auth/passkeys/register/finish";
    let ok = call(&app, "POST", uri, Some(&session), &ceremonies[0]).await;
    assert_eq!(ok.code, StatusCode::OK, "{}", ok.body);
    let over = call(&app, "POST", uri, Some(&session), &ceremonies[1]).await;
    assert_eq!(over.code, StatusCode::BAD_REQUEST);
    let r = call(
        &app,
        "GET",
        "/api/v1/auth/passkeys",
        Some(&session),
        &json!(null),
    )
    .await;
    assert_eq!(r.body["passkeys"].as_array().unwrap().len(), 10);
}

/// A web login from `peer`, optionally behind a proxy that forwards `forwarded`; the reply
/// code and the `Retry-After` seconds.
async fn login_from(
    app: &Router,
    peer: &str,
    forwarded: Option<&str>,
    password: &str,
) -> (StatusCode, Option<u64>) {
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 1)));
    if let Some(client) = forwarded {
        req = req.header("x-forwarded-for", client);
    }
    let body = json!({ "username": "admin", "password": password }).to_string();
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let retry = res
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().parse().unwrap());
    (res.status(), retry)
}

/// An Auth on `db` that blocks after three failures, with `10.0.0.0/8` as the trusted proxy.
async fn blocking_app(db: &Db) -> Router {
    let env = [
        ("INFINIDYSK__AUTH__SESSION_KEY", "signing"),
        ("INFINIDYSK__AUTH__API_KEY", "adminkey"),
        ("INFINIDYSK__AUTH__IP_BLOCK__THRESHOLD", "3"),
        ("INFINIDYSK__NETWORK__TRUSTED_PROXIES", "[\"10.0.0.0/8\"]"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()));
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    router(Arc::new(Auth::load(db.clone(), config).await.unwrap()))
}

#[tokio::test]
async fn repeated_failures_block_the_real_client_until_an_admin_unblocks_it() {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let app = blocking_app(&db).await;
    let setup = r#"{"username":"admin","password":"password1"}"#;
    assert_eq!(
        send(&app, "POST", "/api/v1/auth/setup", None, setup)
            .await
            .code,
        StatusCode::NO_CONTENT
    );
    let key = ("x-api-key", "adminkey");

    // Behind the trusted proxy 10.0.0.1 the client 203.0.113.50 fails three times.
    for _ in 0..3 {
        let (code, _) = login_from(&app, "10.0.0.1", Some("203.0.113.50"), "wrong-password").await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
    }
    // It is refused with the block's Retry-After (a day, not the throttle's quarter hour),
    // even with the right password.
    let (code, retry) = login_from(&app, "10.0.0.1", Some("203.0.113.50"), "password1").await;
    assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
    assert!(retry.unwrap() > 3600, "{retry:?}");
    // Another client behind the same proxy, and the proxy itself, are not blocked.
    let (code, _) = login_from(&app, "10.0.0.1", Some("203.0.113.51"), "password1").await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let (code, _) = login_from(&app, "10.0.0.1", None, "password1").await;
    assert_eq!(code, StatusCode::NO_CONTENT);

    // The block survives a restart: a new app on the same database still refuses it.
    let restarted = blocking_app(&db).await;
    let (code, _) = login_from(&restarted, "10.0.0.1", Some("203.0.113.50"), "password1").await;
    assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);

    let list = send(
        &restarted,
        "GET",
        "/api/v1/security/ip-blocks",
        Some(key),
        "",
    )
    .await;
    assert_eq!(list.code, StatusCode::OK);
    assert_eq!(list.body.as_array().unwrap().len(), 1);
    assert_eq!(list.body[0]["address"], "203.0.113.50");
    assert_eq!(list.body[0]["failed_count"], 3);
    // Read access without the admin key is refused.
    let r = send(&restarted, "GET", "/api/v1/security/ip-blocks", None, "").await;
    assert_eq!(r.code, StatusCode::UNAUTHORIZED);

    let r = send(
        &restarted,
        "DELETE",
        "/api/v1/security/ip-blocks/203.0.113.50",
        Some(key),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let r = send(
        &restarted,
        "DELETE",
        "/api/v1/security/ip-blocks/203.0.113.50",
        Some(key),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::NOT_FOUND);
    let (code, _) = login_from(&restarted, "10.0.0.1", Some("203.0.113.50"), "password1").await;
    assert_eq!(code, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn guesses_from_many_addresses_do_not_lock_the_owner_out() {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let app = blocking_app(&db).await;
    let setup = r#"{"username":"admin","password":"password1"}"#;
    assert_eq!(
        send(&app, "POST", "/api/v1/auth/setup", None, setup)
            .await
            .code,
        StatusCode::NO_CONTENT
    );
    // One wrong password each from enough addresses to trip the global lockout.
    for i in 1..=infinidysk_core::throttle::LOGIN_GLOBAL_MAX {
        let (code, _) = login_from(&app, &format!("198.51.100.{i}"), None, "wrong-password").await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
    }
    // An address that guessed has to wait, even with the right password.
    let (code, _) = login_from(&app, "198.51.100.1", None, "password1").await;
    assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
    // The owner's address never guessed, so the sign-in goes through.
    let (code, _) = login_from(&app, "203.0.113.7", None, "password1").await;
    assert_eq!(code, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn an_ipv6_network_is_unblocked_with_its_slash_encoded() {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let app = blocking_app(&db).await;
    for host in ["2001:db8:0:1::1", "2001:db8:0:1::2", "2001:db8:0:1::3"] {
        login_from(&app, host, None, "wrong-password").await;
    }
    let key = ("x-api-key", "adminkey");
    let list = send(&app, "GET", "/api/v1/security/ip-blocks", Some(key), "").await;
    assert_eq!(list.body[0]["address"], "2001:db8:0:1::/64");
    let r = send(
        &app,
        "DELETE",
        "/api/v1/security/ip-blocks/2001:db8:0:1::%2F64",
        Some(key),
        "",
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn an_ended_block_is_ignored_after_a_restart() {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    db.put_ip_block(&infinidysk_db::IpBlockRow {
        address: "198.51.100.7".to_owned(),
        reason: "old".to_owned(),
        failed_count: 20,
        blocked_until: 1_000,
        created_at: 0,
    })
    .await
    .unwrap();
    let app = blocking_app(&db).await;
    let setup = r#"{"username":"admin","password":"password1"}"#;
    send(&app, "POST", "/api/v1/auth/setup", None, setup).await;
    let (code, _) = login_from(&app, "198.51.100.7", None, "password1").await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert_eq!(db.ip_blocks(2_000).await.unwrap(), []);
}

/// What `login_as` reports back.
type Alerts = Arc<std::sync::Mutex<Vec<String>>>;

/// The alerts raised so far, copied out so no lock is held across a request.
fn sent(alerts: &Alerts) -> Vec<String> {
    alerts.lock().unwrap().clone()
}

/// An Auth on `db` whose new-device alerts land in the returned list; `extra` are more
/// `INFINIDYSK__…` settings.
async fn alerting_app(db: &Db, extra: &[(&str, &str)]) -> (Router, Alerts) {
    let env = [
        ("INFINIDYSK__AUTH__SESSION_KEY", "signing"),
        ("INFINIDYSK__AUTH__API_KEY", "adminkey"),
        // No pause between alerts, so a test sees each one; one test turns the pause back on.
        ("INFINIDYSK__AUTH__LOGIN_ALERT__MIN_INTERVAL_SECONDS", "0"),
    ]
    .into_iter()
    .chain(extra.iter().copied())
    .map(|(k, v)| (k.to_owned(), v.to_owned()));
    let config = Arc::new(RwLock::new(
        ConfigStore::load(db.clone(), env).await.unwrap(),
    ));
    let auth = Arc::new(Auth::load(db.clone(), config).await.unwrap());
    let alerts = Alerts::default();
    auth.set_login_events({
        let alerts = Arc::clone(&alerts);
        Arc::new(move |message| alerts.lock().unwrap().push(message))
    });
    (router(auth), alerts)
}

/// A POST from `peer` with `agent` as its `User-Agent`.
async fn post_as(app: &Router, uri: &str, peer: &str, agent: &str, body: &Value) -> Reply {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::USER_AGENT, agent)
                .extension(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 1)))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = res.status();
    let set_cookie = res
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().to_owned());
    let cookie = set_cookie
        .as_deref()
        .map(|v| v.split(';').next().unwrap().to_owned());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Reply {
        code,
        cookie,
        set_cookie,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

async fn login_as(app: &Router, user: &str, password: &str, peer: &str, agent: &str) -> StatusCode {
    let body = json!({ "username": user, "password": password });
    post_as(app, "/api/v1/auth/login", peer, agent, &body)
        .await
        .code
}

async fn alert_db() -> Db {
    let path = std::env::temp_dir().join(format!("infinidysk-auth-{}.sqlite", ItemId::new()));
    Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap()
}

const SETUP: &str = r#"{"username":"admin","password":"password1"}"#;
const FIREFOX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:130.0) Gecko/20100101 Firefox/130.0";

#[tokio::test]
async fn a_new_address_alerts_once_and_the_same_device_stays_silent() {
    let (app, alerts) = alerting_app(&alert_db().await, &[]).await;
    send(&app, "POST", "/api/v1/auth/setup", None, SETUP).await;
    assert!(alerts.lock().unwrap().is_empty(), "setup is not an alert");

    assert_eq!(
        login_as(&app, "admin", "password1", "203.0.113.5", FIREFOX).await,
        StatusCode::NO_CONTENT
    );
    {
        let seen = sent(&alerts);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].starts_with(
            "admin signed in from a new address (password): 203.0.113.5, Mozilla/5.0"
        ));
    }
    // The same device again, and again, says nothing.
    for _ in 0..2 {
        login_as(&app, "admin", "password1", "203.0.113.5", FIREFOX).await;
    }
    assert_eq!(alerts.lock().unwrap().len(), 1);

    // Another address alerts again, and so does a new browser on a known address.
    login_as(&app, "admin", "password1", "198.51.100.9", FIREFOX).await;
    login_as(&app, "admin", "password1", "203.0.113.5", "curl/8.5.0").await;
    let seen = sent(&alerts);
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen[1].contains("new address") && seen[1].contains("198.51.100.9"));
    assert!(seen[2].contains("new browser") && seen[2].contains("curl/8.5.0"));
}

#[tokio::test]
async fn devices_are_remembered_across_a_restart() {
    let db = alert_db().await;
    let (app, alerts) = alerting_app(&db, &[]).await;
    send(&app, "POST", "/api/v1/auth/setup", None, SETUP).await;
    login_as(&app, "admin", "password1", "203.0.113.5", FIREFOX).await;
    assert_eq!(alerts.lock().unwrap().len(), 1);

    let (again, alerts) = alerting_app(&db, &[]).await;
    login_as(&again, "admin", "password1", "203.0.113.5", FIREFOX).await;
    assert!(alerts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn failed_sign_ins_never_alert() {
    let (app, alerts) = alerting_app(&alert_db().await, &[]).await;
    send(&app, "POST", "/api/v1/auth/setup", None, SETUP).await;
    for user in ["admin", "nobody"] {
        assert_eq!(
            login_as(&app, user, "wrong-password", "203.0.113.5", FIREFOX).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert!(alerts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_alert_can_be_switched_off_or_narrowed_to_new_addresses() {
    let db = alert_db().await;
    let (off, alerts) =
        alerting_app(&db, &[("INFINIDYSK__AUTH__LOGIN_ALERT__ENABLED", "false")]).await;
    send(&off, "POST", "/api/v1/auth/setup", None, SETUP).await;
    login_as(&off, "admin", "password1", "203.0.113.5", FIREFOX).await;
    assert!(alerts.lock().unwrap().is_empty());
    assert_eq!(
        db.login_devices("admin").await.unwrap(),
        [],
        "nothing is remembered while it is off"
    );

    let (narrow, alerts) = alerting_app(
        &db,
        &[("INFINIDYSK__AUTH__LOGIN_ALERT__KNOWN_IP_ONLY", "true")],
    )
    .await;
    login_as(&narrow, "admin", "password1", "203.0.113.5", FIREFOX).await;
    login_as(&narrow, "admin", "password1", "203.0.113.5", "curl/8.5.0").await;
    assert_eq!(
        alerts.lock().unwrap().len(),
        1,
        "a new browser stays silent"
    );
    login_as(&narrow, "admin", "password1", "198.51.100.9", "curl/8.5.0").await;
    assert_eq!(alerts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn alerts_are_paused_per_account() {
    let (app, alerts) = alerting_app(
        &alert_db().await,
        &[("INFINIDYSK__AUTH__LOGIN_ALERT__MIN_INTERVAL_SECONDS", "300")],
    )
    .await;
    send(&app, "POST", "/api/v1/auth/setup", None, SETUP).await;
    // A scanner with the password signs in from many addresses: one alert, not ten.
    for n in 1..=10 {
        login_as(
            &app,
            "admin",
            "password1",
            &format!("203.0.113.{n}"),
            FIREFOX,
        )
        .await;
    }
    assert_eq!(alerts.lock().unwrap().len(), 1);
    // Its devices are all remembered, so none of them alerts later either.
    login_as(&app, "admin", "password1", "203.0.113.4", FIREFOX).await;
    assert_eq!(alerts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn other_accounts_are_watched_only_when_asked() {
    for (admins_only, expected) in [("true", 0), ("false", 1)] {
        let (app, alerts) = alerting_app(
            &alert_db().await,
            &[("INFINIDYSK__AUTH__LOGIN_ALERT__ADMINS_ONLY", admins_only)],
        )
        .await;
        let admin = send(&app, "POST", "/api/v1/auth/setup", None, SETUP).await;
        let create = r#"{"username":"reader","password":"password2"}"#;
        let admin = admin.cookie.unwrap();
        let r = send(
            &app,
            "POST",
            "/api/v1/auth/users",
            Some(("cookie", &admin)),
            create,
        )
        .await;
        assert_eq!(r.code, StatusCode::NO_CONTENT);
        login_as(&app, "reader", "password2", "203.0.113.5", FIREFOX).await;
        let seen = sent(&alerts);
        assert_eq!(seen.len(), expected, "admins_only={admins_only}: {seen:?}");
        assert!(seen.iter().all(|m| m.starts_with("reader signed in")));
    }
}

#[tokio::test]
async fn the_second_step_of_two_factor_alerts_not_the_password_step() {
    let (app, alerts) = alerting_app(&alert_db().await, &[]).await;
    let (_, secret, _, _, _) = enrol(&app).await;
    assert!(alerts.lock().unwrap().is_empty());

    let body = json!({ "username": "admin", "password": "password1" });
    let r = post_as(&app, "/api/v1/auth/login", "203.0.113.5", FIREFOX, &body).await;
    assert_eq!(r.body["second_factor"], "totp");
    assert!(alerts.lock().unwrap().is_empty(), "no session yet");

    let pending = r.body["pending"].as_str().unwrap();
    let code = json!({ "pending": pending, "code": code_for(&secret, 1) });
    let r = post_as(
        &app,
        "/api/v1/auth/login/totp",
        "203.0.113.5",
        FIREFOX,
        &code,
    )
    .await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let seen = sent(&alerts);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].contains("(password and code)"), "{}", seen[0]);
}

#[tokio::test]
async fn an_alert_carries_no_secret_and_a_tidy_user_agent() {
    let (app, alerts) = alerting_app(&alert_db().await, &[]).await;
    send(&app, "POST", "/api/v1/auth/setup", None, SETUP).await;
    // A tab is the one control character a header value may carry.
    let agent = format!("evil\tagent {}", "x".repeat(400));
    let body = json!({ "username": "admin", "password": "password1" });
    let r = post_as(&app, "/api/v1/auth/login", "203.0.113.5", &agent, &body).await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    let session = r.cookie.unwrap();
    let seen = sent(&alerts);
    let message = &seen[0];
    assert!(!message.contains("password1"), "{message}");
    assert!(!message.contains("adminkey"), "{message}");
    assert!(!message.contains("signing"), "{message}");
    let token = session.split_once('=').unwrap().1;
    assert!(!message.contains(token), "{message}");
    assert!(!message.chars().any(char::is_control), "{message:?}");
    assert!(message.ends_with("…."), "{message}");
    assert!(message.chars().count() < 260, "{}", message.chars().count());
    assert!(!message.contains(&agent[..150]), "the agent is cut short");
}

#[tokio::test]
async fn a_deleted_account_forgets_its_devices() {
    let db = alert_db().await;
    let (app, _) = alerting_app(
        &db,
        &[("INFINIDYSK__AUTH__LOGIN_ALERT__ADMINS_ONLY", "false")],
    )
    .await;
    let admin = send(&app, "POST", "/api/v1/auth/setup", None, SETUP)
        .await
        .cookie
        .unwrap();
    let cookie = Some(("cookie", admin.as_str()));
    let create = r#"{"username":"reader","password":"password2"}"#;
    send(&app, "POST", "/api/v1/auth/users", cookie, create).await;
    login_as(&app, "reader", "password2", "203.0.113.5", FIREFOX).await;
    assert_eq!(db.login_devices("reader").await.unwrap().len(), 1);
    let r = send(&app, "DELETE", "/api/v1/auth/users/reader", cookie, "").await;
    assert_eq!(r.code, StatusCode::NO_CONTENT);
    assert_eq!(db.login_devices("reader").await.unwrap(), []);
}
