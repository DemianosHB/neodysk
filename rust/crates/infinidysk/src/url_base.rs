//! `network.url_base`: serves the whole app below a path prefix, for a reverse proxy that
//! hands it a subfolder (`https://host/neodysk/`). The outermost layer strips the prefix,
//! so every route, the `WebDAV` and SAB paths included, keeps the path it has at the root.
//! What must know the prefix (the UI's page, `WebDAV` hrefs, redirects, the URLs the app
//! writes for others) reads it from the request.

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use infinidysk_core::url::UrlBase;

/// The forwarded prefix header the play and search routes already read for their URLs.
const FORWARDED_PREFIX: &str = "x-forwarded-prefix";

/// The state of [`strip`]: [`infinidysk_core::url::base_path`] of the setting.
#[derive(Clone)]
pub struct Base(pub std::sync::Arc<str>);

impl Base {
    pub fn new(url_base: &str) -> Self {
        Self(infinidysk_core::url::base_path(url_base).into())
    }
}

/// Moves a request below the base onto the path the routes know, and answers the ones
/// that are not below it: the bare base and the root get a redirect to the base's page,
/// everything else is not found. The container health check keeps its root path. A root
/// base passes everything unchanged.
pub async fn strip(State(base): State<Base>, mut request: Request, next: Next) -> Response {
    let base = &*base.0;
    if base.is_empty() {
        return next.run(request).await;
    }
    let path = request.uri().path();
    let Some(rest) = path.strip_prefix(base) else {
        return if path == infinidysk_forkapi::healthcheck::PATH {
            next.run(request).await
        } else if path == "/" && matches!(*request.method(), Method::GET | Method::HEAD) {
            Redirect::temporary(&format!("{base}/{}", query(request.uri()))).into_response()
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    };
    if rest.is_empty() {
        return Redirect::permanent(&format!("{base}/{}", query(request.uri()))).into_response();
    }
    if !rest.starts_with('/') {
        return StatusCode::NOT_FOUND.into_response();
    }
    let moved = rewritten(request.uri(), rest);
    let Some(moved) = moved else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    *request.uri_mut() = moved;
    forward_prefix(request.headers_mut(), base);
    request.extensions_mut().insert(UrlBase(base.to_owned()));
    next.run(request).await
}

fn query(uri: &Uri) -> String {
    uri.query().map_or_else(String::new, |q| format!("?{q}"))
}

/// `uri` with its path replaced by `path`, keeping scheme, authority and query.
fn rewritten(uri: &Uri, path: &str) -> Option<Uri> {
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(format!("{path}{}", query(uri)).parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// Puts `base` on the forwarded prefix the request already carries, once: a proxy that
/// names its own prefix keeps it in front, one that names the base itself changes nothing.
fn forward_prefix(headers: &mut axum::http::HeaderMap, base: &str) {
    let existing = headers
        .get(FORWARDED_PREFIX)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().trim_end_matches('/'))
        .filter(|v| !v.is_empty());
    let value = match existing {
        Some(prefix) if prefix.ends_with(base) => prefix.to_owned(),
        Some(prefix) => format!("{prefix}{base}"),
        None => base.to_owned(),
    };
    if let Ok(value) = HeaderValue::from_str(&value) {
        headers.insert(FORWARDED_PREFIX, value);
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{HeaderMap, Method, StatusCode, header};
    use axum::middleware::from_fn_with_state;
    use axum::routing::{get, post};
    use infinidysk_core::url::UrlBase;
    use tower::Layer as _;
    use tower::ServiceExt as _;
    use tower::util::BoxCloneService;

    use super::{Base, strip};

    type App =
        tower::util::BoxCloneService<Request, axum::response::Response, std::convert::Infallible>;

    /// Answers what the routes below the layer see: the path and query, the forwarded
    /// prefix and the base the request carries.
    async fn seen(request: Request) -> String {
        format!(
            "{}|{}|{}",
            request.uri(),
            request
                .headers()
                .get("x-forwarded-prefix")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-"),
            request
                .extensions()
                .get::<UrlBase>()
                .map_or("-", |b| b.0.as_str()),
        )
    }

    /// The routes under the layer, wrapped as the app wraps them: outside the router, so the
    /// path is rewritten before a route is chosen.
    fn app(url_base: &str) -> App {
        let routes = Router::new()
            .route("/api", get(seen))
            .route("/view/{*path}", get(seen))
            .route("/healthz", get(|| async { "up" }))
            .route("/api/post", post(|| async { "posted" }));
        BoxCloneService::new(from_fn_with_state(Base::new(url_base), strip).layer(routes))
    }

    async fn call(
        app: &App,
        method: Method,
        uri: &str,
        prefix: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(prefix) = prefix {
            request = request.header("x-forwarded-prefix", prefix);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, 1 << 16).await.unwrap();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    #[tokio::test]
    async fn a_request_below_the_base_reaches_the_route_at_its_root_path() {
        let app = app("/neodysk/");
        let (status, _, body) =
            call(&app, Method::GET, "/neodysk/api?mode=version&x=%20", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "/api?mode=version&x=%20|/neodysk|/neodysk");
        let (_, _, body) = call(&app, Method::GET, "/neodysk/view/content/a%20b.mkv", None).await;
        assert!(body.starts_with("/view/content/a%20b.mkv|"), "{body}");
        let (status, _, body) = call(&app, Method::POST, "/neodysk/api/post", None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "posted"));
    }

    #[tokio::test]
    async fn the_forwarded_prefix_gets_the_base_once() {
        let app = app("/neodysk/");
        let (_, _, same) = call(&app, Method::GET, "/neodysk/api", Some("/neodysk/")).await;
        assert!(same.contains("|/neodysk|"), "{same}");
        let (_, _, outer) = call(&app, Method::GET, "/neodysk/api", Some("/apps")).await;
        assert!(outer.contains("|/apps/neodysk|"), "{outer}");
    }

    #[tokio::test]
    async fn what_is_not_below_the_base_is_redirected_or_not_found() {
        let app = app("/neodysk/");
        let (status, headers, _) = call(&app, Method::GET, "/", None).await;
        assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(headers[header::LOCATION], "/neodysk/");
        let (status, headers, _) = call(&app, Method::GET, "/neodysk?a=b", None).await;
        assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(headers[header::LOCATION], "/neodysk/?a=b");
        for path in ["/api", "/neodyskx/api", "/other/neodysk/api"] {
            let (status, _, _) = call(&app, Method::GET, path, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        let (status, _, _) = call(&app, Method::POST, "/", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, body) = call(&app, Method::GET, "/healthz", None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "up"));
    }

    #[tokio::test]
    async fn the_root_base_changes_nothing() {
        let app = app("/");
        let (_, _, body) = call(&app, Method::GET, "/api?x=1", None).await;
        assert_eq!(body, "/api?x=1|-|-");
        let (status, _, _) = call(&app, Method::GET, "/neodysk/api", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
