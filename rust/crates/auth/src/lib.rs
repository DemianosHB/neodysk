//! Admin login: one account (argon2id) or single sign-on, HMAC-signed session cookies, and
//! the admin API key.
//!
//! A password session cookie is `<expiry>.<username>.<mac>`, signed over the expiry, the
//! account's password hash and username, so changing the password or `auth.session_key`
//! ends every password session of that account. An SSO session also carries the role the
//! claim mapping granted and is signed over it, the issuer and the client ID instead.
//!
//! The binary re-exports this crate as its `auth` module and the [`oidc`] submodule as its
//! `oidc` module, so every `crate::auth::…`/`crate::oidc::…` path it had still resolves
//! (#394).

pub mod oidc;

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use argon2::{Argon2, PasswordHasher as _, PasswordVerifier as _};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit as _, Mac as _};
use infinidysk_core::secret::same;
use infinidysk_db::Db;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use tokio::sync::{RwLock, Semaphore};
use utoipa::ToSchema;

use config::{AuthMode, ConfigStore, Settings};
use infinidysk_config as config;

pub const COOKIE: &str = "infinidysk_session";
/// Marks a session started through SSO: `sso.<expiry>.<username>.<role>.<settings>.<mac>`
/// (before roles: `sso.<expiry>.<username>.<settings>.<mac>`). A password session is
/// `<expiry>.<username>.<mac>` and starts with a digit.
const SSO: &str = "sso.";
/// A hash verified against when the username matches no account, so a wrong username
/// costs the same as a wrong password.
const DUMMY_HASH: &str = "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const SESSION_SECS: u64 = 30 * 24 * 60 * 60;
const MIN_PASSWORD: usize = 8;
const MAX_FIELD: usize = 1024;
/// Failed sign-ins remembered per client address, and over all clients, within this window.
const LOGIN_WINDOW: Duration = Duration::from_mins(10);
/// Failures per address in the window that start a lockout, and over all clients.
const LOGIN_MAX_FAILURES: usize = 5;
const LOGIN_GLOBAL_MAX: usize = 50;
/// Lockout after `LOGIN_MAX_FAILURES`, doubled per extra failure, capped at `LOCKOUT_MAX`.
const LOCKOUT_BASE: Duration = Duration::from_secs(60);
const LOCKOUT_MAX: Duration = Duration::from_mins(15);
/// Cap on remembered client addresses, so a scan cannot grow the map without bound.
const MAX_REMEMBERED_IPS: usize = 4096;

/// A sign-in account: the single admin plus any number of read-only users.
#[derive(Clone)]
struct Account {
    username: String,
    hash: String,
    role: Role,
}

/// An account's role, as sessions and the API see it. Mirrors `infinidysk_db::Role`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    ReadOnly,
}

impl From<infinidysk_db::Role> for Role {
    fn from(role: infinidysk_db::Role) -> Self {
        match role {
            infinidysk_db::Role::Admin => Self::Admin,
            infinidysk_db::Role::ReadOnly => Self::ReadOnly,
        }
    }
}

impl From<Role> for infinidysk_db::Role {
    fn from(role: Role) -> Self {
        match role {
            Role::Admin => Self::Admin,
            Role::ReadOnly => Self::ReadOnly,
        }
    }
}

/// How a session was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Password,
    Sso,
}

