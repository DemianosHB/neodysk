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
pub mod passkey;
pub mod totp;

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
use infinidysk_core::throttle::LoginThrottle;
use infinidysk_db::{Db, DeviceSeen, IpBlockPolicy, IpBlocker, ua_hash};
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
/// The longest password a sign-in accepts, for the password entry of `reset-password`.
pub const MAX_PASSWORD_BYTES: usize = MAX_FIELD;
/// How long the pending token of a sign-in that waits for its second factor lasts.
const PENDING_SECS: u64 = 5 * 60;
/// Shown by authenticator apps next to the username.
const TOTP_ISSUER: &str = "neodysk";
/// A sign-in account: the single admin plus any number of read-only users.
#[derive(Clone)]
struct Account {
    username: String,
    hash: String,
    role: Role,
    /// The base32 TOTP secret while two-factor sign-in is on. It is part of the session
    /// signature, so turning two-factor on or off ends the account's other sessions.
    totp: Option<String>,
    /// Counts every time two-factor was turned on or removed. Signed into the session once it
    /// is above zero, so a session from before an enrollment stays dead after a reset.
    totp_epoch: i64,
}

/// An account's role, as sessions and the API see it. Mirrors `infinidysk_db::Role`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    ReadOnly,
    /// May search, queue and fix content, but not change settings, keys, providers or users.
    User,
}

impl From<infinidysk_db::Role> for Role {
    fn from(role: infinidysk_db::Role) -> Self {
        match role {
            infinidysk_db::Role::Admin => Self::Admin,
            infinidysk_db::Role::ReadOnly => Self::ReadOnly,
            infinidysk_db::Role::User => Self::User,
        }
    }
}

impl Role {
    /// The name in session cookies and logs.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::ReadOnly => "read_only",
            Self::User => "user",
        }
    }
}

