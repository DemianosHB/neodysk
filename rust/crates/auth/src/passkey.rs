//! Passkeys (WebAuthn) for local accounts (#823). A passkey with user verification is two
//! factors in one (the device and a PIN or biometric), so signing in with one replaces the
//! password and the TOTP code. The password stays: it is how a passkey is added, and the way
//! in on a browser without passkeys.
//!
//! The relying party is the host of `network.public_url`, or the origin the browser reports
//! when no public URL is set. A passkey is bound to that host name: sign in under another
//! name and the browser offers none.
//!
//! A ceremony (the challenge a browser signs) lives in memory for five minutes and is used
//! once. Credentials hold a public key and a counter, never a secret.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Extensions, HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use infinidysk_db::PasskeyRow;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use url::Url;
use utoipa::ToSchema;
use uuid::Uuid;
use webauthn_rs::prelude::{
    Passkey, PasskeyAuthentication, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential,
};
use webauthn_rs::{Webauthn, WebauthnBuilder};

use super::{Account, ApiError, Auth, Fail};

/// How long a challenge may wait for the browser's answer.
const CEREMONY_SECS: u64 = 5 * 60;
/// Challenges kept at once; past this the oldest go, so a flood cannot grow the map.
const MAX_CEREMONIES: usize = 256;
/// Passkeys one account may hold.
const MAX_PASSKEYS: usize = 10;
const MAX_LABEL: usize = 64;

enum Step {
    Register {
        username: String,
        label: String,
        state: PasskeyRegistration,
    },
    Login {
        username: String,
        state: PasskeyAuthentication,
    },
}

/// Challenges waiting for an answer, by random id.
#[derive(Default)]
pub struct Ceremonies(Mutex<HashMap<String, (Instant, Step)>>);

impl Ceremonies {
    fn insert(&self, step: Step) -> String {
        let id = Uuid::new_v4().simple().to_string();
        let at = Instant::now();
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, (since, _)| at.duration_since(*since) < Duration::from_secs(CEREMONY_SECS));
        if map.len() >= MAX_CEREMONIES
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (since, _))| *since)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(id.clone(), (at, step));
        id
    }

    /// The challenge for `id`, removed: an answer works once.
    fn take(&self, id: &str) -> Option<Step> {
        let (since, step) = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)?;
        (since.elapsed() < Duration::from_secs(CEREMONY_SECS)).then_some(step)
    }
}

/// The base64url id of a credential, as stored.
fn credential_id(passkey: &Passkey) -> String {
    URL_SAFE_NO_PAD.encode(passkey.cred_id())
}

/// A stable WebAuthn user handle for an account. A second registration from the same
/// authenticator with the same handle replaces the first, so it must not be random.
fn user_handle(username: &str) -> Uuid {
    let digest = Sha256::digest(format!("neodysk-passkey\0{}", username.to_lowercase()));
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

/// The origin passkeys are bound to: the public URL, else the browser's own origin.
fn origin(settings: &super::Settings, headers: &HeaderMap) -> Option<Url> {
    let public = settings.network.public_url.trim();
    let raw = if public.is_empty() {
        // A page's own GET carries no `Origin`, only a `Referer`; it is good enough to show
        // the host a passkey would be bound to. The ceremonies (POST) always carry `Origin`.
        headers
            .get(header::ORIGIN)
            .or_else(|| headers.get(header::REFERER))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)?
    } else {
        public.to_owned()
    };
    let mut url = Url::parse(&raw).ok()?;
    // Only the origin counts; a URL base or a trailing path is not part of it.
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

/// The relying-party host of `origin`, when passkeys can work there. Browsers refuse IP
/// addresses as a relying party, and need a secure context (HTTPS, or localhost).
fn rp_id(origin: &Url) -> Option<String> {
    let secure = origin.scheme() == "https"
        || origin
            .host_str()
            .is_some_and(|h| h == "localhost" || h.ends_with(".localhost"));
    match origin.host() {
        Some(url::Host::Domain(domain)) if secure => Some(domain.to_owned()),
        _ => None,
    }
}

async fn webauthn(auth: &Auth, headers: &HeaderMap) -> Result<Webauthn, Fail> {
    let settings = auth.settings().await;
    let origin = origin(&settings, headers).ok_or(Fail::Bad(
        "passkeys need a public URL, or a browser that reports its address",
    ))?;
    let id = rp_id(&origin).ok_or(Fail::Bad(
        "passkeys need a host name over HTTPS (or localhost), not an IP address or plain HTTP",
    ))?;
    WebauthnBuilder::new(&id, &origin)
        .map(|builder| builder.rp_name("neodysk"))
        .and_then(WebauthnBuilder::build)
        .map_err(|error| {
            tracing::warn!(reason = %error, "the passkey relying party is not valid");
            Fail::Bad("this address cannot be used for passkeys")
        })
}

fn stored(rows: &[PasskeyRow]) -> Vec<Passkey> {
    rows.iter()
        .filter_map(|row| match serde_json::from_str(&row.credential) {
            Ok(passkey) => Some(passkey),
            Err(error) => {
                tracing::warn!(id = %row.id, reason = %error, "a stored passkey cannot be read");
                None
            }
        })
        .collect()
}

#[derive(Serialize, ToSchema)]
pub struct PasskeyInfo {
    /// The credential id; what `DELETE /api/v1/auth/passkeys/{id}` takes.
    id: String,
    label: String,
    /// Unix milliseconds.
    created_at: i64,
    last_used_at: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct PasskeyList {
    /// The host passkeys are bound to; `null` when none can be used on this address.
    rp_id: Option<String>,
    passkeys: Vec<PasskeyInfo>,
}

/// The signed-in local account's passkeys.
#[utoipa::path(get, path = "/api/v1/auth/passkeys", tag = "auth",
    responses((status = 200, body = PasskeyList), (status = 400, body = ApiError)))]