pub struct Session {
    user: String,
    method: Method,
    role: Role,
    /// An SSO session started under the saved SSO settings.
    current: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error(transparent)]
    Db(#[from] infinidysk_db::Error),
    #[error("building the SSO HTTP client failed")]
    Http(#[from] reqwest::Error),
    #[error("invalid admin credentials in the environment: {0}")]
    Env(String),
}

/// Every API error body. Defined here because the auth handlers answer with it and the
/// admin API re-exports it, so a client sees one shape whichever route refused.
#[derive(Serialize, ToSchema)]
pub struct ApiError {
    pub error: String,
    /// The dotted setting path the error is about, like `mount.dir`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

pub struct Auth {
    db: Db,
    config: Arc<RwLock<ConfigStore>>,
    admin: RwLock<Option<Account>>,
    /// The additional (read-only) sign-in accounts.
    users: RwLock<Vec<Account>>,
    /// One password hash at a time, so login attempts cannot starve streaming of CPU.
    hashing: Semaphore,
    /// Failed sign-ins per client address and overall, with progressive lockout.
    throttle: Mutex<LoginThrottle>,
    pub sso: crate::oidc::Sso,
}

impl Auth {
    pub async fn load(db: Db, config: Arc<RwLock<ConfigStore>>) -> Result<Self, LoadError> {
        let mut admin = None;
        let mut users = Vec::new();
        for (username, hash, role) in db.accounts().await? {
            let account = Account {
                role: Role::from(role),
                username,
                hash,
            };
            if account.role == Role::Admin {
                admin = Some(account);
            } else {
                users.push(account);
            }
        }
        let mode = config.read().await.settings().auth.mode;
        if mode != AuthMode::Required {
            tracing::warn!(
                ?mode,
                "admin authentication is not required for every client"
            );
        }
        let auth = Self {
            db,
            config,
            admin: RwLock::new(admin),
            users: RwLock::new(users),
            hashing: Semaphore::new(1),
            throttle: Mutex::new(LoginThrottle::default()),
            sso: crate::oidc::Sso::new()?,
        };
        auth.provision_admin_from_env().await?;
        Ok(auth)
    }

    /// Creates the admin account from `INFINIDYSK_ADMIN_USERNAME` and
    /// `INFINIDYSK_ADMIN_PASSWORD` when no admin exists yet, so an exposed fresh install
    /// cannot be claimed by whoever reaches it first.
    async fn provision_admin_from_env(&self) -> Result<(), LoadError> {
        let username = std::env::var("INFINIDYSK_ADMIN_USERNAME").ok();
        let password = std::env::var("INFINIDYSK_ADMIN_PASSWORD").ok();
        match (username, password) {
            (Some(username), Some(password)) => {
                if self.admin.read().await.is_some() {
                    tracing::warn!(
                        "INFINIDYSK_ADMIN_USERNAME is set but an admin account already exists; ignoring it"
                    );
                    return Ok(());
                }
                if let Err(Fail::Bad(msg)) = check(&username, &password) {
                    return Err(LoadError::Env(msg.to_string()));
                }
                let hash = self
                    .hash(password)
                    .await
                    .map_err(|_| LoadError::Env("password hashing failed".to_owned()))?;
                if !self.db.create_admin(&username, &hash).await? {
                    return Ok(());
                }
                *self.admin.write().await = Some(Account {
                    username,
                    hash,
                    role: Role::Admin,
                });
                tracing::info!("created the admin account from the environment");
            }
            (Some(_), None) | (None, Some(_)) => {
                tracing::warn!(
                    "INFINIDYSK_ADMIN_USERNAME and INFINIDYSK_ADMIN_PASSWORD must be set together; ignoring them"
                );
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// Reloads the additional accounts from the store after a change.
    async fn reload_users(&self) -> Result<(), Fail> {
        let mut users = Vec::new();
        for (username, hash, role) in self.db.accounts().await? {
            if role != infinidysk_db::Role::Admin {
                users.push(Account {
                    role: Role::from(role),
                    username,
                    hash,
                });
            }
        }
        *self.users.write().await = users;
        Ok(())
    }

    /// The account with this username, admin or read-only; case-insensitive, as in C#.
    async fn account(&self, username: &str) -> Option<Account> {
        let lower = username.to_lowercase();
        if let Some(admin) = self.admin.read().await.clone()
            && same(admin.username.to_lowercase().as_bytes(), lower.as_bytes())
        {
            return Some(admin);
        }
        self.users
            .read()
            .await
            .iter()
            .find(|u| same(u.username.to_lowercase().as_bytes(), lower.as_bytes()))
            .cloned()
    }

    pub async fn settings(&self) -> Settings {
        self.config.read().await.settings().clone()
    }

    async fn session_key(&self) -> String {
        self.config
            .read()
            .await
            .settings()
            .auth
            .session_key
            .0
            .clone()
    }

    /// The signed-in session, if `headers` carry a valid session cookie.
    async fn session(&self, headers: &HeaderMap) -> Option<Session> {
        let token = cookie(headers, COOKIE)?;
        let config = self.config.read().await;
        let settings = config.settings();
        let key = settings.auth.session_key.0.clone();
        if key.is_empty() {
            return None;
        }
        if let Some(rest) = token.strip_prefix(SSO) {
            let oidc = &settings.auth.oidc;
            if !oidc.enabled() {
                return None;
            }
            let (issuer, client_id) = (oidc.issuer.clone(), oidc.client_id.clone());
            let saved = sso_settings(&key, settings);
            drop(config);
            let mut parts = rest.split('.');
            let (expiry, user, role, proven, mac) = match (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) {
                // `sso.<expiry>.<user>.<role>.<proven>.<mac>`
                (Some(exp), Some(usr), Some(rol), Some(prv), Some(mac), None) => {
                    (exp, usr, Some(rol), prv, mac)
                }
                // Before roles existed every SSO session was admin: `sso.<expiry>.<user>.<proven>.<mac>`.
                (Some(exp), Some(usr), Some(prv), Some(mac), None, None) => {
                    (exp, usr, None, prv, mac)
                }
                _ => return None,
            };
            if expiry.parse::<u64>().ok()? <= now() {
                return None;
            }
            let role = match role {
                // A pre-roles cookie was issued when every SSO user was admin.
                Some("admin") | None => Role::Admin,
                Some("read_only") => Role::ReadOnly,
                _ => return None,
            };
            let mac = URL_SAFE_NO_PAD.decode(mac).ok()?;
            sign_sso(&key, expiry, user, role, proven, &issuer, &client_id)
                .verify_slice(&mac)
                .ok()?;
            return Some(Session {
                user: String::from_utf8(URL_SAFE_NO_PAD.decode(user).ok()?).ok()?,
                method: Method::Sso,
                role,
                current: same(proven.as_bytes(), saved.as_bytes()),
            });
        }
        let password = settings.auth.password_login();
        drop(config);
        if !password {
            return None;
        }
        let (expiry, rest) = token.split_once('.')?;
        if expiry.parse::<u64>().ok()? <= now() {
            return None;
        }
        if let Some((user, mac)) = rest.split_once('.') {
            // `<expiry>.<user>.<mac>`, signed over the account's hash and username.
            let user = String::from_utf8(URL_SAFE_NO_PAD.decode(user).ok()?).ok()?;
            let account = self.account(&user).await?;
            let mac = URL_SAFE_NO_PAD.decode(mac).ok()?;
            sign(&key, expiry, &account).verify_slice(&mac).ok()?;
            return Some(Session {
                user: account.username,
                method: Method::Password,
                role: account.role,
                current: false,
            });
        }
        // Before accounts carried a username the cookie was `<expiry>.<mac>` over the
        // single admin's hash; it stays valid as an admin session.
        let admin = self.admin.read().await.clone()?;
        let mac = URL_SAFE_NO_PAD.decode(rest).ok()?;
        sign(&key, expiry, &admin).verify_slice(&mac).ok()?;
        Some(Session {
            user: admin.username,
            method: Method::Password,
            role: admin.role,
            current: false,
        })
    }

    /// The role a request carries: the local-network bypass and the admin API key are
    /// admin; a session carries its own role. `None` when the request has no credential.
    pub async fn clearance(&self, headers: &HeaderMap, extensions: &Extensions) -> Option<Role> {
        if self.exempt(headers, extensions).await {
            return Some(Role::Admin);
        }
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "));
        if let Some(given) = headers
            .get("x-api-key")
            .map(header::HeaderValue::as_bytes)
            .or(bearer)
        {
            let key = self.config.read().await.settings().auth.api_key.0.clone();
            if !key.is_empty() && same(given, key.as_bytes()) {
                return Some(Role::Admin);
            }
        }
        self.session(headers).await.map(|s| s.role)
    }

    /// A valid session cookie, or `X-Api-Key` / `Authorization: Bearer` equal to
    /// `auth.api_key` (scrapers can only send the latter).
    pub async fn allowed(&self, headers: &HeaderMap) -> bool {
        self.session(headers).await.is_some() || self.api_key(headers).await
    }

    /// `X-Api-Key` / `Authorization: Bearer` equal to `auth.api_key`.
    async fn api_key(&self, headers: &HeaderMap) -> bool {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.as_bytes().strip_prefix(b"Bearer "));
        if let Some(given) = headers
            .get("x-api-key")
            .map(header::HeaderValue::as_bytes)
            .or(bearer)
        {
            let key = self.config.read().await.settings().auth.api_key.0.clone();
            return !key.is_empty() && same(given, key.as_bytes());
        }
        false
    }

    /// Whether `auth.mode` lets this client in without signing in.
    pub async fn exempt(&self, headers: &HeaderMap, extensions: &Extensions) -> bool {
        let config = self.config.read().await;
        let settings = config.settings();
        let mode = settings.auth.mode;
        let trusted = trusted_proxies(settings);
        drop(config);
        match mode {
            AuthMode::Required => false,
            AuthMode::Disabled => true,
            AuthMode::Local => extensions
                .get::<ConnectInfo<SocketAddr>>()
                .and_then(|ConnectInfo(addr)| {
                    infinidysk_webdav::client_ip(headers, addr.ip(), &trusted)
                })
                .is_some_and(local),
        }
    }

    async fn issue(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
        account: &Account,
    ) -> [(header::HeaderName, String); 1] {
        let secure = secure_cookie(&self.settings().await, headers, extensions);
        let expiry = (now() + SESSION_SECS).to_string();
        let user = URL_SAFE_NO_PAD.encode(&account.username);
        let mac = sign(&self.session_key().await, &expiry, account).finalize();
        let token = format!(
            "{expiry}.{user}.{}",
            URL_SAFE_NO_PAD.encode(mac.into_bytes())
        );
        set_cookie(secure, &token, SESSION_SECS)
    }

    async fn hash(&self, password: String) -> Result<String, Fail> {
        let _permit = self.hashing.acquire().await.map_err(|_| Fail::Internal)?;
        tokio::task::spawn_blocking(move || {
            Argon2::default()
                .hash_password(password.as_bytes())
                .map(|h| h.to_string())
        })
        .await
        .map_err(|_| Fail::Internal)?
        .map_err(|error| {
            tracing::warn!(reason = %error, "password hashing failed");
            Fail::Internal
        })
    }

    async fn verify(&self, password: String, hash: String) -> Result<bool, Fail> {
        let _permit = self.hashing.acquire().await.map_err(|_| Fail::Internal)?;
        tokio::task::spawn_blocking(move || {
            infinidysk_import::verify_legacy(&hash, &password).unwrap_or_else(|| {
                Argon2::default()
                    .verify_password(password.as_bytes(), hash.as_str())
                    .is_ok()
            })
        })
        .await
        .map_err(|_| Fail::Internal)
    }
}

/// Gates routes on a valid credential. Safe methods and read paths accept any role
/// (read-only accounts browse the UI); mutating methods and the secret-revealing
/// `/api/v1/settings/keys/` are admin only.
pub async fn require(State(auth): State<Arc<Auth>>, request: Request, next: Next) -> Response {
    let mutating = !matches!(request.method().as_str(), "GET" | "HEAD" | "OPTIONS");
    let admin_only_path = request.uri().path().starts_with("/api/v1/settings/keys/");
    match auth
        .clearance(request.headers(), request.extensions())
        .await
    {
        Some(_) if !mutating && !admin_only_path => next.run(request).await,
        Some(Role::Admin) => next.run(request).await,
        Some(_) => Fail::Forbidden("this needs an admin account").into_response(),
        None => Fail::Unauthorized.into_response(),
    }
}

/// Gates routes on an admin session, the admin API key, or the local-network bypass.
pub async fn require_admin(
    State(auth): State<Arc<Auth>>,
    request: Request,
    next: Next,
) -> Response {
    match auth
        .clearance(request.headers(), request.extensions())
        .await
    {
        Some(Role::Admin) => next.run(request).await,
        Some(_) => Fail::Forbidden("this needs an admin account").into_response(),
        None => Fail::Unauthorized.into_response(),
    }
}

/// Like [`require`], for a page a browser opens: without a session it goes to the sign-in
/// form instead of getting a JSON error.
pub async fn require_page(State(auth): State<Arc<Auth>>, request: Request, next: Next) -> Response {
    if auth.exempt(request.headers(), request.extensions()).await
        || auth.allowed(request.headers()).await
    {
        next.run(request).await
    } else {
        Redirect::to("/").into_response()
    }
}

pub fn router(auth: Arc<Auth>) -> Router {
    Router::new()
        .route("/api/v1/auth/users", get(list_users).post(create_user))
        .route(
            "/api/v1/auth/users/{username}",
            axum::routing::put(reset_user_password).delete(delete_user),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&auth),
            require_admin,
        ))
        .route("/api/v1/auth/password", put(change_password))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&auth),
            require,
        ))
        .route("/api/v1/auth", get(status))
        .route("/api/v1/auth/setup", post(setup))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route(crate::oidc::LOGIN, get(crate::oidc::login))
        .route(crate::oidc::CALLBACK, get(crate::oidc::callback))
        .with_state(auth)
}