impl From<Role> for infinidysk_db::Role {
    fn from(role: Role) -> Self {
        match role {
            Role::Admin => Self::Admin,
            Role::ReadOnly => Self::ReadOnly,
            Role::User => Self::User,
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
    /// The account has two-factor sign-in on.
    totp: bool,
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

/// Receives the text of an alert for a sign-in from a new device (#830); the binary turns
/// it into a `login.new_device` notification.
pub type LoginAlertHook = Arc<dyn Fn(String) + Send + Sync>;

/// Devices remembered per account; the least recently used go first.
const KNOWN_DEVICES: usize = 10;
/// Accounts whose last alert is remembered, so the map cannot grow without bound.
const ALERTED_ACCOUNTS: usize = 1024;
/// How much of a `User-Agent` an alert shows.
const ALERT_UA_CHARS: usize = 120;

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
    /// The persistent block list: the second line after the throttle (#828).
    blocker: Arc<IpBlocker>,
    /// Failed second-factor codes per account, so a guesser who knows the password and
    /// switches address still runs into a lockout.
    codes: Mutex<CodeThrottle>,
    /// When each account last raised a new-device alert (#830).
    alerted: Mutex<HashMap<String, Instant>>,
    /// Receives the text of a new-device alert; set by the binary.
    login_events: Mutex<Option<LoginAlertHook>>,
    /// Passkey challenges waiting for the browser's answer.
    ceremonies: passkey::Ceremonies,
    pub sso: crate::oidc::Sso,
}

impl Auth {
    pub async fn load(db: Db, config: Arc<RwLock<ConfigStore>>) -> Result<Self, LoadError> {
        let blocker = Arc::new(IpBlocker::new(db.clone()));
        blocker.load().await?;
        Self::load_with(db, config, blocker).await
    }

    /// Like [`Self::load`], with a block list the binary shares with `WebDAV`.
    pub async fn load_with(
        db: Db,
        config: Arc<RwLock<ConfigStore>>,
        blocker: Arc<IpBlocker>,
    ) -> Result<Self, LoadError> {
        let mut admin = None;
        let mut users = Vec::new();
        let mut totp: HashMap<String, (Option<String>, i64)> = db
            .totp_accounts()
            .await?
            .into_iter()
            .map(|(user, secret, epoch)| (user, (secret, epoch)))
            .collect();
        for (username, hash, role) in db.accounts().await? {
            let (secret, totp_epoch) = totp.remove(&username).unwrap_or_default();
            let account = Account {
                role: Role::from(role),
                totp: secret,
                totp_epoch,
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
            blocker,
            codes: Mutex::new(CodeThrottle::default()),
            alerted: Mutex::new(HashMap::new()),
            login_events: Mutex::new(None),
            ceremonies: passkey::Ceremonies::default(),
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
                    totp: None,
                    totp_epoch: 0,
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
        let mut totp = self.totp_state().await?;
        for (username, hash, role) in self.db.accounts().await? {
            if role != infinidysk_db::Role::Admin {
                let (secret, totp_epoch) = totp.remove(&username).unwrap_or_default();
                users.push(Account {
                    role: Role::from(role),
                    totp: secret,
                    totp_epoch,
                    username,
                    hash,
                });
            }
        }
        *self.users.write().await = users;
        Ok(())
    }

    /// Re-reads which accounts have two-factor on, after a change.
    async fn reload_totp(&self) -> Result<(), Fail> {
        let mut state = self.totp_state().await?;
        if let Some(admin) = self.admin.write().await.as_mut() {
            (admin.totp, admin.totp_epoch) = state.remove(&admin.username).unwrap_or_default();
        }
        for user in self.users.write().await.iter_mut() {
            (user.totp, user.totp_epoch) = state.remove(&user.username).unwrap_or_default();
        }
        Ok(())
    }

    /// Per username: the TOTP secret while two-factor is on, and the epoch.
    async fn totp_state(&self) -> Result<HashMap<String, (Option<String>, i64)>, Fail> {
        Ok(self
            .db
            .totp_accounts()
            .await?
            .into_iter()
            .map(|(user, secret, epoch)| (user, (secret, epoch)))
            .collect())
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
                Some("user") => Role::User,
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
                totp: false,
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
                totp: account.totp.is_some(),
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
            totp: admin.totp.is_some(),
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

    /// v1 `ApiKeyValidator` gate for the fork routes: exempt like the admin routes
    /// ([`Auth::exempt`]), session cookie / admin key via [`Auth::allowed`], or the SAB-style
    /// `apikey` query param / `X-Api-Key` header matching `sab.api_key` or `auth.api_key`.
    pub async fn api_key_allowed(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
        query: Option<&str>,
    ) -> bool {
        if self.exempt(headers, extensions).await || self.allowed(headers).await {
            return true;
        }
        let given = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .or_else(|| {
                query.and_then(|q| {
                    q.split('&').find_map(|p| {
                        p.split_once('=')
                            .filter(|(k, _)| k.eq_ignore_ascii_case("apikey"))
                            .map(|(_, v)| v.to_owned())
                    })
                })
            });
        let Some(given) = given else {
            return false;
        };
        let (sab, admin) = {
            let store = self.config.read().await;
            let s = store.settings();
            let keys = (s.sab.api_key.0.clone(), s.auth.api_key.0.clone());
            drop(store);
            keys
        };
        (!sab.is_empty() && same(given.as_bytes(), sab.as_bytes()))
            || (!admin.is_empty() && same(given.as_bytes(), admin.as_bytes()))
    }

    /// Whether `auth.mode` lets this client in without signing in.
    pub async fn exempt(&self, headers: &HeaderMap, extensions: &Extensions) -> bool {
        let config = self.config.read().await;
        let settings = config.settings();
        let mode = settings.auth.mode;
        let trusted = trusted_proxies(settings);
        let pinned = local_networks(settings);
        drop(config);
        match mode {
            AuthMode::Required => false,
            AuthMode::Disabled => true,
            AuthMode::Local => extensions
                .get::<ConnectInfo<SocketAddr>>()
                .and_then(|ConnectInfo(addr)| {
                    infinidysk_core::proxy::client_ip(headers, addr.ip(), &trusted)
                })
                .is_some_and(|ip| local(ip, pinned.as_deref())),
        }
    }

    /// Receives the text of every new-device alert.
    pub fn set_login_events(&self, hook: LoginAlertHook) {
        *self
            .login_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// Records the device of a successful sign-in of `username` and, when it is new,
    /// raises the alert. Never fails a sign-in: a database error is only logged. A failed
    /// sign-in never gets here (the address block list covers those). `method` says how
    /// the account proved itself, for the alert text.
    async fn signed_in(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
        username: &str,
        role: Role,
        method: &str,
    ) {
        let settings = self.settings().await;
        let rule = &settings.auth.login_alert;
        if !rule.enabled || (rule.admins_only && role != Role::Admin) {
            return;
        }
        let ip = client_ip(headers, extensions, &settings);
        let agent = user_agent(headers);
        let seen = match self
            .db
            .note_login_device(
                username,
                ip,
                &ua_hash(agent),
                infinidysk_db::ip_blocks::now_ms(),
                KNOWN_DEVICES,
            )
            .await
        {
            Ok(seen) => seen,
            Err(error) => {
                tracing::warn!(reason = %error, "could not record a sign-in device");
                return;
            }
        };
        let what = match seen {
            DeviceSeen::Known => return,
            DeviceSeen::NewBrowser if rule.known_ip_only => return,
            DeviceSeen::NewBrowser => "browser",
            DeviceSeen::NewAddress => "address",
        };
        if !self.alert_due(
            username,
            Duration::from_secs(u64::from(rule.min_interval_seconds)),
        ) {
            tracing::debug!(user = %username, "new-device alert held back");
            return;
        }
        tracing::info!(user = %username, %ip, what, "sign-in from a new device");
        let hook = self
            .login_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(alert_text(username, what, method, ip, agent));
        }
    }

    /// Records the device of the account that was just created, without an alert: the
    /// admin who sets the instance up is not a stranger.
    async fn learn_device(&self, headers: &HeaderMap, extensions: &Extensions, username: &str) {
        let settings = self.settings().await;
        if !settings.auth.login_alert.enabled {
            return;
        }
        let ip = client_ip(headers, extensions, &settings);
        if let Err(error) = self
            .db
            .note_login_device(
                username,
                ip,
                &ua_hash(user_agent(headers)),
                infinidysk_db::ip_blocks::now_ms(),
                KNOWN_DEVICES,
            )
            .await
        {
            tracing::warn!(reason = %error, "could not record a sign-in device");
        }
    }

    /// Whether `username` may raise an alert now, i.e. `window` has passed since its last one;
    /// records the moment when it may.
    fn alert_due(&self, username: &str, window: Duration) -> bool {
        if window.is_zero() {
            return true;
        }
        let now = Instant::now();
        let mut alerted = self.alerted.lock().unwrap_or_else(PoisonError::into_inner);
        if alerted
            .get(username)
            .is_some_and(|last| now.saturating_duration_since(*last) < window)
        {
            return false;
        }
        if alerted.len() >= ALERTED_ACCOUNTS {
            alerted.retain(|_, last| now.saturating_duration_since(*last) < window);
        }
        alerted.insert(username.to_owned(), now);
        true
    }

    async fn issue(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
        account: &Account,
    ) -> [(header::HeaderName, String); 1] {
        let settings = self.settings().await;
        let secure = secure_cookie(&settings, headers, extensions);
        let path = cookie_path(&settings);
        let expiry = (now() + SESSION_SECS).to_string();
        let user = URL_SAFE_NO_PAD.encode(&account.username);
        let mac = sign(&self.session_key().await, &expiry, account).finalize();
        let token = format!(
            "{expiry}.{user}.{}",
            URL_SAFE_NO_PAD.encode(mac.into_bytes())
        );
        set_cookie(secure, &path, &token, SESSION_SECS)
    }

    async fn hash(&self, password: String) -> Result<String, Fail> {
        let _permit = self.hashing.acquire().await.map_err(|_| Fail::Internal)?;
        tokio::task::spawn_blocking(move || password_hash(&password))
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
            infinidysk_core::password::verify_legacy(&hash, &password).unwrap_or_else(|| {
                Argon2::default()
                    .verify_password(password.as_bytes(), hash.as_str())
                    .is_ok()
            })
        })
        .await
        .map_err(|_| Fail::Internal)
    }
}

fn password_hash(password: &str) -> argon2::password_hash::Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
}

/// The hash `reset-password` stores for a password typed twice.
pub fn reset_password_hash(password: &str, confirmation: &str) -> Result<String, &'static str> {
    check("admin", password).map_err(|_| "use at least 8 characters and at most 1024 bytes")?;
    if password != confirmation {
        return Err("the passwords do not match");
    }
    password_hash(password).map_err(|_| "could not hash the new password")
}

/// Mutating routes a [`Role::User`] may use: `(method, path)`, where `*` matches one path
/// segment. Everything else that mutates stays admin only, so a new route is closed to users
/// until it is listed here. Removing a file is not here: the bulk action route lets a user
/// check or replace, and refuses `remove` in its handler (see [`Role`] in the request extensions).
const USER_MAY: &[(&str, &str)] = &[
    // Queue: add by NZB upload or by URL (the Search page), pause or resume and delete one entry.
    ("POST", "/api/v1/queue"),
    ("POST", "/api/v1/queue/from-url"),
    // Only what the single routes a user may use do; removing history stays with admins.
    ("POST", "/api/v1/queue/actions"),
    ("PUT", "/api/v1/queue/*/paused"),
    ("DELETE", "/api/v1/queue/*"),
    // Look at an NZB before queuing it.
    ("POST", "/api/v1/nzb/inspect"),
    ("POST", "/api/v1/nzb/preview"),
    // Retry a failed download.
    ("POST", "/api/v1/history/*/retry"),
    // Health: re-check or replace one file, or many; PAR2 verify and repair.
    ("POST", "/api/v1/files/*/check"),
    ("POST", "/api/v1/files/*/repair"),
    ("POST", "/api/v1/files/*/par2"),
    ("DELETE", "/api/v1/files/*/par2"),
    ("POST", "/api/v1/files/*/verify"),
    ("DELETE", "/api/v1/files/*/verify"),
    ("POST", "/api/v1/health/action-needed"),
    // Pin and unpin a file or a folder.
    ("POST", "/api/v1/files/*/pin"),
    ("DELETE", "/api/v1/files/*/pin"),
    ("POST", "/api/v1/files/*/pin-folder"),
    ("DELETE", "/api/v1/files/*/pin-folder"),
];

/// Whether `path` is `pattern`, where a `*` segment matches any one segment.
fn matches_path(pattern: &str, path: &str) -> bool {
    let mut want = pattern.split('/');
    let mut got = path.trim_end_matches('/').split('/');
    loop {
        match (want.next(), got.next()) {
            (None, None) => return true,
            (Some("*"), Some(g)) => {
                if g.is_empty() {
                    return false;
                }
            }
            (Some(w), Some(g)) if w == g => {}
            _ => return false,
        }
    }
}

/// Whether `role` may call `method` on `path`. Reading is open to every role except for the
/// secret-revealing `/api/v1/settings/keys/`; writing is admin only, plus [`USER_MAY`] for users.
fn permitted(role: Role, method: &str, path: &str) -> bool {
    if role == Role::Admin {
        return true;
    }
    if matches!(method, "GET" | "HEAD" | "OPTIONS") {
        return !path.starts_with("/api/v1/settings/keys/");
    }
    role == Role::User
        && USER_MAY
            .iter()
            .any(|(m, pattern)| *m == method && matches_path(pattern, path))
}

/// Gates routes on a valid credential. Safe methods accept any role (read-only accounts
/// browse the UI); mutating methods are admin only except for the [`USER_MAY`] allow-list a
/// user account may use. The secret-revealing `/api/v1/settings/keys/` is admin only.
pub async fn require(State(auth): State<Arc<Auth>>, mut request: Request, next: Next) -> Response {
    match auth
        .clearance(request.headers(), request.extensions())
        .await
    {
        Some(role) if permitted(role, request.method().as_str(), request.uri().path()) => {
            // Handlers that split one route by action (bulk health) read the caller's role.
            request.extensions_mut().insert(role);
            next.run(request).await
        }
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
        Redirect::to(&cookie_path(&auth.settings().await)).into_response()
    }
}

pub fn router(auth: Arc<Auth>) -> Router {
    Router::new()
        .route("/api/v1/auth/users", get(list_users).post(create_user))
        .route(
            "/api/v1/auth/users/{username}",
            axum::routing::put(reset_user_password).delete(delete_user),
        )
        .route(
            "/api/v1/auth/users/{username}/totp",
            axum::routing::delete(reset_user_totp),
        )
        .route("/api/v1/security/ip-blocks", get(list_ip_blocks))
        .route(
            "/api/v1/security/ip-blocks/{address}",
            axum::routing::delete(delete_ip_block),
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
        .route("/api/v1/auth/login/totp", post(login_totp))
        .route(
            "/api/v1/auth/login/passkey/start",
            post(passkey::login_start),
        )
        .route(
            "/api/v1/auth/login/passkey/finish",
            post(passkey::login_finish),
        )
        .route("/api/v1/auth/logout", post(logout))
        // Self-service for the signed-in local account of any role: they check the session
        // themselves, because the role gate would refuse a read-only account's POST.
        .route("/api/v1/auth/totp", get(totp_status).delete(totp_disable))
        .route("/api/v1/auth/totp/setup", post(totp_setup))
        .route("/api/v1/auth/totp/confirm", post(totp_confirm))
        .route("/api/v1/auth/passkeys", get(passkey::list))
        .route(
            "/api/v1/auth/passkeys/register/start",
            post(passkey::register_start),
        )
        .route(
            "/api/v1/auth/passkeys/register/finish",
            post(passkey::register_finish),
        )
        .route(
            "/api/v1/auth/passkeys/{id}",
            axum::routing::delete(passkey::remove),
        )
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
    /// The password was right and the account wants a code; carries the pending token.
    SecondFactor(String),
    /// A second-factor code that does not match or was used already.
    WrongCode,
    /// The pending token is missing, forged or older than [`PENDING_SECS`].
    Expired,
    /// A passkey answer the server did not accept.
    Passkey,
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
            Self::WrongCode => (StatusCode::UNAUTHORIZED, "wrong or used code", None),
            Self::Passkey => (
                StatusCode::UNAUTHORIZED,
                "the passkey was not accepted",
                None,
            ),
            Self::Expired => (
                StatusCode::UNAUTHORIZED,
                "the sign-in expired; enter your password again",
                None,
            ),
            Self::SecondFactor(pending) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({
                        "error": "a code from your authenticator app is needed",
                        "second_factor": "totp",
                        "pending": pending,
                    })),
                )
                    .into_response();
            }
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
    /// The signed-in local account has two-factor sign-in (TOTP) on.
    totp: bool,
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
        totp: session.as_ref().is_some_and(|s| s.totp),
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
        totp: None,
        totp_epoch: 0,
    };
    let mut current = auth.admin.write().await;
    if current.is_some() || !auth.db.create_admin(&admin.username, &admin.hash).await? {
        return Err(Fail::Conflict);
    }
    *current = Some(admin.clone());
    drop(current);
    tracing::info!("admin account created");
    auth.learn_device(&headers, &extensions, &admin.username)
        .await;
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
    auth.blocked(ip)?;
    let at = Instant::now();
    let retry = auth
        .throttle
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .check(ip, at);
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
            .failure(ip, at);
        auth.record_failure(ip, &body.username, &settings).await;
        tracing::warn!(reason = "wrong username or password", "login rejected");
        return Err(Fail::WrongLogin);
    }
    let mut account = account.expect("checked above");
    let totp = account.totp.is_some();
    if !totp {
        auth.blocker.success(ip);
        auth.throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .success(ip);
    }
    // A C# admin password is rehashed on first sign-in, ending its other sessions.
    if account.role == Role::Admin && infinidysk_core::password::is_legacy(&account.hash) {
        account.hash = auth.hash(body.password).await?;
        auth.db.set_admin(&account.username, &account.hash).await?;
        *auth.admin.write().await = Some(account.clone());
        tracing::info!("admin password carried over from the C# install");
    }
    if let Some(secret) = &account.totp {
        // The password was right; the account still needs its code.
        let key = auth.session_key().await;
        let expiry = (now() + PENDING_SECS).to_string();
        let mac = sign_pending(&key, &expiry, &account, secret).finalize();
        let pending = format!(
            "{expiry}.{}.{}",
            URL_SAFE_NO_PAD.encode(&account.username),
            URL_SAFE_NO_PAD.encode(mac.into_bytes())
        );
        return Err(Fail::SecondFactor(pending));
    }
    auth.signed_in(
        &headers,
        &extensions,
        &account.username,
        account.role,
        "password",
    )
    .await;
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
    let settings = auth.settings().await;
    let secure = secure_cookie(&settings, &headers, &extensions);
    (
        StatusCode::NO_CONTENT,
        set_cookie(secure, &cookie_path(&settings), "", 0),
    )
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
    let (totp, totp_epoch) = (current.totp, current.totp_epoch);
    let username = body.username.unwrap_or(current.username);
    check(&username, &body.password)?;
    if !auth.verify(body.current_password, current.hash).await? {
        return Err(Fail::Bad("current password is wrong"));
    }
    let admin = Account {
        hash: auth.hash(body.password).await?,
        username,
        role: Role::Admin,
        totp,
        totp_epoch,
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
    /// Two-factor sign-in (TOTP) is on for this account.
    totp: bool,
    /// Passkeys registered for this account.
    passkeys: i64,
}