pub async fn list(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
) -> Result<Json<PasskeyList>, Fail> {
    let account = auth.local_account(&headers).await?;
    let settings = auth.settings().await;
    let rp_id = origin(&settings, &headers).and_then(|o| rp_id(&o));
    let passkeys = auth
        .db
        .passkeys(&account.username)
        .await?
        .into_iter()
        .map(|row| PasskeyInfo {
            id: row.id,
            label: row.label,
            created_at: row.created_at,
            last_used_at: row.last_used_at,
        })
        .collect();
    Ok(Json(PasskeyList { rp_id, passkeys }))
}

#[derive(Deserialize, ToSchema)]
pub struct StartRegistration {
    /// What to call it, 1-64 characters.
    label: String,
    /// The account's password; a stolen session alone cannot add a way back in.
    password: String,
}

#[derive(Serialize, ToSchema)]
pub struct Challenge {
    /// Send it back with the browser's answer.
    ceremony: String,
    /// The options for `navigator.credentials.create` or `.get`, as the WebAuthn JSON.
    #[schema(value_type = Object)]
    options: serde_json::Value,
}

/// Starts adding a passkey.
#[utoipa::path(post, path = "/api/v1/auth/passkeys/register/start", tag = "auth", request_body = StartRegistration,
    responses(
        (status = 200, body = Challenge),
        (status = 400, body = ApiError),
        (status = 401, body = ApiError, description = "Wrong password"),
        (status = 429, body = ApiError),
    ))]
pub async fn register_start(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(body): Json<StartRegistration>,
) -> Result<Json<Challenge>, Fail> {
    let account = auth.local_account(&headers).await?;
    let label = body.label.trim().to_owned();
    if label.is_empty() || label.chars().count() > MAX_LABEL {
        return Err(Fail::Bad("the name must be 1-64 characters"));
    }
    if let Some(retry) = auth.code_lockout(&account.username) {
        return Err(Fail::TooMany(retry));
    }
    if !auth.verify(body.password, account.hash.clone()).await? {
        auth.code_failed(&account.username);
        return Err(Fail::WrongLogin);
    }
    auth.code_accepted(&account.username);
    let rows = auth.db.passkeys(&account.username).await?;
    if rows.len() >= MAX_PASSKEYS {
        return Err(Fail::Bad(
            "an account can hold 10 passkeys; remove one first",
        ));
    }
    let webauthn = webauthn(&auth, &headers).await?;
    let exclude = stored(&rows).iter().map(|p| p.cred_id().clone()).collect();
    let (options, state) = webauthn
        .start_passkey_registration(
            user_handle(&account.username),
            &account.username,
            &account.username,
            Some(exclude),
        )
        .map_err(|error| {
            tracing::warn!(reason = %error, "starting a passkey registration failed");
            Fail::Internal
        })?;
    let ceremony = auth.ceremonies.insert(Step::Register {
        username: account.username,
        label,
        state,
    });
    Ok(Json(Challenge {
        ceremony,
        options: serde_json::to_value(options).map_err(|_| Fail::Internal)?,
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct FinishRegistration {
    ceremony: String,
    /// The browser's `PublicKeyCredential` for the new passkey, as WebAuthn JSON.
    #[schema(value_type = Object)]
    credential: RegisterPublicKeyCredential,
}

/// Finishes adding a passkey with the browser's answer.
#[utoipa::path(post, path = "/api/v1/auth/passkeys/register/finish", tag = "auth", request_body = FinishRegistration,
    responses(
        (status = 200, body = PasskeyInfo),
        (status = 400, body = ApiError),
    ))]
pub async fn register_finish(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(body): Json<FinishRegistration>,
) -> Result<Json<PasskeyInfo>, Fail> {
    let account = auth.local_account(&headers).await?;
    let Some(Step::Register {
        username,
        label,
        state,
    }) = auth.ceremonies.take(&body.ceremony)
    else {
        return Err(Fail::Bad("the passkey setup ran out of time; start again"));
    };
    if username != account.username {
        return Err(Fail::Bad("the passkey setup ran out of time; start again"));
    }
    let webauthn = webauthn(&auth, &headers).await?;
    let passkey = webauthn
        .finish_passkey_registration(&body.credential, &state)
        .map_err(|error| {
            tracing::warn!(reason = %error, "a passkey registration was refused");
            Fail::Bad("the browser's answer was not accepted; try again")
        })?;
    let row = PasskeyRow {
        id: credential_id(&passkey),
        username: account.username.clone(),
        label,
        credential: serde_json::to_string(&passkey).map_err(|_| Fail::Internal)?,
        created_at: infinidysk_db::now_ms(),
        last_used_at: None,
    };
    // Several ceremonies can be open at once, so the limit is checked again here.
    if auth.db.passkeys(&account.username).await?.len() >= MAX_PASSKEYS {
        return Err(Fail::Bad(
            "an account can hold 10 passkeys; remove one first",
        ));
    }
    if !auth.db.add_passkey(&row).await? {
        return Err(Fail::Bad("this passkey is already registered"));
    }
    tracing::info!(user = %account.username, "passkey added");
    Ok(Json(PasskeyInfo {
        id: row.id,
        label: row.label,
        created_at: row.created_at,
        last_used_at: None,
    }))
}

/// Removes one of the signed-in account's passkeys. The account's other sessions end; this
/// one gets a fresh cookie.
#[utoipa::path(delete, path = "/api/v1/auth/passkeys/{id}", tag = "auth",
    params(("id" = String, Path, description = "The credential id")),
    responses(
        (status = 204, description = "Removed; sets a fresh session cookie"),
        (status = 404, body = ApiError),
    ))]