pub enum Fail {
    Bad(&'static str),
    Unauthorized,
    Forbidden(&'static str),
    NotFound(&'static str),
    WrongLogin,
    /// Too many failed sign-ins; the `Retry-After` holds how long the lockout lasts.
    TooMany(Duration),
    Conflict,
    Internal,
}

impl From<infinidysk_db::Error> for Fail {
    fn from(error: infinidysk_db::Error) -> Self {
        tracing::warn!(reason = %error, "auth request failed");
        Self::Internal
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        let (code, error, retry_after) = match self {
            Self::Bad(msg) => (StatusCode::BAD_REQUEST, msg, None),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "not signed in", None),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, msg, None),
            Self::NotFound(msg) => (StatusCode::NOT_FOUND, msg, None),
            Self::WrongLogin => (StatusCode::UNAUTHORIZED, "wrong username or password", None),
            Self::TooMany(retry) => (
                StatusCode::TOO_MANY_REQUESTS,
                "too many failed sign-in attempts; try again later",
                Some(retry.as_secs().max(1)),
            ),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "an admin account already exists",
                None,
            ),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal error", None),
        };
        let mut response = (code, Json(json!({ "error": error }))).into_response();
        if let Some(secs) = retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        response
    }
}

#[derive(Deserialize, ToSchema)]
pub struct Login {
    username: String,
    password: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewPassword {
    current_password: String,
    /// Keeps the current username when absent.
    username: Option<String>,
    /// At least 8 characters.
    password: String,
}

#[derive(Serialize, ToSchema)]
#[allow(clippy::struct_excessive_bools)] // Independent flags the sign-in page reads.
pub struct AuthStatus {
    /// This client must sign in; `false` when `auth.mode` exempts it.
    required: bool,
    /// No admin account exists and SSO is off; `POST /api/v1/auth/setup` creates it.
    setup_required: bool,
    /// An admin account with a password exists.
    account: bool,
    /// The sign-in page offers username and password.
    password_login: bool,
    /// The sign-in page offers Sign in with SSO.
    sso: bool,
    /// Identity provider name for the SSO button; `SSO` unless `auth.oidc.display_name` is set.
    sso_name: String,
    /// The signed-in username.
    user: Option<String>,
    /// The signed-in account's role.
    role: Option<Role>,
    /// How `user` signed in.
    method: Option<Method>,
    /// The SSO session was started under the saved SSO settings, so it proves they work.
    sso_current: bool,
}

fn check(username: &str, password: &str) -> Result<(), Fail> {
    if username.trim().is_empty() || username.len() > MAX_FIELD {
        return Err(Fail::Bad("username must be 1-1024 bytes"));
    }
    if password.chars().count() < MIN_PASSWORD || password.len() > MAX_FIELD {
        return Err(Fail::Bad("password must be at least 8 characters"));
    }
    Ok(())
}

#[utoipa::path(get, path = "/api/v1/auth", tag = "auth", security(()),
    responses((status = 200, body = AuthStatus)))]
