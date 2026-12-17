//! The embedded web UI. Browsers `GET` it from any path the APIs and `WebDAV` do not own;
//! unknown paths get `index.html` so client-side routes survive a reload.

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use infinidysk_core::url::UrlBase;
use rust_embed::RustEmbed;
use std::sync::LazyLock;

#[derive(RustEmbed)]
#[folder = "../../ui/dist"]
struct Assets;

/// Paths served by the SAB/admin APIs, the Stremio/Newznab adapters, `WebDAV` and the
/// container health check.
const BACKEND: [&str; 11] = [
    "/api",
    "/sabnzbd/api",
    "/adapters",
    "/auth/oidc",
    "/metrics",
    "/view",
    "/.ids",
    "/nzbs",
    "/content",
    "/completed-symlinks",
    crate::healthcheck::PATH,
];
pub(crate) const CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
                   frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// The fingerprinted entry script `index.html` loads; it changes with every UI build.
pub fn entry() -> Option<&'static str> {
    static ENTRY: LazyLock<Option<String>> = LazyLock::new(|| {
        let index = Assets::get("index.html")?;
        let html = std::str::from_utf8(&index.data).ok()?;
        // The module script is the only element with a `src`.
        let start = html.find("src=\"")? + 5;
        let len = html[start..].find('"')?;
        Some(html[start..start + len].to_owned())
    });
    ENTRY.as_deref()
}

fn backend(path: &str) -> bool {
    if addon_configure_page(path) {
        return false;
    }
    BACKEND.iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// The addon configure page (`/adapters/addon/{token}/configure`, #316) is a UI route: the
/// rest of `/adapters` belongs to the backend, but Stremio opens this one in a browser
/// while the user installs the addon, so the SPA answers it. Everything below it (the
/// profile list and the pick) stays with the backend.
fn addon_configure_page(path: &str) -> bool {
    let path = path.strip_suffix('/').unwrap_or(path);
    path.strip_prefix("/adapters/addon/")
        .and_then(|rest| rest.strip_suffix("/configure"))
        .is_some_and(|token| !token.is_empty() && !token.contains('/'))
}

/// Whether the request comes from a `WebDAV` client rather than a browser: it sends Basic
/// credentials and does not ask for HTML. Altmount's old mount paths (`/movies/x.mkv`)
/// share the root with the UI's routes, so such a client must reach `WebDAV` and not
/// get `index.html` for a path the UI does not own (#620).
fn webdav_client(headers: &HeaderMap) -> bool {
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.get(..6)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("basic "))
        });
    let html = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.to_ascii_lowercase().contains("text/html"));
    basic && !html
}

/// The type a file is served as. A web app manifest needs its own type before a browser offers
/// "Add to Home Screen"; the guessed one for `.webmanifest` varies with the guessing table.
fn mime_for(name: &str, guessed: &str) -> String {
    if name.ends_with(".webmanifest") {
        "application/manifest+json".to_owned()
    } else {
        guessed.to_owned()
    }
}

/// The page the UI is served as under the URL base `base` (without a trailing slash; empty
/// at the root). The build refers to its files as `./…`, which a page at a deep route
/// would resolve against its own path, so they become absolute under the base; the
/// `neodysk-base` meta tag tells the UI where the API and its routes live.
fn page(html: &[u8], base: &str) -> Vec<u8> {
    let Ok(html) = std::str::from_utf8(html) else {
        return html.to_vec();
    };
    html.replace("\"./", &format!("\"{base}/"))
        .replace(
            "name=\"neodysk-base\" content=\"/\"",
            &format!("name=\"neodysk-base\" content=\"{base}/\""),
        )
        .into_bytes()
}