#[utoipa::path(get, path = "/api/v1/auth/users", tag = "auth",
    responses((status = 200, body = Vec<UserInfo>)))]
pub async fn list_users(State(auth): State<Arc<Auth>>) -> Result<Json<Vec<UserInfo>>, Fail> {
    let mut users = Vec::new();
    let passkeys: HashMap<String, i64> = auth.db.passkey_counts().await?.into_iter().collect();
    if let Some(admin) = auth.admin.read().await.clone() {
        users.push(UserInfo {
            totp: admin.totp.is_some(),
            passkeys: passkeys.get(&admin.username).copied().unwrap_or(0),
            username: admin.username,
            role: admin.role,
        });
    }
    users.extend(auth.users.read().await.iter().map(|u| UserInfo {
        username: u.username.clone(),
        role: u.role,
        totp: u.totp.is_some(),
        passkeys: passkeys.get(&u.username).copied().unwrap_or(0),
    }));
    Ok(Json(users))
}

#[derive(Deserialize, ToSchema)]
pub struct NewUser {
    username: String,
    /// At least 8 characters.
    password: String,
    /// `read_only` (the default) or `user`; the single admin account cannot be created.
    role: Option<Role>,
}

#[utoipa::path(post, path = "/api/v1/auth/users", tag = "auth", request_body = NewUser,
    responses(
        (status = 204, description = "Created"),
        (status = 400, body = ApiError),
        (status = 409, body = ApiError, description = "The username is taken"),
    ))]