pub async fn status(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
) -> Json<AuthStatus> {
    let account = auth.admin.read().await.is_some();
    let config = auth.config.read().await;
    let a = &config.settings().auth;
    let (sso, password) = (a.oidc.enabled(), a.password_login());
    let sso_name = a.oidc.display_name().to_owned();
    drop(config);
    let session = auth.session(&headers).await;
    Json(AuthStatus {
        required: !auth.exempt(&headers, &extensions).await,
        setup_required: !account && !sso,
        account,
        password_login: account && password,
        sso,
        sso_name,
        method: session.as_ref().map(|s| s.method),
        sso_current: session
            .as_ref()
            .is_some_and(|s| s.method == Method::Sso && s.current),
        role: session.as_ref().map(|s| s.role),
        user: session.map(|s| s.user),
    })
}

async fn sso_on(auth: &Auth) -> bool {
    auth.config.read().await.settings().auth.oidc.enabled()
}

/// Creates the admin account and signs in; only while none exists. On a fresh install,
/// `INFINIDYSK_ADMIN_USERNAME`/`INFINIDYSK_ADMIN_PASSWORD` can provision the admin at boot
/// instead, so an exposed first run is not claimed by whoever reaches it first.
#[utoipa::path(post, path = "/api/v1/auth/setup", tag = "auth", security(()), request_body = Login,
    responses(
        (status = 204, description = "Signed in; sets the session cookie"),
        (status = 400, body = ApiError),
        (status = 403, body = ApiError, description = "Sign-in uses SSO"),
        (status = 409, body = ApiError, description = "An admin account already exists"),
    ))]
