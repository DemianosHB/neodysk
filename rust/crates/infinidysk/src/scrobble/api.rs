//! Admin routes that connect an access token to a Trakt account (#1381). Playback through
//! that link is then reported to it; nothing is reported for any other.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::delete, routing::post, routing::put};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::send::App;
use crate::admin::{Admin, ApiError, Fail};
use crate::watchlists::{ConnectStart, ConnectState};

#[derive(Deserialize, ToSchema)]
pub struct ScrobbleEnabled {
    pub enabled: bool,
}

/// The Trakt app of the settings, and the token it is for: both have to exist.
async fn prepared(admin: &Admin, id: Uuid) -> Result<App, Fail> {
    if !admin
        .queue
        .db()
        .addon_tokens()
        .await?
        .iter()
        .any(|t| t.id == id && t.usable())
    {
        return Err(Fail::NotFound);
    }
    let app = super::app_of(&admin.config).await;
    if !app.is_set() {
        return Err(Fail::Bad(
            "enter the client id and secret of your Trakt app first".to_owned(),
        ));
    }
    Ok(app)
}

/// Starts the login: shows a code to approve at Trakt.
#[utoipa::path(post, path = "/api/v1/addon/tokens/{id}/trakt/connect", tag = "addon",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ConnectStart), (status = 400, body = ApiError),
              (status = 404, body = ApiError)))]
pub async fn post_trakt_connect(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<Json<ConnectStart>, Fail> {
    let app = prepared(&admin, id).await?;
    let code = admin
        .scrobble
        .start(id, &app)
        .await
        .map_err(|e| Fail::Failed(e.to_string()))?;
    Ok(Json(ConnectStart {
        user_code: code.user_code,
        verification_url: code.verification_url,
        expires_in: code.expires_in,
        interval: code.interval,
    }))
}

/// Asks whether the code was approved yet.
#[utoipa::path(post, path = "/api/v1/addon/tokens/{id}/trakt/connect/poll", tag = "addon",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ConnectState), (status = 400, body = ApiError),
              (status = 404, body = ApiError)))]
pub async fn post_trakt_connect_poll(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<Json<ConnectState>, Fail> {
    let app = prepared(&admin, id).await?;
    let state = admin
        .scrobble
        .poll(id, &app)
        .await
        .map_err(|e| Fail::Failed(e.to_string()))?;
    Ok(Json(ConnectState {
        state: state.to_owned(),
    }))
}

/// Switches reporting for the token on or off; the login is kept.
#[utoipa::path(put, path = "/api/v1/addon/tokens/{id}/trakt", tag = "addon",
    params(("id" = Uuid, Path)), request_body = ScrobbleEnabled,
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn put_trakt(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
    Json(request): Json<ScrobbleEnabled>,
) -> Result<StatusCode, Fail> {
    if admin.scrobble.set_enabled(id, request.enabled).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// Forgets the Trakt login of the token.
#[utoipa::path(delete, path = "/api/v1/addon/tokens/{id}/trakt", tag = "addon",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn delete_trakt(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    if admin.scrobble.disconnect(id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// The routes, merged into the admin router.
pub fn router() -> Router<Arc<Admin>> {
    Router::new()
        .route(
            "/api/v1/addon/tokens/{id}/trakt",
            put(put_trakt).merge(delete(delete_trakt)),
        )
        .route(
            "/api/v1/addon/tokens/{id}/trakt/connect",
            post(post_trakt_connect),
        )
        .route(
            "/api/v1/addon/tokens/{id}/trakt/connect/poll",
            post(post_trakt_connect_poll),
        )
}