pub async fn create_user(
    State(auth): State<Arc<Auth>>,
    Json(body): Json<NewUser>,
) -> Result<StatusCode, Fail> {
    check(&body.username, &body.password)?;
    let role = body.role.unwrap_or(Role::ReadOnly);
    if role == Role::Admin {
        return Err(Fail::Bad(
            "only read-only and user accounts can be added; the admin account changes through its password",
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
    tracing::info!(user = %body.username, role = role.as_str(), "account created");
    Ok(StatusCode::NO_CONTENT)
}

/// One blocked address, as the security page lists it.
#[derive(Serialize, ToSchema)]
pub struct IpBlockInfo {
    /// The client address; an IPv6 client is blocked per /64 and shown as `<network>/64`.
    address: String,
    /// Why it was blocked.
    reason: String,
    /// Failed sign-ins in the window that caused the block.
    failed_count: i64,
    /// Unix milliseconds when the block ends; `null` for a block that lasts until an admin
    /// lifts it.
    blocked_until: Option<i64>,
    /// Unix milliseconds when the block began.
    created_at: i64,
}

#[utoipa::path(get, path = "/api/v1/security/ip-blocks", tag = "auth",
    responses((status = 200, body = Vec<IpBlockInfo>, description = "Addresses blocked after repeated failed sign-ins, newest first")))]
pub async fn list_ip_blocks(State(auth): State<Arc<Auth>>) -> Result<Json<Vec<IpBlockInfo>>, Fail> {
    Ok(Json(
        auth.blocker
            .list()
            .await?
            .into_iter()
            .map(|row| IpBlockInfo {
                address: row.address,
                reason: row.reason,
                failed_count: row.failed_count,
                blocked_until: (row.blocked_until != 0).then_some(row.blocked_until),
                created_at: row.created_at,
            })
            .collect(),
    ))
}

#[utoipa::path(delete, path = "/api/v1/security/ip-blocks/{address}", tag = "auth",
    params(("address" = String, Path, description = "The address as listed; an IPv6 network may be written with or without `/64` (percent-encode the slash)")),
    responses(
        (status = 204, description = "Unblocked"),
        (status = 404, body = ApiError, description = "That address is not blocked"),
    ))]
pub async fn delete_ip_block(
    State(auth): State<Arc<Auth>>,
    axum::extract::Path(address): axum::extract::Path<String>,
) -> Result<StatusCode, Fail> {
    if !auth.blocker.unblock(&address).await? {
        return Err(Fail::NotFound("that address is not blocked"));
    }
    tracing::info!(address, "address unblocked by an admin");
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/api/v1/auth/users/{username}", tag = "auth",
    params(("username" = String, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, body = ApiError, description = "The admin account cannot be deleted"),
        (status = 404, body = ApiError),
    ))]
pub async fn delete_user(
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
    if let Err(error) = auth.db.forget_login_devices(&username).await {
        tracing::warn!(reason = %error, "could not forget a deleted account's devices");
    }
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
pub async fn reset_user_password(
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

#[derive(Deserialize, ToSchema)]
pub struct SecondFactor {
    /// The token the `401` of `POST /api/v1/auth/login` carried.
    pending: String,
    /// The 6-digit code from the authenticator app, or an unused recovery code.
    code: String,
}

/// Failed second-factor codes per account (lowercase username), with the same progressive
/// lockout the sign-in throttle applies per address.
#[derive(Default)]
struct CodeThrottle(HashMap<String, CodeFailures>);

#[derive(Default)]
struct CodeFailures {
    recent: VecDeque<Instant>,
    /// The end of the running lockout. Kept apart from `recent`, because a lockout (up to
    /// 15 minutes) outlives the window the failures are remembered for (10 minutes).
    locked_until: Option<Instant>,
}

impl CodeThrottle {
    fn check(&mut self, user: &str, now: Instant) -> Option<Duration> {
        let until = self.0.get(user)?.locked_until?;
        (now < until).then(|| until - now)
    }

    fn failure(&mut self, user: &str, now: Instant) {
        use infinidysk_core::throttle::{
            LOCKOUT_BASE, LOCKOUT_MAX, LOGIN_MAX_FAILURES, LOGIN_WINDOW, MAX_REMEMBERED_IPS,
        };
        if self.0.len() >= MAX_REMEMBERED_IPS && !self.0.contains_key(user) {
            // Accounts are few; this only bounds a flood of made-up names. A lockout that
            // is still running is kept.
            self.0
                .retain(|_, f| f.locked_until.is_some_and(|until| now < until));
        }
        let entry = self.0.entry(user.to_owned()).or_default();
        while entry
            .recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= LOGIN_WINDOW)
        {
            entry.recent.pop_front();
        }
        entry.recent.push_back(now);
        if entry.recent.len() >= LOGIN_MAX_FAILURES {
            let doublings =
                u32::try_from(entry.recent.len() - LOGIN_MAX_FAILURES).unwrap_or(u32::MAX);
            let lockout = LOCKOUT_BASE
                .saturating_mul(2u32.saturating_pow(doublings.min(16)))
                .min(LOCKOUT_MAX);
            entry.locked_until = entry.locked_until.max(Some(now + lockout));
        }
    }

    fn success(&mut self, user: &str) {
        self.0.remove(user);
    }
}

impl Auth {
    /// The gate every sign-in step passes first: password sign-in must be on, and the
    /// client address must not be locked out. The address, for counting what follows.
    async fn login_gate(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
    ) -> Result<IpAddr, Fail> {
        let settings = self.settings().await;
        if !settings.auth.password_login() {
            return Err(Fail::Forbidden(
                "password sign-in is turned off; sign in with SSO",
            ));
        }
        let ip = client_ip(headers, extensions, &settings);
        self.blocked(ip)?;
        let retry = self
            .throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .check(ip, Instant::now());
        if let Some(retry) = retry {
            tracing::warn!(%ip, retry_after = retry.as_secs(), "admin login throttled");
            return Err(Fail::TooMany(retry));
        }
        Ok(ip)
    }

    async fn login_failed(&self, ip: IpAddr, user: &str) {
        self.throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failure(ip, Instant::now());
        let settings = self.settings().await;
        self.record_failure(ip, user, &settings).await;
    }

    /// Refuses an address on the block list with `429` and its `Retry-After`, before any
    /// password is looked at.
    fn blocked(&self, ip: IpAddr) -> Result<(), Fail> {
        match self.blocker.check(ip) {
            Some(retry) => {
                tracing::debug!(%ip, retry_after = retry.as_secs(), "blocked address refused");
                Err(Fail::TooMany(retry))
            }
            None => Ok(()),
        }
    }

    /// Writes the line `fail2ban` and `CrowdSec` read for one failed web sign-in, then
    /// counts it towards a block. Never logs the password.
    async fn record_failure(&self, ip: IpAddr, user: &str, settings: &Settings) {
        if let Err(error) = infinidysk_db::ip_blocks::record_failure(
            &self.blocker,
            ip,
            user,
            "web",
            ip_block_policy(settings),
        )
        .await
        {
            tracing::warn!(reason = %error, "could not save an address block");
        }
    }

    fn login_ok(&self, ip: IpAddr) {
        self.blocker.success(ip);
        self.throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .success(ip);
    }

    /// The local account of a password session, for the two-factor self-service routes.
    async fn local_account(&self, headers: &HeaderMap) -> Result<Account, Fail> {
        let session = self.session(headers).await.ok_or(Fail::Unauthorized)?;
        if session.method != Method::Password {
            return Err(Fail::Bad(
                "two-factor sign-in is for local accounts; SSO accounts use their identity provider",
            ));
        }
        self.account(&session.user).await.ok_or(Fail::Unauthorized)
    }

    /// How long `user` must wait before another code, if they are locked out.
    fn code_lockout(&self, user: &str) -> Option<Duration> {
        self.codes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .check(&user.to_lowercase(), Instant::now())
    }

    fn code_failed(&self, user: &str) {
        self.codes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failure(&user.to_lowercase(), Instant::now());
    }

    fn code_accepted(&self, user: &str) {
        self.codes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .success(&user.to_lowercase());
    }

    /// Whether `code` is a valid second factor for `account`: a current code that was not
    /// used before, or a recovery code, which is spent by this call. Both are claimed with
    /// one conditional write, so a code cannot be used twice even by two racing requests.
    async fn second_factor_ok(&self, account: &Account, code: &str) -> Result<bool, Fail> {
        let Some(secret) = account.totp.as_deref().and_then(totp::unbase32) else {
            return Ok(false);
        };
        if totp::looks_like_recovery(code) {
            let hash = totp::hash_recovery(code);
            let have = self.db.totp_recovery(&account.username).await?;
            let Some(at) = have
                .iter()
                .position(|h| same(h.as_bytes(), hash.as_bytes()))
            else {
                return Ok(false);
            };
            let mut left = have.clone();
            left.remove(at);
            return Ok(self
                .db
                .totp_spend_recovery(&account.username, &have, &left)
                .await?);
        }
        let Some(step) = totp::matching_step(&secret, code, now()) else {
            return Ok(false);
        };
        let step = i64::try_from(step).map_err(|_| Fail::Internal)?;
        Ok(self.db.totp_use_step(&account.username, step).await?)
    }

    /// Checks `code` against the pending enrollment secret. Not recorded as used: the
    /// confirmation stores the step itself.
    fn enrollment_step(secret: &str, code: &str) -> Option<i64> {
        let secret = totp::unbase32(secret)?;
        i64::try_from(totp::matching_step(&secret, code, now())?).ok()
    }
}

/// Completes a sign-in that answered `401` with `second_factor`.
#[utoipa::path(post, path = "/api/v1/auth/login/totp", tag = "auth", security(()), request_body = SecondFactor,
    responses(
        (status = 204, description = "Signed in; sets the session cookie"),
        (status = 401, body = ApiError, description = "Wrong or used code, or the pending token ran out"),
        (status = 429, body = ApiError, description = "Too many failed attempts"),
    ))]
