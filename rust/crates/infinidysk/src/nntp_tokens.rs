//! Admin routes for the scoped tokens of the NNTP listener (#570). A token is shown once, in
//! the answer that creates it; the database keeps only its SHA-256. Revoking applies to the
//! next sign-in and cannot be undone, so an exposed token is replaced, not repaired.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use infinidysk_db::{Db, NntpToken, hash_nntp_token, now_ms};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::admin::{Admin, ApiError, Fail};

/// Longest token name; it is a label on a page, not an identifier.
const NAME_MAX: usize = 100;
/// Largest per-token connection limit a request may set.
const LIMIT_MAX: u32 = 1000;
/// Every raw token starts with this, so a pasted one is recognizable in a leak scan.
const PREFIX: &str = "ndnntp_";

/// One token as the page shows it. Never carries the token itself.
#[derive(Serialize, ToSchema)]
pub struct TokenView {
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    /// Most connections the token may hold at once; 0 is no limit of its own.
    pub max_connections: u32,
    /// Unix milliseconds.
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub last_used_at: Option<i64>,
}

impl From<NntpToken> for TokenView {
    fn from(t: NntpToken) -> Self {
        Self {
            id: t.id,
            name: t.name,
            enabled: t.enabled,
            max_connections: t.max_connections,
            created_at: t.created_at,
            revoked_at: t.revoked_at,
            last_used_at: t.last_used_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct TokensView {
    pub tokens: Vec<TokenView>,
}

/// The answer to creating a token: the only time the raw value is shown.
#[derive(Serialize, ToSchema)]
pub struct CreatedToken {
    pub token: TokenView,
    /// The raw token. Use it as the NNTP user name or password; it cannot be shown again.
    pub secret: String,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateToken {
    pub name: String,
    /// Most connections the token may hold at once; 0 (default) is no limit of its own.
    #[serde(default)]
    pub max_connections: u32,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateToken {
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub max_connections: u32,
}

/// A fresh raw token: 256 random bits as hex behind a fixed prefix.
fn new_secret() -> String {
    format!(
        "{PREFIX}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

fn checked(name: &str, max_connections: u32) -> Result<String, Fail> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Fail::Bad("the token needs a name".to_owned()));
    }
    if name.chars().count() > NAME_MAX {
        return Err(Fail::Bad(format!(
            "the name is longer than {NAME_MAX} characters"
        )));
    }
    if max_connections > LIMIT_MAX {
        return Err(Fail::Bad(format!(
            "the connection limit is above {LIMIT_MAX}"
        )));
    }
    Ok(name.to_owned())
}

async fn create(db: &Db, request: CreateToken) -> Result<CreatedToken, Fail> {
    let name = checked(&request.name, request.max_connections)?;
    let (id, secret, now) = (Uuid::new_v4(), new_secret(), now_ms());
    db.create_nntp_token(
        id,
        &name,
        &hash_nntp_token(&secret),
        request.max_connections,
        now,
    )
    .await?;
    Ok(CreatedToken {
        token: TokenView {
            id,
            name,
            enabled: true,
            max_connections: request.max_connections,
            created_at: now,
            revoked_at: None,
            last_used_at: None,
        },
        secret,
    })
}

/// Lists every token, newest first, revoked ones included.
#[utoipa::path(get, path = "/api/v1/nntp/tokens", tag = "nntp",
    responses((status = 200, body = TokensView)))]
pub async fn get_tokens(State(admin): State<Arc<Admin>>) -> Result<Json<TokensView>, Fail> {
    let tokens = admin.queue.db().nntp_tokens().await?;
    Ok(Json(TokensView {
        tokens: tokens.into_iter().map(Into::into).collect(),
    }))
}

/// Creates a token and returns its raw value once.
#[utoipa::path(post, path = "/api/v1/nntp/tokens", tag = "nntp",
    request_body = CreateToken,
    responses((status = 201, body = CreatedToken), (status = 400, body = ApiError)))]
pub async fn post_token(
    State(admin): State<Arc<Admin>>,
    Json(request): Json<CreateToken>,
) -> Result<(StatusCode, Json<CreatedToken>), Fail> {
    let created = create(admin.queue.db(), request).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Renames a token and sets its switch and connection limit.
#[utoipa::path(put, path = "/api/v1/nntp/tokens/{id}", tag = "nntp",
    params(("id" = Uuid, Path)), request_body = UpdateToken,
    responses((status = 204), (status = 400, body = ApiError), (status = 404, body = ApiError)))]
pub async fn put_token(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
    Json(request): Json<UpdateToken>,
) -> Result<StatusCode, Fail> {
    let name = checked(&request.name, request.max_connections)?;
    if admin
        .queue
        .db()
        .update_nntp_token(id, &name, request.enabled, request.max_connections)
        .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// Revokes a token for good; its next sign-in fails.
#[utoipa::path(post, path = "/api/v1/nntp/tokens/{id}/revoke", tag = "nntp",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn post_revoke(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    if admin.queue.db().revoke_nntp_token(id, now_ms()).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// Removes a token's row, revoked or not.
#[utoipa::path(delete, path = "/api/v1/nntp/tokens/{id}", tag = "nntp",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn delete_token(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    if admin.queue.db().delete_nntp_token(id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// The token routes, merged into the admin router.
pub fn router() -> Router<Arc<Admin>> {
    Router::new()
        .route("/api/v1/nntp/tokens", get(get_tokens).post(post_token))
        .route(
            "/api/v1/nntp/tokens/{id}",
            axum::routing::put(put_token).delete(delete_token),
        )
        .route("/api/v1/nntp/tokens/{id}/revoke", post(post_revoke))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> Db {
        Db::connect(&format!(
            "sqlite:{}",
            std::env::temp_dir()
                .join(format!("infinidysk-nntp-admin-{}.sqlite", Uuid::new_v4()))
                .display()
        ))
        .await
        .expect("sqlite db")
    }

    #[test]
    fn a_secret_is_a_prefixed_64_digit_hex_value_and_differs_each_time() {
        let (a, b) = (new_secret(), new_secret());
        assert_ne!(a, b);
        let digits = a.strip_prefix(PREFIX).expect("prefix");
        assert_eq!(digits.len(), 64);
        assert!(digits.bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn names_and_limits_are_checked() {
        assert_eq!(checked("  sab  ", 0).ok().as_deref(), Some("sab"));
        assert!(checked("   ", 0).is_err());
        assert!(checked(&"x".repeat(NAME_MAX + 1), 0).is_err());
        assert!(checked(&"x".repeat(NAME_MAX), LIMIT_MAX).is_ok());
        assert!(checked("sab", LIMIT_MAX + 1).is_err());
    }

    #[tokio::test]
    async fn creating_returns_the_secret_once_and_stores_only_its_hash() {
        let db = db().await;
        let created = create(
            &db,
            CreateToken {
                name: "sab".to_owned(),
                max_connections: 3,
            },
        )
        .await
        .ok()
        .expect("created");
        let stored = db
            .nntp_token_by_hash(&hash_nntp_token(&created.secret))
            .await
            .unwrap()
            .expect("found by the secret's hash");
        assert_eq!(stored.id, created.token.id);
        assert_eq!((stored.max_connections, stored.usable()), (3, true));
        // The listing never carries the secret or its hash.
        let listed = serde_json::to_string(&TokensView {
            tokens: db
                .nntp_tokens()
                .await
                .unwrap()
                .into_iter()
                .map(Into::into)
                .collect(),
        })
        .unwrap();
        assert!(!listed.contains(&created.secret));
        assert!(!listed.contains(&hash_nntp_token(&created.secret)));
    }
}
