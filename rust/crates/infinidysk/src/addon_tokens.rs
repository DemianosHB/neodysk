//! Admin routes for per-person addon access tokens (#794). A token stands for one person on
//! one search profile: it is the `{token}` of that person's addon and Newznab URLs. It is
//! shown once, in the answer that creates it; the database keeps only its SHA-256. Revoking
//! it ends that person's installs at once and leaves everyone else's alone.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use infinidysk_db::{AddonToken, now_ms};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::admin::{Admin, ApiError, Fail};
use crate::scrobble::service::Service;

/// Longest label; it is a name on a page, not an identifier.
const LABEL_MAX: usize = 100;

/// One token as the page shows it. Never carries the token itself.
#[derive(Serialize, ToSchema)]
pub struct AddonTokenView {
    pub id: Uuid,
    /// Who the token is for.
    pub label: String,
    /// The `token` of the search profile it searches with.
    pub profile_token: String,
    /// The profile's name; empty when the profile no longer exists.
    pub profile_name: String,
    /// The profile was removed, so the token opens nothing until the profile is back.
    pub profile_missing: bool,
    /// Unix milliseconds.
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
    /// The services the link is connected to (#1381).
    pub accounts: Vec<ScrobbleLinkView>,
}

/// What the page shows of one login of a token. Never carries its tokens or key.
#[derive(Serialize, ToSchema)]
pub struct ScrobbleLinkView {
    /// `trakt`, `simkl` or `mdblist`.
    pub service: String,
    /// Playback is reported while this is on.
    pub enabled: bool,
    /// The service refused the login; it has to be connected again.
    pub disconnected: bool,
}

#[derive(Serialize, ToSchema)]
pub struct AddonTokensView {
    pub tokens: Vec<AddonTokenView>,
    /// The services a token can be connected to, with the apps the settings name.
    pub services: Vec<String>,
}

/// The answer to creating a token: the only time the raw value is shown.
#[derive(Serialize, ToSchema)]
pub struct CreatedAddonToken {
    pub token: AddonTokenView,
    /// The raw token. Put it where the profile token goes in the addon URL
    /// (`/adapters/addon/{secret}/manifest.json`); it cannot be shown again.
    pub secret: String,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateAddonToken {
    /// Who the token is for, like "Anna's TV".
    pub label: String,
    /// The `token` of the search profile the person searches with.
    pub profile_token: String,
}

fn checked_label(label: &str) -> Result<String, Fail> {
    let label = label.trim();
    if label.is_empty() {
        return Err(Fail::Bad("the token needs a label".to_owned()));
    }
    if label.chars().count() > LABEL_MAX {
        return Err(Fail::Bad(format!(
            "the label is longer than {LABEL_MAX} characters"
        )));
    }
    if label.chars().any(char::is_control) {
        return Err(Fail::Bad("the label has a control character".to_owned()));
    }
    Ok(label.to_owned())
}

/// The profile names by token, from the saved settings.
async fn profile_names(admin: &Admin) -> std::collections::HashMap<String, String> {
    admin
        .config
        .read()
        .await
        .settings()
        .profiles
        .profiles
        .iter()
        .map(|p| (p.token.clone(), p.name.clone()))
        .collect()
}

fn view(token: AddonToken, names: &std::collections::HashMap<String, String>) -> AddonTokenView {
    let name = names.get(&token.profile_token);
    AddonTokenView {
        id: token.id,
        label: token.label,
        profile_missing: name.is_none(),
        profile_name: name.cloned().unwrap_or_default(),
        profile_token: token.profile_token,
        created_at: token.created_at,
        last_used_at: token.last_used_at,
        revoked_at: token.revoked_at,
        accounts: Vec::new(),
    }
}

/// Lists every access token, newest first, revoked ones included.
#[utoipa::path(get, path = "/api/v1/addon/tokens", tag = "addon",
    responses((status = 200, body = AddonTokensView)))]
pub async fn get_addon_tokens(
    State(admin): State<Arc<Admin>>,
) -> Result<Json<AddonTokensView>, Fail> {
    let names = profile_names(&admin).await;
    let tokens = admin.queue.db().addon_tokens().await?;
    let accounts = admin.queue.db().scrobble_accounts().await?;
    let tokens = tokens
        .into_iter()
        .map(|t| {
            let mut view = view(t, &names);
            view.accounts = accounts
                .iter()
                .filter(|a| a.token_id == view.id)
                .map(|a| ScrobbleLinkView {
                    service: a.service.clone(),
                    enabled: a.enabled,
                    disconnected: a.disconnected,
                })
                .collect();
            view
        })
        .collect();
    let apps = crate::scrobble::apps_of(&admin.config).await;
    let services = Service::ALL
        .into_iter()
        .filter(|s| apps.has(*s))
        .map(|s| s.name().to_owned())
        .collect();
    Ok(Json(AddonTokensView { tokens, services }))
}

/// Creates a token for a profile and returns its raw value once.
#[utoipa::path(post, path = "/api/v1/addon/tokens", tag = "addon",
    request_body = CreateAddonToken,
    responses((status = 201, body = CreatedAddonToken), (status = 400, body = ApiError)))]
pub async fn post_addon_token(
    State(admin): State<Arc<Admin>>,
    Json(request): Json<CreateAddonToken>,
) -> Result<(StatusCode, Json<CreatedAddonToken>), Fail> {
    let label = checked_label(&request.label)?;
    let names = profile_names(&admin).await;
    if !names.contains_key(&request.profile_token) {
        return Err(Fail::Bad("that search profile does not exist".to_owned()));
    }
    let (row, secret) = admin
        .search
        .access()
        .create(&label, &request.profile_token, now_ms())
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(CreatedAddonToken {
            token: view(row, &names),
            secret,
        }),
    ))
}

/// Revokes a token for good: its next request answers 404, like an unknown token. Play URLs
/// issued under it stop with it; the other tokens of the profile keep working.
#[utoipa::path(post, path = "/api/v1/addon/tokens/{id}/revoke", tag = "addon",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn post_revoke_addon_token(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    if admin.search.access().revoke(id, now_ms()).await? {
        tracing::info!(token = %id, "addon access token revoked");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// Removes a token's row, revoked or not; a usable one stops working.
#[utoipa::path(delete, path = "/api/v1/addon/tokens/{id}", tag = "addon",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = ApiError)))]
pub async fn delete_addon_token(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Fail> {
    if admin.search.access().delete(id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Fail::NotFound)
    }
}

/// The token routes, merged into the admin router.
pub fn router() -> Router<Arc<Admin>> {
    Router::new()
        .route(
            "/api/v1/addon/tokens",
            get(get_addon_tokens).post(post_addon_token),
        )
        .route(
            "/api/v1/addon/tokens/{id}",
            axum::routing::delete(delete_addon_token),
        )
        .route(
            "/api/v1/addon/tokens/{id}/revoke",
            post(post_revoke_addon_token),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_trimmed_and_checked() {
        assert_eq!(
            checked_label("  Anna's TV ").ok().as_deref(),
            Some("Anna's TV")
        );
        assert!(checked_label("   ").is_err());
        assert!(checked_label(&"x".repeat(LABEL_MAX + 1)).is_err());
        assert!(checked_label(&"x".repeat(LABEL_MAX)).is_ok());
        assert!(checked_label("a\nb").is_err());
    }
}