pub async fn login_totp(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<SecondFactor>,
) -> Result<Response, Fail> {
    let settings = auth.settings().await;
    if !settings.auth.password_login() {
        return Err(Fail::Forbidden(
            "password sign-in is turned off; sign in with SSO",
        ));
    }
    let ip = client_ip(&headers, &extensions, &settings);
    auth.blocked(ip)?;
    let now_i = Instant::now();
    let retry = auth
        .throttle
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .check(ip, now_i);
    if let Some(retry) = retry {
        tracing::warn!(%ip, retry_after = retry.as_secs(), "admin login throttled");
        return Err(Fail::TooMany(retry));
    }
    let account = auth.pending_account(&body.pending).await?;
    if let Some(retry) = auth.code_lockout(&account.username) {
        tracing::warn!(user = %account.username, retry_after = retry.as_secs(), "second factor throttled");
        return Err(Fail::TooMany(retry));
    }
    if !auth.second_factor_ok(&account, &body.code).await? {
        auth.throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failure(ip, now_i);
        auth.record_failure(ip, &account.username, &settings).await;
        auth.code_failed(&account.username);
        tracing::warn!(reason = "wrong or used code", "login rejected");
        return Err(Fail::WrongCode);
    }
    auth.throttle
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .success(ip);
    auth.blocker.success(ip);
    auth.code_accepted(&account.username);
    auth.signed_in(
        &headers,
        &extensions,
        &account.username,
        account.role,
        "password and code",
    )
    .await;
    Ok((
        StatusCode::NO_CONTENT,
        auth.issue(&headers, &extensions, &account).await,
    )
        .into_response())
}

impl Auth {
    /// The account a valid, unexpired pending token stands for.
    async fn pending_account(&self, pending: &str) -> Result<Account, Fail> {
        let mut parts = pending.split('.');
        let (Some(expiry), Some(user), Some(mac), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Fail::Expired);
        };
        if expiry.parse::<u64>().map_or(true, |e| e <= now()) {
            return Err(Fail::Expired);
        }
        let user = URL_SAFE_NO_PAD
            .decode(user)
            .ok()
            .and_then(|u| String::from_utf8(u).ok())
            .ok_or(Fail::Expired)?;
        let mac = URL_SAFE_NO_PAD.decode(mac).map_err(|_| Fail::Expired)?;
        let account = self.account(&user).await.ok_or(Fail::Expired)?;
        let secret = account.totp.clone().ok_or(Fail::Expired)?;
        let key = self.session_key().await;
        sign_pending(&key, expiry, &account, &secret)
            .verify_slice(&mac)
            .map_err(|_| Fail::Expired)?;
        Ok(account)
    }
}

#[derive(Serialize, ToSchema)]
pub struct TotpStatus {
    /// Sign-in asks this account for a code.
    enabled: bool,
    /// Unused recovery codes left.
    recovery_codes_left: usize,
}

/// Randomness is not available: nothing safe can be made, so the request fails.
fn rng_failed(error: getrandom::Error) -> Fail {
    tracing::warn!(reason = %error, "the operating system gave no randomness for two-factor setup");
    Fail::Internal
}

/// Whether the signed-in local account has two-factor sign-in on.
#[utoipa::path(get, path = "/api/v1/auth/totp", tag = "auth",
    responses((status = 200, body = TotpStatus), (status = 400, body = ApiError)))]
pub async fn totp_status(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
) -> Result<Json<TotpStatus>, Fail> {
    let account = auth.local_account(&headers).await?;
    Ok(Json(TotpStatus {
        enabled: account.totp.is_some(),
        recovery_codes_left: auth.db.totp_recovery(&account.username).await?.len(),
    }))
}

#[derive(Serialize, ToSchema)]
pub struct TotpSetup {
    /// The secret in base32, for typing into an authenticator app.
    secret: String,
    /// The `otpauth://` link the UI draws as a QR code.
    uri: String,
}

/// Starts enrollment: a new secret that does nothing until `confirm` gets a code from it.
/// Calling it again replaces an unconfirmed secret.
#[utoipa::path(post, path = "/api/v1/auth/totp/setup", tag = "auth",
    responses(
        (status = 200, body = TotpSetup),
        (status = 400, body = ApiError, description = "Two-factor is already on, or the account is an SSO one"),
    ))]
pub async fn totp_setup(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
) -> Result<Json<TotpSetup>, Fail> {
    let account = auth.local_account(&headers).await?;
    if account.totp.is_some() {
        return Err(Fail::Bad(
            "two-factor sign-in is already on; turn it off first",
        ));
    }
    let secret = totp::base32(&totp::new_secret().map_err(rng_failed)?);
    if !auth.db.totp_start(&account.username, &secret).await? {
        return Err(Fail::Bad(
            "two-factor sign-in is already on; turn it off first",
        ));
    }
    let uri = totp::otpauth_uri(TOTP_ISSUER, &account.username, &secret);
    Ok(Json(TotpSetup { secret, uri }))
}

#[derive(Deserialize, ToSchema)]
pub struct TotpCode {
    /// The 6-digit code from the authenticator app.
    code: String,
}

#[derive(Serialize, ToSchema)]
pub struct TotpEnabled {
    /// One-time recovery codes. They are shown only this once.
    recovery_codes: Vec<String>,
}

/// Turns two-factor on once the code from the app matches. The account's other sessions
/// end; this one gets a fresh cookie.
#[utoipa::path(post, path = "/api/v1/auth/totp/confirm", tag = "auth", request_body = TotpCode,
    responses(
        (status = 200, body = TotpEnabled, description = "On; sets a fresh session cookie"),
        (status = 400, body = ApiError, description = "No enrollment is open"),
        (status = 401, body = ApiError, description = "Wrong code"),
        (status = 429, body = ApiError, description = "Too many failed attempts"),
    ))]