pub async fn setup(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<Login>,
) -> Result<Response, Fail> {
    if sso_on(&auth).await {
        return Err(Fail::Forbidden(
            "sign-in uses SSO, so no admin account can be created",
        ));
    }
    check(&body.username, &body.password)?;
    if auth.admin.read().await.is_some() {
        return Err(Fail::Conflict);
    }
    let hash = auth.hash(body.password).await?;
    let admin = Account {
        username: body.username,
        hash,
        role: Role::Admin,
    };
    let mut current = auth.admin.write().await;
    if current.is_some() || !auth.db.create_admin(&admin.username, &admin.hash).await? {
        return Err(Fail::Conflict);
    }
    *current = Some(admin.clone());
    drop(current);
    tracing::info!("admin account created");
    Ok((
        StatusCode::NO_CONTENT,
        auth.issue(&headers, &extensions, &admin).await,
    )
        .into_response())
}

#[utoipa::path(post, path = "/api/v1/auth/login", tag = "auth", security(()), request_body = Login,
    responses(
        (status = 204, description = "Signed in; sets the session cookie"),
        (status = 401, body = ApiError),
        (status = 403, body = ApiError, description = "Password sign-in is turned off"),
    ))]
pub async fn login(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<Login>,
) -> Result<Response, Fail> {
    let settings = auth.settings().await;
    if !settings.auth.password_login() {
        return Err(Fail::Forbidden(
            "password sign-in is turned off; sign in with SSO",
        ));
    }
    let ip = client_ip(&headers, &extensions, &settings);
    let now = Instant::now();
    let retry = auth
        .throttle
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .check(ip, now);
    if let Some(retry) = retry {
        tracing::warn!(%ip, retry_after = retry.as_secs(), "admin login throttled");
        return Err(Fail::TooMany(retry));
    }
    // Hash first so a wrong username costs the same as a wrong password.
    let account = auth.account(&body.username).await;
    let hash = account
        .as_ref()
        .map_or_else(|| DUMMY_HASH.to_owned(), |a| a.hash.clone());
    let ok = auth.verify(body.password.clone(), hash).await? && account.is_some();
    if !ok {
        auth.throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failure(ip, now);
        tracing::warn!(reason = "wrong username or password", "login rejected");
        return Err(Fail::WrongLogin);
    }
    auth.throttle
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .success(ip);
    let mut account = account.expect("checked above");
    // A C# admin password is rehashed on first sign-in, ending its other sessions.
    if account.role == Role::Admin && infinidysk_import::is_legacy(&account.hash) {
        account.hash = auth.hash(body.password).await?;
        auth.db.set_admin(&account.username, &account.hash).await?;
        *auth.admin.write().await = Some(account.clone());
        tracing::info!("admin password carried over from the C# install");
    }
    Ok((
        StatusCode::NO_CONTENT,
        auth.issue(&headers, &extensions, &account).await,
    )
        .into_response())
}

#[utoipa::path(post, path = "/api/v1/auth/logout", tag = "auth", security(()),
    responses((status = 204, description = "Clears the session cookie")))]
pub async fn logout(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
) -> impl IntoResponse {
    let secure = secure_cookie(&auth.settings().await, &headers, &extensions);
    (StatusCode::NO_CONTENT, set_cookie(secure, "", 0))
}

/// Changes the admin password (and optionally username); other password sessions end.
#[utoipa::path(put, path = "/api/v1/auth/password", tag = "auth", request_body = NewPassword,
    responses(
        (status = 204, description = "Changed; a password session gets a fresh cookie"),
        (status = 400, body = ApiError),
    ))]