/// Answers UI requests; passes everything else on.
pub async fn serve(request: Request, next: Next) -> Response {
    let base = request
        .extensions()
        .get::<UrlBase>()
        .map_or_else(String::new, |b| b.0.clone());
    let method = request.method();
    let path = request.uri().path();
    if (method != Method::GET && method != Method::HEAD)
        || backend(path)
        || path.contains("/stream/")
    {
        return next.run(request).await;
    }
    let name = path.trim_start_matches('/');
    let known = Assets::get(name).filter(|_| !name.is_empty());
    if known.is_none() && path != "/" && webdav_client(request.headers()) {
        return next.run(request).await;
    }
    let exists = known.is_some();
    let (file, cache) = match known {
        // Vite fingerprints everything under `assets/`.
        Some(file) if name.starts_with("assets/") => (file, "public, max-age=31536000, immutable"),
        Some(file) => (file, "no-cache"),
        None if name.starts_with("assets/") => return StatusCode::NOT_FOUND.into_response(),
        None => match Assets::get("index.html") {
            Some(file) => (file, "no-cache"),
            None => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    // An unknown path gets the page, whatever its name ends in.
    let mime = if exists {
        mime_for(name, file.metadata.mimetype())
    } else {
        file.metadata.mimetype().to_owned()
    };
    let data = if mime.starts_with("text/html") {
        page(&file.data, &base)
    } else {
        file.data.into_owned()
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, mime.as_str()),
            (header::CACHE_CONTROL, cache),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "same-origin"),
        ],
        data,
    )
        .into_response();
    if mime.starts_with("text/html") {
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    response
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};

    const INDEX: &str = "<head><link rel=\"icon\" href=\"./logo.svg\">\
        <link rel=\"manifest\" href=\"./manifest.webmanifest\">\
        <link rel=\"apple-touch-icon\" href=\"./apple-touch-icon.png\">\
        <meta name=\"neodysk-base\" content=\"/\">\
        <script type=\"module\" src=\"./assets/index-a1.js\"></script></head>";

    #[test]
    fn the_page_points_its_files_and_the_ui_at_the_base() {
        let root = String::from_utf8(super::page(INDEX.as_bytes(), "")).unwrap();
        assert!(
            root.contains("href=\"/logo.svg\"") && root.contains("src=\"/assets/index-a1.js\"")
        );
        assert!(root.contains("content=\"/\""));
        let under = String::from_utf8(super::page(INDEX.as_bytes(), "/neodysk")).unwrap();
        assert!(under.contains("href=\"/neodysk/logo.svg\""), "{under}");
        assert!(
            under.contains("src=\"/neodysk/assets/index-a1.js\""),
            "{under}"
        );
        assert!(
            under.contains("name=\"neodysk-base\" content=\"/neodysk/\""),
            "{under}"
        );
        assert!(!under.contains("\"./"), "{under}");
    }

    #[test]
    fn the_install_links_carry_the_base() {
        // #797: under a subfolder the manifest and the home screen icon must load from it,
        // or the browser offers no install, or installs a page that opens outside the base.
        let under = String::from_utf8(super::page(INDEX.as_bytes(), "/neodysk")).unwrap();
        assert!(
            under.contains("rel=\"manifest\" href=\"/neodysk/manifest.webmanifest\""),
            "{under}"
        );
        assert!(
            under.contains("rel=\"apple-touch-icon\" href=\"/neodysk/apple-touch-icon.png\""),
            "{under}"
        );
        let root = String::from_utf8(super::page(INDEX.as_bytes(), "")).unwrap();
        assert!(root.contains("href=\"/manifest.webmanifest\""), "{root}");
    }

    #[test]
    fn a_web_app_manifest_is_served_with_its_own_type() {
        assert_eq!(
            super::mime_for("manifest.webmanifest", "text/plain"),
            "application/manifest+json"
        );
        assert_eq!(
            super::mime_for("logo.svg", "image/svg+xml"),
            "image/svg+xml"
        );
    }

    #[test]
    fn webdav_client_distinguishes_dav_basic_from_browsers() {
        let mut headers = HeaderMap::new();
        assert!(!super::webdav_client(&headers), "no credentials: a browser");
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic eDp5"),
        );
        assert!(
            super::webdav_client(&headers),
            "Basic without Accept: a DAV client"
        );
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        assert!(super::webdav_client(&headers));
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_static("Text/HTML,application/xhtml+xml"),
        );
        assert!(!super::webdav_client(&headers), "a browser asks for HTML");
        headers.remove(header::ACCEPT);
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("basic eDp5"),
        );
        assert!(
            super::webdav_client(&headers),
            "the scheme is case-insensitive"
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer token"),
        );
        assert!(!super::webdav_client(&headers));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bas"));
        assert!(
            !super::webdav_client(&headers),
            "a short value is not Basic"
        );
    }

    #[test]
    fn backend_prefixes_match_whole_segments() {
        assert!(super::backend("/api"));
        assert!(super::backend("/sabnzbd/api"));
        assert!(super::backend("/adapters/addon/tok/manifest.json"));
        assert!(super::backend("/adapters/newznab/tok/api"));
        assert!(super::backend("/content/tv/x.mkv"));
        assert!(super::backend("/auth/oidc/callback"));
        assert!(!super::backend("/apifoo"));
        assert!(!super::backend("/adaptersfoo"));
        assert!(!super::backend("/"));
        assert!(!super::backend("/queue"));
    }

    #[test]
    fn only_the_addon_configure_page_falls_through_to_the_spa() {
        // #316: Stremio opens the page in a browser, so the SPA owns this one path.
        assert!(!super::backend("/adapters/addon/tok/configure"));
        assert!(!super::backend("/adapters/addon/tok/configure/"));
        // Its data routes and every other adapter route stay with the backend.
        assert!(super::backend("/adapters/addon/tok/configure/profiles"));
        assert!(super::backend("/adapters/addon/tok/configure/selection"));
        assert!(super::backend("/adapters/addon/tok/manifest.json"));
        assert!(super::backend("/adapters/addon//configure"));
    }
}