pub async fn totp_confirm(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<TotpCode>,
) -> Result<Response, Fail> {
    let account = auth.local_account(&headers).await?;
    let Some(secret) = auth.db.totp_pending(&account.username).await? else {
        return Err(Fail::Bad("start the setup first"));
    };
    if let Some(retry) = auth.code_lockout(&account.username) {
        return Err(Fail::TooMany(retry));
    }
    let Some(step) = Auth::enrollment_step(&secret, &body.code) else {
        auth.code_failed(&account.username);
        return Err(Fail::WrongCode);
    };
    auth.code_accepted(&account.username);
    let codes = totp::new_recovery_codes().map_err(rng_failed)?;
    let hashes: Vec<String> = codes.iter().map(|c| totp::hash_recovery(c)).collect();
    if !auth
        .db
        .totp_enable(&account.username, &secret, &hashes, step)
        .await?
    {
        return Err(Fail::Bad("start the setup first"));
    }
    auth.reload_totp().await?;
    tracing::info!(user = %account.username, "two-factor sign-in turned on; other sessions end");
    let account = auth
        .account(&account.username)
        .await
        .ok_or(Fail::Internal)?;
    Ok((
        StatusCode::OK,
        auth.issue(&headers, &extensions, &account).await,
        Json(TotpEnabled {
            recovery_codes: codes,
        }),
    )
        .into_response())
}

#[derive(Deserialize, ToSchema)]
pub struct TotpOff {
    /// The account's password.
    password: String,
    /// A current code, or an unused recovery code.
    code: String,
}

/// Turns two-factor off for the signed-in account. Needs the password and a code. The
/// account's other sessions end; this one gets a fresh cookie.
#[utoipa::path(delete, path = "/api/v1/auth/totp", tag = "auth", request_body = TotpOff,
    responses(
        (status = 204, description = "Off; sets a fresh session cookie"),
        (status = 401, body = ApiError, description = "Wrong password or code"),
        (status = 429, body = ApiError, description = "Too many failed attempts"),
    ))]
pub async fn totp_disable(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<TotpOff>,
) -> Result<Response, Fail> {
    let account = auth.local_account(&headers).await?;
    if account.totp.is_none() {
        return Err(Fail::Bad("two-factor sign-in is not on"));
    }
    if let Some(retry) = auth.code_lockout(&account.username) {
        return Err(Fail::TooMany(retry));
    }
    if !auth.verify(body.password, account.hash.clone()).await?
        || !auth.second_factor_ok(&account, &body.code).await?
    {
        auth.code_failed(&account.username);
        return Err(Fail::WrongCode);
    }
    auth.code_accepted(&account.username);
    auth.db.totp_clear(&account.username).await?;
    auth.reload_totp().await?;
    tracing::info!(user = %account.username, "two-factor sign-in turned off; other sessions end");
    let account = auth
        .account(&account.username)
        .await
        .ok_or(Fail::Internal)?;
    Ok((
        StatusCode::NO_CONTENT,
        auth.issue(&headers, &extensions, &account).await,
    )
        .into_response())
}

/// Removes two-factor and every passkey from any account, for someone who lost their device
/// and their recovery codes. The account's sessions end. An admin who is locked out can call this
/// with the admin API key or from the local network.
#[utoipa::path(delete, path = "/api/v1/auth/users/{username}/totp", tag = "auth",
    params(("username" = String, Path)),
    responses(
        (status = 204, description = "Two-factor removed; the account's sessions end"),
        (status = 404, body = ApiError, description = "No such account, or it has neither two-factor nor a passkey"),
    ))]
pub async fn reset_user_totp(
    State(auth): State<Arc<Auth>>,
    axum::extract::Path(username): axum::extract::Path<String>,
) -> Result<StatusCode, Fail> {
    let account = auth
        .account(&username)
        .await
        .ok_or(Fail::NotFound("no such account"))?;
    let had_totp = auth.db.totp_clear(&account.username).await?;
    let passkeys = auth.db.clear_passkeys(&account.username).await?;
    if !had_totp && passkeys == 0 {
        return Err(Fail::NotFound(
            "that account has no authenticator app or passkey",
        ));
    }
    auth.reload_totp().await?;
    tracing::info!(user = %account.username, passkeys, "two-factor sign-in and passkeys reset by an admin; its sessions end");
    Ok(StatusCode::NO_CONTENT)
}

fn sign(key: &str, expiry: &str, account: &Account) -> Hmac<Sha256> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    for part in [expiry, "\0", &account.hash, "\0", &account.username] {
        mac.update(part.as_bytes());
    }
    // Only once two-factor was ever used, so sessions of accounts that never had it stay
    // valid. The epoch keeps a session from before an enrollment dead after a reset.
    if account.totp_epoch > 0 || account.totp.is_some() {
        mac.update(b"\0totp\0");
        mac.update(account.totp_epoch.to_string().as_bytes());
        mac.update(b"\0");
        mac.update(account.totp.as_deref().unwrap_or_default().as_bytes());
    }
    mac
}

/// Signs the pending token of a password sign-in that waits for its second factor.
fn sign_pending(key: &str, expiry: &str, account: &Account, secret: &str) -> Hmac<Sha256> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    for part in [
        "totp-pending",
        "\0",
        expiry,
        "\0",
        &account.hash,
        "\0",
        &account.username,
        "\0",
        secret,
    ] {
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
    let role = role.as_str();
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
        "\0",
        &oidc.user_role,
    ] {
        mac.update(part.as_bytes());
    }
    URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..16])
}

/// The `Set-Cookie` value for a session `user` with `role`, started through SSO under the
/// settings fingerprint `proven`.
pub fn sso_session(
    secure: bool,
    path: &str,
    auth: &config::Auth,
    user: &str,
    role: Role,
    proven: &str,
) -> String {
    let key = &auth.session_key.0;
    let expiry = (now() + SESSION_SECS).to_string();
    let user = URL_SAFE_NO_PAD.encode(user);
    let role_str = role.as_str();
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
    cookie_header(secure, path, COOKIE, &token, SESSION_SECS, "Strict")
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(name)?.strip_prefix('='))
}

fn set_cookie(
    secure: bool,
    path: &str,
    value: &str,
    max_age: u64,
) -> [(header::HeaderName, String); 1] {
    [(
        header::SET_COOKIE,
        cookie_header(secure, path, COOKIE, value, max_age, "Strict"),
    )]
}

/// The `Path` of this app's cookies: the URL base, so another app on the same domain never
/// receives the session cookie; `/` at the root.
#[must_use]
pub fn cookie_path(settings: &Settings) -> String {
    format!("{}/", settings.network.base_path())
}

/// A `Set-Cookie` value; `Secure` when the app is reached over HTTPS (see [`secure_cookie`]).
pub fn cookie_header(
    secure: bool,
    path: &str,
    name: &str,
    value: &str,
    max_age: u64,
    same_site: &str,
) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite={same_site}{secure}"
    )
}