pub async fn change_password(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<NewPassword>,
) -> Result<Response, Fail> {
    let Some(current) = auth.admin.read().await.clone() else {
        return Err(Fail::Unauthorized);
    };
    // Read before the new hash ends password sessions.
    let caller = auth.session(&headers).await.map(|s| s.method);
    let username = body.username.unwrap_or(current.username);
    check(&username, &body.password)?;
    if !auth.verify(body.current_password, current.hash).await? {
        return Err(Fail::Bad("current password is wrong"));
    }
    let admin = Account {
        hash: auth.hash(body.password).await?,
        username,
        role: Role::Admin,
    };
    auth.db.set_admin(&admin.username, &admin.hash).await?;
    *auth.admin.write().await = Some(admin.clone());
    tracing::info!("admin password changed; other password sessions signed out");
    if caller == Some(Method::Password) {
        return Ok((
            StatusCode::NO_CONTENT,
            auth.issue(&headers, &extensions, &admin).await,
        )
            .into_response());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// An account as the user list reports it; never the hash.
#[derive(Serialize, ToSchema)]
pub struct UserInfo {
    username: String,
    role: Role,
}

#[utoipa::path(get, path = "/api/v1/auth/users", tag = "auth",
    responses((status = 200, body = Vec<UserInfo>)))]
async fn list_users(State(auth): State<Arc<Auth>>) -> Result<Json<Vec<UserInfo>>, Fail> {
    let mut users = Vec::new();
    if let Some(admin) = auth.admin.read().await.clone() {
        users.push(UserInfo {
            username: admin.username,
            role: admin.role,
        });
    }
    users.extend(auth.users.read().await.iter().map(|u| UserInfo {
        username: u.username.clone(),
        role: u.role,
    }));
    Ok(Json(users))
}

#[derive(Deserialize, ToSchema)]
pub struct NewUser {
    username: String,
    /// At least 8 characters.
    password: String,
    /// Only `read_only` can be created; the single admin account is not.
    role: Option<Role>,
}

#[utoipa::path(post, path = "/api/v1/auth/users", tag = "auth", request_body = NewUser,
    responses(
        (status = 204, description = "Created"),
        (status = 400, body = ApiError),
        (status = 409, body = ApiError, description = "The username is taken"),
    ))]
async fn create_user(
    State(auth): State<Arc<Auth>>,
    Json(body): Json<NewUser>,
) -> Result<StatusCode, Fail> {
    check(&body.username, &body.password)?;
    let role = body.role.unwrap_or(Role::ReadOnly);
    if role == Role::Admin {
        return Err(Fail::Bad(
            "only read-only accounts can be added; the admin account changes through its password",
        ));
    }
    if auth.account(&body.username).await.is_some() {
        return Err(Fail::Conflict);
    }
    let hash = auth.hash(body.password).await?;
    if !auth
        .db
        .create_user(&body.username, &hash, role.into())
        .await?
    {
        return Err(Fail::Conflict);
    }
    auth.reload_users().await?;
    tracing::info!(user = %body.username, "read-only account created");
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/api/v1/auth/users/{username}", tag = "auth",
    params(("username" = String, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, body = ApiError, description = "The admin account cannot be deleted"),
        (status = 404, body = ApiError),
    ))]
async fn delete_user(
    State(auth): State<Arc<Auth>>,
    axum::extract::Path(username): axum::extract::Path<String>,
) -> Result<StatusCode, Fail> {
    if auth.admin.read().await.as_ref().is_some_and(|a| {
        same(
            a.username.to_lowercase().as_bytes(),
            username.to_lowercase().as_bytes(),
        )
    }) {
        return Err(Fail::Bad("the admin account cannot be deleted"));
    }
    if !auth.db.delete_user(&username).await? {
        return Err(Fail::NotFound("no such account"));
    }
    auth.reload_users().await?;
    tracing::info!(user = %username, "account deleted; its sessions end with the hash");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct UserPassword {
    /// At least 8 characters.
    password: String,
}

#[utoipa::path(put, path = "/api/v1/auth/users/{username}", tag = "auth",
    params(("username" = String, Path)), request_body = UserPassword,
    responses(
        (status = 204, description = "Password changed; the account's sessions end"),
        (status = 400, body = ApiError),
        (status = 404, body = ApiError),
    ))]
async fn reset_user_password(
    State(auth): State<Arc<Auth>>,
    axum::extract::Path(username): axum::extract::Path<String>,
    Json(body): Json<UserPassword>,
) -> Result<StatusCode, Fail> {
    if body.password.chars().count() < MIN_PASSWORD || body.password.len() > MAX_FIELD {
        return Err(Fail::Bad("password must be at least 8 characters"));
    }
    let hash = auth.hash(body.password).await?;
    if !auth.db.set_user_password(&username, &hash).await? {
        return Err(Fail::NotFound("no such account"));
    }
    auth.reload_users().await?;
    tracing::info!(user = %username, "account password changed; its sessions end");
    Ok(StatusCode::NO_CONTENT)
}

fn sign(key: &str, expiry: &str, account: &Account) -> Hmac<Sha256> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    for part in [expiry, "\0", &account.hash, "\0", &account.username] {
        mac.update(part.as_bytes());
    }
    mac
}