pub async fn remove(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Path(id): Path<String>,
) -> Result<Response, Fail> {
    let account = auth.local_account(&headers).await?;
    if !auth.db.remove_passkey(&account.username, &id).await? {
        return Err(Fail::NotFound("no such passkey"));
    }
    auth.reload_totp().await?;
    tracing::info!(user = %account.username, "passkey removed; other sessions end");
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

#[derive(Deserialize, ToSchema)]
pub struct StartLogin {
    username: String,
}

/// Starts signing in with a passkey. An unknown account, or one without a passkey, gets the
/// same answer as a wrong password.
#[utoipa::path(post, path = "/api/v1/auth/login/passkey/start", tag = "auth", security(()), request_body = StartLogin,
    responses(
        (status = 200, body = Challenge),
        (status = 401, body = ApiError),
        (status = 429, body = ApiError),
    ))]
pub async fn login_start(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<StartLogin>,
) -> Result<Json<Challenge>, Fail> {
    let ip = auth.login_gate(&headers, &extensions).await?;
    let account = auth.account(&body.username).await;
    let rows = match &account {
        Some(account) => auth.db.passkeys(&account.username).await?,
        None => Vec::new(),
    };
    let passkeys = stored(&rows);
    let Some(account) = account.filter(|_| !passkeys.is_empty()) else {
        auth.login_failed(ip, &body.username).await;
        tracing::warn!(reason = "no passkey for that account", "login rejected");
        return Err(Fail::WrongLogin);
    };
    let webauthn = webauthn(&auth, &headers).await?;
    let (options, state) = webauthn
        .start_passkey_authentication(&passkeys)
        .map_err(|error| {
            tracing::warn!(reason = %error, "starting a passkey sign-in failed");
            Fail::Internal
        })?;
    let ceremony = auth.ceremonies.insert(Step::Login {
        username: account.username,
        state,
    });
    Ok(Json(Challenge {
        ceremony,
        options: serde_json::to_value(options).map_err(|_| Fail::Internal)?,
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct FinishLogin {
    ceremony: String,
    /// The browser's `PublicKeyCredential` from `navigator.credentials.get`, as WebAuthn JSON.
    #[schema(value_type = Object)]
    credential: PublicKeyCredential,
}

/// Finishes signing in with the browser's signed challenge.
#[utoipa::path(post, path = "/api/v1/auth/login/passkey/finish", tag = "auth", security(()), request_body = FinishLogin,
    responses(
        (status = 204, description = "Signed in; sets the session cookie"),
        (status = 401, body = ApiError),
        (status = 429, body = ApiError),
    ))]
pub async fn login_finish(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<FinishLogin>,
) -> Result<Response, Fail> {
    let ip = auth.login_gate(&headers, &extensions).await?;
    let Some(Step::Login { username, state }) = auth.ceremonies.take(&body.ceremony) else {
        return Err(Fail::Expired);
    };
    let account = auth.account(&username).await.ok_or(Fail::Expired)?;
    if let Some(retry) = auth.code_lockout(&account.username) {
        return Err(Fail::TooMany(retry));
    }
    match verify_login(&auth, &headers, &account, &body.credential, &state).await {
        Ok(()) => {
            auth.login_ok(ip);
            auth.code_accepted(&account.username);
            tracing::info!(user = %account.username, "signed in with a passkey");
            auth.signed_in(
                &headers,
                &extensions,
                &account.username,
                account.role,
                "passkey",
            )
            .await;
            Ok((
                StatusCode::NO_CONTENT,
                auth.issue(&headers, &extensions, &account).await,
            )
                .into_response())
        }
        Err(error) => {
            auth.login_failed(ip, &account.username).await;
            auth.code_failed(&account.username);
            Err(error)
        }
    }
}

async fn verify_login(
    auth: &Auth,
    headers: &HeaderMap,
    account: &Account,
    credential: &PublicKeyCredential,
    state: &PasskeyAuthentication,
) -> Result<(), Fail> {
    let webauthn = webauthn(auth, headers).await?;
    let result = webauthn
        .finish_passkey_authentication(credential, state)
        .map_err(|error| {
            tracing::warn!(reason = %error, "a passkey sign-in was refused");
            Fail::Passkey
        })?;
    if !result.user_verified() {
        tracing::warn!(
            reason = "the authenticator did not verify the user",
            "login rejected"
        );
        return Err(Fail::Passkey);
    }
    let rows = auth.db.passkeys(&account.username).await?;
    let id = URL_SAFE_NO_PAD.encode(result.cred_id());
    let row = rows.iter().find(|row| row.id == id).ok_or(Fail::Passkey)?;
    let mut passkey: Passkey = serde_json::from_str(&row.credential).map_err(|_| Fail::Passkey)?;
    // `finish_passkey_authentication` already refused a counter that did not advance (a
    // clone or a replay). Keep the new counter so the next check has it; synced passkeys
    // report 0 forever, which is why the return value of this call is not a verdict.
    passkey.update_credential(&result);
    let json = serde_json::to_string(&passkey).map_err(|_| Fail::Internal)?;
    auth.db
        .passkey_used(&row.id, &json, infinidysk_db::now_ms())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_handle_is_stable_and_ignores_case() {
        assert_eq!(user_handle("Ann"), user_handle("ann"));
        assert_ne!(user_handle("ann"), user_handle("bob"));
    }

    #[test]
    fn only_a_host_name_over_https_or_localhost_can_be_a_relying_party() {
        let rp = |url: &str| rp_id(&Url::parse(url).unwrap());
        assert_eq!(
            rp("https://media.example.com").as_deref(),
            Some("media.example.com")
        );
        assert_eq!(
            rp("https://media.example.com:8443").as_deref(),
            Some("media.example.com")
        );
        assert_eq!(rp("http://localhost:3000").as_deref(), Some("localhost"));
        assert_eq!(
            rp("http://media.example.com"),
            None,
            "plain HTTP is not a secure context"
        );
        assert_eq!(
            rp("https://192.168.1.5"),
            None,
            "browsers refuse an IP address"
        );
        assert_eq!(rp("https://[::1]"), None);
    }

    #[test]
    fn the_origin_drops_any_path_and_prefers_the_public_url() {
        let mut settings = super::super::Settings::default();
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, "https://lan.example".parse().unwrap());
        assert_eq!(
            origin(&settings, &headers).unwrap().as_str(),
            "https://lan.example/"
        );
        settings.network.public_url = "https://media.example.com/neodysk/".to_owned();
        assert_eq!(
            origin(&settings, &headers).unwrap().as_str(),
            "https://media.example.com/"
        );
        settings.network.public_url.clear();
        assert!(origin(&settings, &HeaderMap::new()).is_none());
    }

    #[test]
    fn a_ceremony_is_answered_once() {
        let ceremonies = Ceremonies::default();
        let webauthn =
            WebauthnBuilder::new("example.com", &Url::parse("https://example.com").unwrap())
                .unwrap()
                .build()
                .unwrap();
        let (_, state) = webauthn
            .start_passkey_registration(Uuid::new_v4(), "ann", "ann", None)
            .unwrap();
        let id = ceremonies.insert(Step::Register {
            username: "ann".to_owned(),
            label: "x".to_owned(),
            state,
        });
        assert!(ceremonies.take(&id).is_some());
        assert!(ceremonies.take(&id).is_none());
    }
}
