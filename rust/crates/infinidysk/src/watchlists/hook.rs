//! The webhook of an Overseerr or Jellyseerr source (#901). A delivery only wakes the source:
//! the next run reads the approved requests and does the work, with the same dedup, retries
//! and cap as a scheduled run. A lost delivery is caught by the next scheduled run.
//!
//! The route sits outside the admin router: Seerr cannot send our API key, so the source's
//! own `hook_token` guards it.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use serde_json::Value;

use crate::admin::Admin;
use crate::config::{WatchlistKind, WatchlistSource};

/// Largest delivery accepted; Seerr's payload is a small template.
const MAX_BODY: usize = 64 * 1024;

/// The webhook route, merged next to the Arr webhooks, not into the admin router.
pub fn hook_router(admin: Arc<Admin>) -> Router {
    Router::new()
        .route(
            "/api/v1/watchlists/{id}/hook",
            post(post_watchlist_hook).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .with_state(admin)
}

/// The token Seerr sent: its "Authorization Header" setting goes out verbatim, so both
/// `Bearer <token>` and the bare token are taken.
fn sent_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let token = match value.split_once(' ') {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim(),
        _ => value,
    };
    // A header that is only the scheme word carries no token.
    (!token.is_empty() && !token.eq_ignore_ascii_case("bearer")).then_some(token)
}

/// Whether the delivery is Seerr's test button, which must not start a run.
fn is_test(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("notification_type")
                .and_then(Value::as_str)
                .map(|t| t.eq_ignore_ascii_case("TEST_NOTIFICATION"))
        })
        .unwrap_or(false)
}

/// Checks the token and wakes the source. The body's shape is a user-edited template, so
/// it is never refused: anything but a test wakes the source, and the run decides.
#[utoipa::path(post, path = "/api/v1/watchlists/{id}/hook", tag = "watchlists",
    params(("id" = String, Path, description = "The watchlist's id")),
    responses((status = 204, description = "Accepted; the source runs on the next tick"),
              (status = 401, description = "The Authorization header does not carry the source's token"),
              (status = 404, description = "No enabled Overseerr/Jellyseerr watchlist has this id")))]
pub async fn post_watchlist_hook(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let source: Option<WatchlistSource> = admin
        .config
        .read()
        .await
        .settings()
        .watchlists
        .iter()
        .find(|s| s.id == id && s.kind == WatchlistKind::Seerr && s.enabled)
        .cloned();
    let Some(source) = source else {
        return StatusCode::NOT_FOUND;
    };
    let expected = source.hook_token.0.as_bytes();
    let accepted = sent_token(&headers).is_some_and(|sent| {
        !expected.is_empty() && infinidysk_core::secret::same(sent.as_bytes(), expected)
    });
    if !accepted {
        tracing::warn!(
            source = %source.name,
            reason = "the Authorization header does not carry the webhook token",
            "refused an Overseerr/Jellyseerr webhook delivery"
        );
        return StatusCode::UNAUTHORIZED;
    }
    if !is_test(&body) {
        admin.watchlists.poke(&source.id);
    }
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn with(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn the_token_is_taken_with_or_without_bearer() {
        assert_eq!(sent_token(&with("Bearer abc")), Some("abc"));
        assert_eq!(sent_token(&with("bearer  abc ")), Some("abc"));
        assert_eq!(sent_token(&with("abc")), Some("abc"));
        assert_eq!(sent_token(&with("Bearer ")), None);
        assert_eq!(sent_token(&with("bearer")), None);
        assert_eq!(sent_token(&with(" ")), None);
        assert_eq!(sent_token(&HeaderMap::new()), None);
    }

    #[test]
    fn only_a_test_notification_is_a_test() {
        assert!(is_test(br#"{"notification_type":"TEST_NOTIFICATION"}"#));
        assert!(!is_test(br#"{"notification_type":"MEDIA_APPROVED"}"#));
        assert!(!is_test(br#"{"subject":"x"}"#));
        assert!(!is_test(b"not json"));
        assert!(!is_test(b""));
    }
}