fn sign_sso(
    key: &str,
    expiry: &str,
    user: &str,
    role: Role,
    settings: &str,
    issuer: &str,
    client_id: &str,
) -> Hmac<Sha256> {
    let role = match role {
        Role::Admin => "admin",
        Role::ReadOnly => "read_only",
    };
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    for part in [
        "sso", "\0", expiry, "\0", user, "\0", role, "\0", settings, "\0", issuer, "\0", client_id,
    ] {
        mac.update(part.as_bytes());
    }
    mac
}

/// Names the settings that decide an SSO sign-in, so a session can say whether it proves
/// the saved ones work. Keyed, so the cookie reveals nothing about the client secret.
pub fn sso_settings(key: &str, settings: &Settings) -> String {
    let oidc = &settings.auth.oidc;
    // An empty redirect URI is derived from the public URL, so that decides the callback.
    let (source, redirect) = if oidc.redirect_uri.is_empty() {
        ("public-url", settings.network.public_url.as_str())
    } else {
        ("redirect-uri", oidc.redirect_uri.as_str())
    };
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    for part in [
        "sso-settings",
        "\0",
        &oidc.issuer,
        "\0",
        &oidc.client_id,
        "\0",
        &oidc.client_secret.0,
        "\0",
        source,
        "\0",
        redirect,
        "\0",
        &oidc.scopes,
        "\0",
        &oidc.username_claim,
        "\0",
        &oidc.role_claim,
        "\0",
        &oidc.admin_role,
    ] {
        mac.update(part.as_bytes());
    }
    URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..16])
}

/// The `Set-Cookie` value for a session `user` with `role`, started through SSO under the
/// settings fingerprint `proven`.
pub fn sso_session(
    secure: bool,
    auth: &config::Auth,
    user: &str,
    role: Role,
    proven: &str,
) -> String {
    let key = &auth.session_key.0;
    let expiry = (now() + SESSION_SECS).to_string();
    let user = URL_SAFE_NO_PAD.encode(user);
    let role_str = match role {
        Role::Admin => "admin",
        Role::ReadOnly => "read_only",
    };
    let mac = sign_sso(
        key,
        &expiry,
        &user,
        role,
        proven,
        &auth.oidc.issuer,
        &auth.oidc.client_id,
    )
    .finalize()
    .into_bytes();
    let token = format!(
        "{SSO}{expiry}.{user}.{role_str}.{proven}.{}",
        URL_SAFE_NO_PAD.encode(mac)
    );
    cookie_header(secure, COOKIE, &token, SESSION_SECS, "Strict")
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(name)?.strip_prefix('='))
}

fn set_cookie(secure: bool, value: &str, max_age: u64) -> [(header::HeaderName, String); 1] {
    [(
        header::SET_COOKIE,
        cookie_header(secure, COOKIE, value, max_age, "Strict"),
    )]
}

/// A `Set-Cookie` value; `Secure` when the app is reached over HTTPS (see [`secure_cookie`]).
pub fn cookie_header(
    secure: bool,
    name: &str,
    value: &str,
    max_age: u64,
    same_site: &str,
) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{name}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite={same_site}{secure}")
}

/// The configured reverse proxies, parsed.
fn trusted_proxies(settings: &Settings) -> Vec<infinidysk_webdav::IpNet> {
    settings
        .network
        .trusted_proxies
        .iter()
        .filter_map(|p| infinidysk_webdav::parse_proxy(p))
        .collect()
}

/// The peer address of the connection, when the server provides it.
fn peer(extensions: &Extensions) -> Option<IpAddr> {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip())
}

/// The client's address: the peer, or what a trusted proxy forwarded for it. Falls back to
/// the unspecified address when the peer is unknown, so the global limit still applies.
fn client_ip(headers: &HeaderMap, extensions: &Extensions, settings: &Settings) -> IpAddr {
    let trusted = trusted_proxies(settings);
    peer(extensions).map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |p| {
        infinidysk_webdav::client_ip(headers, p, &trusted).unwrap_or(p)
    })
}

/// Whether cookies need `Secure`: `network.public_url` is https, or a trusted proxy's
/// `X-Forwarded-Proto` says so. The header from any other peer is not trusted.
pub fn secure_cookie(settings: &Settings, headers: &HeaderMap, extensions: &Extensions) -> bool {
    let public = settings.network.public_url.trim();
    if public
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
    {
        return true;
    }
    let https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"));
    https
        && peer(extensions).is_some_and(|ip| {
            trusted_proxies(settings)
                .iter()
                .any(|net| net.contains(&ip))
        })
}

/// Failed sign-ins per client address and overall, within [`LOGIN_WINDOW`], with a
/// progressive lockout per address and one global.
#[derive(Debug, Default)]
struct LoginThrottle {
    per_ip: HashMap<IpAddr, VecDeque<Instant>>,
    global: VecDeque<Instant>,
    lockouts: HashMap<IpAddr, Instant>,
    global_lockout: Option<Instant>,
}

impl LoginThrottle {
    fn prune(queue: &mut VecDeque<Instant>, now: Instant) {
        while queue
            .front()
            .is_some_and(|t| now.duration_since(*t) >= LOGIN_WINDOW)
        {
            queue.pop_front();
        }
    }

