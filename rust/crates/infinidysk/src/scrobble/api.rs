//! Admin routes that connect an access token to a Trakt, Simkl or `MDBList` account
//! (#1381). Playback through that link is then reported to it; nothing is reported for any
//! other.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::delete, routing::post, routing::put};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::send::Apps;
use super::service::Service;
use crate::admin::{Admin, ApiError, Fail};
use crate::watchlists::{ConnectStart, ConnectState};

#[derive(Deserialize, ToSchema)]
pub struct ScrobbleEnabled {
    pub enabled: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct ScrobbleKey {
    /// The person's `MDBList` API key.
    pub api_key: String,
}

fn service_of(name: &str) -> Result<Service, Fail> {
    Service::from_name(name).ok_or(Fail::NotFound)
}

/// The token has to exist and be usable.
async fn usable(admin: &Admin, id: Uuid) -> Result<(), Fail> {
    if admin
        .queue
        .db()
        .addon_tokens()
        .await?
        .iter()
        .any(|t| t.id == id && t.usable())
    {
        Ok(())
    } else {
        Err(Fail::NotFound)
    }
}

/// The apps of the settings, with the one `service` needs.
async fn prepared(admin: &Admin, id: Uuid, service: Service) -> Result<Apps, Fail> {
    usable(admin, id).await?;
    let apps = super::apps_of(&admin.config).await;
    if !apps.has(service) {
        return Err(Fail::Bad(
            "enter the client id of your own app for that service first".to_owned(),
        ));
    }
    Ok(apps)
}

/// Starts the login: shows a code to approve at Trakt or Simkl.
#[utoipa::path(post, path = "/api/v1/addon/tokens/{id}/{service}/connect", tag = "addon",
    params(("id" = Uuid, Path), ("service" = String, Path, description = "trakt or simkl")),
    responses((status = 200, body = ConnectStart), (status = 400, body = ApiError),
              (status = 404, body = ApiError)))]
pub async fn post_scrobble_connect(
    State(admin): State<Arc<Admin>>,
    Path((id, service)): Path<(Uuid, String)>,
) -> Result<Json<ConnectStart>, Fail> {
    let service = service_of(&service)?;
    let apps = prepared(&admin, id, service).await?;
    let code = admin
        .scrobble
        .start(id, service, &apps)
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
#[utoipa::path(post, path = "/api/v1/addon/tokens/{id}/{service}/connect/poll", tag = "addon",
    params(("id" = Uuid, Path), ("service" = String, Path)),
    responses((status = 200, body = ConnectState), (status = 400, body = ApiError),
              (status = 404, body = ApiError)))]
pub async fn post_scrobble_connect_poll(
    State(admin): State<Arc<Admin>>,
    Path((id, service)): Path<(Uuid, String)>,
) -> Result<Json<ConnectState>, Fail> {
    let service = service_of(&service)?;
    let apps = prepared(&admin, id, service).await?;
    let state = admin
        .scrobble
        .poll(id, service, &apps)
        .await
        .map_err(|e| Fail::Failed(e.to_string()))?;
    Ok(Json(ConnectState {
        state: state.to_owned(),
    }))
}

/// Connects the token to `MDBList` with the person's API key.
#[utoipa::path(post, path = "/api/v1/addon/tokens/{id}/mdblist/key", tag = "addon",
    params(("id" = Uuid, Path)), request_body = ScrobbleKey,
    responses((status = 204), (status = 400, body = ApiError), (status = 404, body = ApiError)))]
pub async fn post_scrobble_key(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
    Json(request): Json<ScrobbleKey>,
) -> Result<StatusCode, Fail> {
    usable(&admin, id).await?;
    admin
        .scrobble
        .connect_key(id, &request.api_key)
        .await
        .map_err(|e| Fail::Bad(e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Switches reporting for the token on or off; the login is kept.
#[utoipa::path(put, path = "/api/v1/addon/tokens/{id}/{service}", tag = "addon",
    params(("id" = Uuid, Path), ("service" = String, Path)), request_body = ScrobbleEnabled,
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn put_scrobble(
    State(admin): State<Arc<Admin>>,
    Path((id, service)): Path<(Uuid, String)>,
    Json(request): Json<ScrobbleEnabled>,
) -> Result<StatusCode, Fail> {
    let service = service_of(&service)?;
    if admin
        .scrobble
        .set_enabled(id, service, request.enabled)
        .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// Forgets the login of the token at that service.
#[utoipa::path(delete, path = "/api/v1/addon/tokens/{id}/{service}", tag = "addon",
    params(("id" = Uuid, Path), ("service" = String, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn delete_scrobble(
    State(admin): State<Arc<Admin>>,
    Path((id, service)): Path<(Uuid, String)>,
) -> Result<StatusCode, Fail> {
    let service = service_of(&service)?;
    if admin.scrobble.disconnect(id, service).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// The routes, merged into the admin router.
pub fn router() -> Router<Arc<Admin>> {
    Router::new()
        .route(
            "/api/v1/addon/tokens/{id}/{service}",
            put(put_scrobble).merge(delete(delete_scrobble)),
        )
        .route(
            "/api/v1/addon/tokens/{id}/{service}/connect",
            post(post_scrobble_connect),
        )
        .route(
            "/api/v1/addon/tokens/{id}/{service}/connect/poll",
            post(post_scrobble_connect_poll),
        )
        .route(
            "/api/v1/addon/tokens/{id}/mdblist/key",
            post(post_scrobble_key),
        )
}