/// The `User-Agent` of a request; empty when it sends none or sends bytes that are not text.
fn user_agent(headers: &HeaderMap) -> &str {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// The text of a new-device alert: who, from where and with what, never a credential. The
/// `User-Agent` is client-supplied, so control characters are dropped and it is cut short.
fn alert_text(username: &str, what: &str, method: &str, ip: IpAddr, agent: &str) -> String {
    let shown: String = agent
        .chars()
        .filter(|c| !c.is_control())
        .take(ALERT_UA_CHARS)
        .collect();
    let cut = if agent.chars().filter(|c| !c.is_control()).count() > ALERT_UA_CHARS {
        "…"
    } else {
        ""
    };
    let browser = if shown.is_empty() {
        "no User-Agent".to_owned()
    } else {
        format!("{shown}{cut}")
    };
    let user: String = username.chars().filter(|c| !c.is_control()).collect();
    format!("{user} signed in from a new {what} ({method}): {ip}, {browser}.")
}

/// The configured reverse proxies, parsed.
/// `auth.ip_block` as the block list reads it.
pub fn ip_block_policy(settings: &Settings) -> IpBlockPolicy {
    let block = &settings.auth.ip_block;
    IpBlockPolicy {
        enabled: block.enabled,
        threshold: block.threshold as usize,
        window: Duration::from_mins(u64::from(block.window_minutes)),
        duration: (block.duration_minutes > 0)
            .then(|| Duration::from_mins(u64::from(block.duration_minutes))),
    }
}

fn trusted_proxies(settings: &Settings) -> Vec<infinidysk_core::proxy::IpNet> {
    settings
        .network
        .trusted_proxies
        .iter()
        .filter_map(|p| infinidysk_core::proxy::parse_proxy(p))
        .collect()
}

/// The peer address of the connection, when the server provides it.
fn peer(extensions: &Extensions) -> Option<IpAddr> {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip())
}

/// The client's address: the peer, or what a trusted proxy forwarded for it. Falls back to
/// the unspecified address when the peer is unknown, so those clients are throttled as one.
fn client_ip(headers: &HeaderMap, extensions: &Extensions, settings: &Settings) -> IpAddr {
    let trusted = trusted_proxies(settings);
    peer(extensions).map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |p| {
        infinidysk_core::proxy::client_ip(headers, p, &trusted).unwrap_or(p)
    })
}

/// A request extension the HTTPS listener sets on every request it serves: the connection
/// itself is TLS, so cookies need `Secure` whatever the headers or settings say.
#[derive(Clone, Copy, Debug)]
pub struct SecureTransport;

/// Whether cookies need `Secure`: the connection is TLS (see [`SecureTransport`]),
/// `network.public_url` is https, or a trusted proxy's `X-Forwarded-Proto` says so. The
/// header from any other peer is not trusted.
pub fn secure_cookie(settings: &Settings, headers: &HeaderMap, extensions: &Extensions) -> bool {
    https_request(settings, headers, extensions)
        || settings
            .network
            .public_url
            .trim()
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
}