    /// How long the client must wait before another sign-in, if it is locked out.
    fn check(&mut self, ip: IpAddr, now: Instant) -> Option<Duration> {
        Self::prune(&mut self.global, now);
        if let Some(until) = self.global_lockout
            && now < until
        {
            return Some(until - now);
        }
        if let Some(until) = self.lockouts.get(&ip)
            && now < *until
        {
            return Some(*until - now);
        }
        None
    }

    /// Records a failed sign-in; enough of them within the window lock the address out,
    /// progressively, and enough overall lock out every address.
    fn failure(&mut self, ip: IpAddr, now: Instant) {
        Self::prune(&mut self.global, now);
        self.global.push_back(now);
        let entry = self.per_ip.entry(ip).or_default();
        Self::prune(entry, now);
        entry.push_back(now);
        if entry.len() >= LOGIN_MAX_FAILURES {
            let extra = u32::try_from(entry.len() - LOGIN_MAX_FAILURES).unwrap_or(u32::MAX);
            self.lockouts.insert(ip, now + lockout_for(extra));
        }
        if self.global.len() >= LOGIN_GLOBAL_MAX {
            let extra = u32::try_from(self.global.len() - LOGIN_GLOBAL_MAX).unwrap_or(u32::MAX);
            self.global_lockout = Some(now + lockout_for(extra));
        }
        if self.per_ip.len() > MAX_REMEMBERED_IPS {
            self.per_ip.retain(|_, q| {
                q.back()
                    .is_some_and(|t| now.duration_since(*t) < LOGIN_WINDOW)
            });
            self.lockouts.retain(|ip, _| self.per_ip.contains_key(ip));
        }
    }

    /// A successful sign-in forgets the address's failures.
    fn success(&mut self, ip: IpAddr) {
        self.per_ip.remove(&ip);
        self.lockouts.remove(&ip);
    }
}

/// The lockout for `extra` failures past the limit: [`LOCKOUT_BASE`] doubled per extra
/// failure, capped at [`LOCKOUT_MAX`].
fn lockout_for(extra: u32) -> Duration {
    let mut wait = LOCKOUT_BASE;
    for _ in 0..extra.min(8) {
        wait = wait.saturating_mul(2);
    }
    wait.min(LOCKOUT_MAX)
}

const fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, last))
    }

    #[test]
    fn login_lockout_grows_progressively_and_expires() {
        let mut t = LoginThrottle::default();
        let start = Instant::now();
        let a = ip(1);
        let mut last = start;
        for i in 0..LOGIN_MAX_FAILURES {
            assert_eq!(t.check(a, start), None);
            last = start + Duration::from_secs(i as u64);
            t.failure(a, last);
        }
        // Locked out for LOCKOUT_BASE from the last failure; even a correct sign-in is
        // refused while it lasts.
        let at = start + Duration::from_secs(10);
        assert_eq!(t.check(a, at), Some(last + LOCKOUT_BASE - at));
        // The next failure doubles the lockout, from that failure's time.
        t.failure(a, at);
        let probe = start + Duration::from_secs(11);
        assert_eq!(t.check(a, probe), Some(at + LOCKOUT_BASE * 2 - probe));
        // Once the lockout and the window have passed, sign-in works again.
        let later = start + LOCKOUT_MAX + LOGIN_WINDOW + Duration::from_secs(1);
        assert_eq!(t.check(a, later), None);
        t.success(a);
        assert_eq!(t.check(a, start), None);
    }

    #[test]
    fn login_global_lockout_covers_every_address() {
        let mut t = LoginThrottle::default();
        let start = Instant::now();
        for i in 0..LOGIN_GLOBAL_MAX {
            t.failure(ip(u8::try_from(i + 1).unwrap_or(u8::MAX)), start);
        }
        assert_eq!(
            t.check(ip(200), start + Duration::from_secs(1)),
            Some(LOCKOUT_BASE.saturating_sub(Duration::from_secs(1)))
        );
        assert_eq!(
            t.check(ip(200), start + LOCKOUT_BASE + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn secure_cookie_follows_config_not_the_client_header() {
        let mut settings = Settings::default();
        let mut headers = HeaderMap::new();
        let mut ext = Extensions::new();
        assert!(!secure_cookie(&settings, &headers, &ext));
        // A client-supplied header without a trusted peer does not set Secure.
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(!secure_cookie(&settings, &headers, &ext));
        // A trusted proxy's header does; loopback is trusted by default.
        ext.insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 3000))));
        assert!(secure_cookie(&settings, &headers, &ext));
        // The same header from an untrusted peer does not.
        ext.insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 9], 3000))));
        assert!(!secure_cookie(&settings, &headers, &ext));
        // The configured public URL decides on its own.
        settings.network.public_url = "https://media.example.com".to_owned();
        assert!(secure_cookie(
            &settings,
            &HeaderMap::new(),
            &Extensions::new()
        ));
        settings.network.public_url = "http://media.example.com".to_owned();
        assert!(!secure_cookie(
            &settings,
            &HeaderMap::new(),
            &Extensions::new()
        ));
    }

    #[test]
    fn cookie_header_marks_secure_only_when_asked() {
        assert!(cookie_header(true, "c", "v", 1, "Strict").contains("; Secure"));
        assert!(!cookie_header(false, "c", "v", 1, "Strict").contains("Secure"));
    }
}