/// Whether this request itself came in over TLS: the HTTPS listener's connection, or a
/// trusted proxy's `X-Forwarded-Proto: https`. Unlike [`secure_cookie`] it ignores
/// `network.public_url`, so a plain-HTTP request to the app's own port is never one.
pub fn https_request(settings: &Settings, headers: &HeaderMap, extensions: &Extensions) -> bool {
    if extensions.get::<SecureTransport>().is_some() {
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

/// The ranges `auth.local_networks` pins the local-network bypass to, parsed; `None` when
/// none is configured. An entry that does not parse (a hand-edited file or an environment
/// override skips `validate`) is dropped, so a typo narrows the bypass and never widens it.
fn local_networks(settings: &Settings) -> Option<Vec<infinidysk_core::proxy::IpNet>> {
    let configured = &settings.auth.local_networks;
    (!configured.is_empty()).then(|| {
        configured
            .iter()
            .filter_map(|n| infinidysk_core::proxy::parse_proxy(n))
            .collect()
    })
}

/// Whether `ip` skips sign-in under `auth.mode = local`. With ranges pinned, only those count,
/// and a pinned list that parses to nothing lets nobody in; without a list, every loopback,
/// private and link-local address does.
fn local(ip: IpAddr, pinned: Option<&[infinidysk_core::proxy::IpNet]>) -> bool {
    if let Some(pinned) = pinned {
        return pinned.iter().any(|net| net.contains(&ip));
    }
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

    #[test]
    fn failed_codes_lock_an_account_after_five_and_clear_on_success() {
        let mut throttle = CodeThrottle::default();
        let start = Instant::now();
        for _ in 0..4 {
            throttle.failure("ann", start);
        }
        assert_eq!(
            throttle.check("ann", start),
            None,
            "four failures are allowed"
        );
        throttle.failure("ann", start);
        let wait = throttle
            .check("ann", start)
            .expect("the fifth failure locks");
        assert_eq!(wait, Duration::from_secs(60));
        assert_eq!(
            throttle.check("bob", start),
            None,
            "other accounts are unaffected"
        );
        // Nine quick failures lock for the full 15 minutes, past the 10-minute window.
        let mut long = CodeThrottle::default();
        for _ in 0..9 {
            long.failure("cy", start);
        }
        assert_eq!(long.check("cy", start), Some(Duration::from_mins(15)));
        assert!(long.check("cy", start + Duration::from_mins(11)).is_some());
        assert_eq!(long.check("cy", start + Duration::from_mins(16)), None);
        // The lockout ends, and the window forgets old failures.
        assert_eq!(throttle.check("ann", start + Duration::from_secs(61)), None);
        throttle.success("ann");
        assert_eq!(throttle.check("ann", start), None);
    }

    #[test]
    fn a_session_signature_changes_with_the_totp_secret() {
        let account = |totp: Option<&str>| Account {
            username: "ann".to_owned(),
            hash: "hash".to_owned(),
            role: Role::Admin,
            totp: totp.map(str::to_owned),
            totp_epoch: i64::from(totp.is_some()),
        };
        let mac = |a: &Account| sign("key", "100", a).finalize().into_bytes();
        // Without two-factor the signature is what it was before, so old sessions live on.
        let plain = mac(&account(None));
        let mut legacy = Hmac::<Sha256>::new_from_slice(b"key").unwrap();
        legacy.update(b"100\0hash\0ann");
        assert_eq!(plain, legacy.finalize().into_bytes());
        // After a reset the secret is gone but the epoch is not, so a cookie signed before the
        // enrollment stays dead.
        let reset = Account {
            totp_epoch: 2,
            ..account(None)
        };
        assert_ne!(plain, mac(&reset));
        // Turning it on, or resetting to a new secret, ends the old sessions.
        assert_ne!(plain, mac(&account(Some("AAAA"))));
        assert_ne!(mac(&account(Some("AAAA"))), mac(&account(Some("BBBB"))));
    }

    #[test]
    fn roles_may_call_only_their_routes() {
        use Role::{Admin, ReadOnly, User};
        let id = "0b0f2f0e-7c1e-4a35-9a7a-2f6f3a8a7c11";
        // (method, path, admin, user, read-only)
        let table = [
            ("GET", "/api/v1/queue", true, true, true),
            ("GET", "/api/v1/settings", true, true, true),
            (
                "GET",
                "/api/v1/settings/keys/auth.api_key",
                true,
                false,
                false,
            ),
            ("PUT", "/api/v1/settings", true, false, false),
            ("PATCH", "/api/v1/settings", true, false, false),
            (
                "POST",
                "/api/v1/settings/recommendations/ignore",
                true,
                false,
                false,
            ),
            ("POST", "/api/v1/providers/check", true, false, false),
            (
                "POST",
                "/api/v1/arr/0b0f2f0e-7c1e-4a35-9a7a-2f6f3a8a7c11/download-client",
                true,
                false,
                false,
            ),
            ("POST", "/api/v1/indexers/test", true, false, false),
            ("POST", "/api/v1/providers/x/speed-test", true, false, false),
            ("POST", "/api/v1/auth/users", true, false, false),
            ("PUT", "/api/v1/auth/users/someone", true, false, false),
            ("DELETE", "/api/v1/auth/users/someone", true, false, false),
            ("POST", "/api/v1/backups/x/restore", true, false, false),
            ("POST", "/api/v1/maintenance/x/run", true, false, false),
            ("POST", "/api/v1/restart", true, false, false),
            ("POST", "/api/v1/health/scan", true, false, false),
            ("DELETE", "/api/v1/history/x", true, false, false),
            ("PUT", "/api/v1/queue/paused", true, false, false),
            ("POST", "/api/v1/queue", true, true, false),
            ("POST", "/api/v1/queue/from-url", true, true, false),
            ("POST", "/api/v1/queue/actions", true, true, false),
            ("POST", "/api/v1/history/remove", true, false, false),
            ("PUT", "/api/v1/queue/x/paused", true, true, false),
            ("DELETE", "/api/v1/queue/x", true, true, false),
            ("POST", "/api/v1/nzb/inspect", true, true, false),
            ("POST", "/api/v1/history/x/retry", true, true, false),
            ("POST", "/api/v1/health/action-needed", true, true, false),
            ("DELETE", "/api/v1/files/x", true, false, false),
            ("POST", "/api/v1/links", true, false, false),
        ];
        for (method, path, admin, user, read_only) in table {
            assert_eq!(
                permitted(Admin, method, path),
                admin,
                "admin {method} {path}"
            );
            assert_eq!(permitted(User, method, path), user, "user {method} {path}");
            assert_eq!(
                permitted(ReadOnly, method, path),
                read_only,
                "read-only {method} {path}"
            );
        }
        for (method, tail) in [
            ("POST", "check"),
            ("POST", "repair"),
            ("POST", "par2"),
            ("DELETE", "par2"),
            ("POST", "verify"),
            ("POST", "pin"),
            ("DELETE", "pin"),
            ("POST", "pin-folder"),
            ("DELETE", "pin-folder"),
        ] {
            let path = format!("/api/v1/files/{id}/{tail}");
            assert!(permitted(User, method, &path), "user {method} {path}");
            assert!(
                !permitted(ReadOnly, method, &path),
                "read-only {method} {path}"
            );
        }
        // The prefix match is by whole segment: a longer name or a deeper path is not listed.
        for path in [
            "/api/v1/queue/x/y/paused",
            "/api/v1/queueing",
            "/api/v1/files//check",
            "/api/v1/files/x/analyze",
        ] {
            assert!(
                !permitted(User, "POST", path) && !permitted(User, "PUT", path),
                "{path}"
            );
        }
    }

    #[test]
    fn local_defaults_to_every_private_address_and_pins_to_the_chosen_ranges() {
        let ip = |s: &str| s.parse::<IpAddr>().expect("literal address");
        // A Docker bridge peer is private, so unpinned it skips sign-in (#732).
        for a in [
            "127.0.0.1",
            "10.0.0.5",
            "172.18.0.7",
            "169.254.1.1",
            "::1",
            "fd00::1",
        ] {
            assert!(local(ip(a), None), "{a}");
        }
        assert!(!local(ip("8.8.8.8"), None));
        let unset = Settings::default();
        assert!(local_networks(&unset).is_none());
        let pinned = local_networks(&Settings {
            auth: infinidysk_config::Auth {
                local_networks: vec!["192.168.1.0/24".into(), "::1".into()],
                ..Default::default()
            },
            ..Settings::default()
        })
        .expect("configured");
        let pinned = Some(pinned.as_slice());
        assert!(local(ip("192.168.1.9"), pinned));
        assert!(local(ip("::1"), pinned));
        assert!(!local(ip("172.18.0.7"), pinned), "the Docker bridge is out");
        assert!(!local(ip("127.0.0.1"), pinned), "pinned means only these");
        // A list that parses to nothing (a typo that skipped validation) denies, not allows.
        let typo = local_networks(&Settings {
            auth: infinidysk_config::Auth {
                local_networks: vec!["192.168.1.0/33".into()],
                ..Default::default()
            },
            ..Settings::default()
        })
        .expect("configured");
        assert_eq!(typo, []);
        assert!(!local(ip("192.168.1.9"), Some(typo.as_slice())));
        assert!(!local(ip("127.0.0.1"), Some(typo.as_slice())));
    }

    #[test]
    fn a_tls_connection_makes_cookies_secure_without_any_header_or_setting() {
        let (settings, headers) = (Settings::default(), HeaderMap::new());
        let mut ext = Extensions::new();
        assert!(!secure_cookie(&settings, &headers, &ext));
        ext.insert(SecureTransport);
        assert!(secure_cookie(&settings, &headers, &ext));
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
        assert!(cookie_header(true, "/", "c", "v", 1, "Strict").contains("; Secure"));
        assert!(!cookie_header(false, "/", "c", "v", 1, "Strict").contains("Secure"));
    }

    #[test]
    fn cookies_are_scoped_to_the_url_base() {
        let mut settings = Settings::default();
        assert_eq!(cookie_path(&settings), "/");
        settings.network.url_base = "/neodysk/".to_owned();
        let path = cookie_path(&settings);
        assert_eq!(path, "/neodysk/");
        assert!(cookie_header(false, &path, "c", "v", 1, "Strict").contains("; Path=/neodysk/;"));
    }

    fn test_password() -> String {
        format!("placeholder-{}", uuid::Uuid::new_v4().simple())
    }

    #[test]
    fn reset_password_requires_matching_valid_input() {
        let short = "é".repeat(MIN_PASSWORD - 1);
        assert!(reset_password_hash(&short, &short).is_err());
        let password = test_password();
        assert!(reset_password_hash(&password, &format!("{password} ")).is_err());
    }

    #[tokio::test]
    async fn reset_password_preserves_the_account_and_ends_password_sessions() {
        let old = test_password();
        let new = format!(" {old} ");
        let dir = std::env::temp_dir().join(format!("infinidysk-auth-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temporary config folder");
        let url = format!("sqlite:{}", dir.join("infinidysk.sqlite").display());
        let load = async |db: &Db| {
            // Keep the cookie signing key fixed across the restart.
            let env = [(
                "INFINIDYSK__AUTH__SESSION_KEY".to_owned(),
                "placeholder-session-key".to_owned(),
            )];
            let store = ConfigStore::load(db.clone(), env)
                .await
                .expect("load settings");
            Arc::new(
                Auth::load(db.clone(), Arc::new(RwLock::new(store)))
                    .await
                    .expect("load admin"),
            )
        };
        let credentials = |password: &str| {
            Json(Login {
                username: "Admin".to_owned(),
                password: password.to_owned(),
            })
        };

        let db = Db::connect(&url).await.expect("create database");
        let before = load(&db).await;
        let Ok(reply) = setup(
            State(Arc::clone(&before)),
            HeaderMap::new(),
            Extensions::new(),
            credentials(&old),
        )
        .await
        else {
            panic!("setup must succeed");
        };
        let cookie = reply.headers()[header::SET_COOKIE]
            .to_str()
            .expect("text cookie")
            .split_once(';')
            .expect("cookie attributes")
            .0;
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().expect("request cookie"));
        assert!(before.session(&headers).await.is_some());
        drop(before);
        db.close().await;

        let hash = reset_password_hash(&new, &new).expect("matching entries");
        assert!(
            infinidysk_db::reset_admin_password(&url, &hash)
                .await
                .expect("reset")
        );

        let db = Db::connect(&url).await.expect("reopen");
        let after = load(&db).await;
        let Json(state) = status(State(Arc::clone(&after)), headers, Extensions::new()).await;
        assert!(state.account && !state.setup_required && state.user.is_none());
        let (username, stored) = db.admin().await.expect("read").expect("existing admin");
        assert_eq!(username, "Admin");
        assert_eq!(stored, hash);
        let try_login = async |password: &str| {
            login(
                State(Arc::clone(&after)),
                HeaderMap::new(),
                Extensions::new(),
                credentials(password),
            )
            .await
        };
        assert!(matches!(try_login(&old).await, Err(Fail::WrongLogin)));
        let Ok(reply) = try_login(&new).await else {
            panic!("new password must sign in");
        };
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
        assert!(reply.headers().contains_key(header::SET_COOKIE));
        drop(after);
        db.close().await;
        std::fs::remove_dir_all(dir).expect("remove temporary folder");
    }
}
