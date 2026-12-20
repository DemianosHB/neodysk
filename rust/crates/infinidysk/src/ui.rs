//! The embedded web UI. Browsers `GET` it from any path the APIs and `WebDAV` do not own;
//! unknown paths get `index.html` so client-side routes survive a reload.

use axum::body::Bytes;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use flate2::Compression;
use flate2::write::GzEncoder;
use infinidysk_core::url::UrlBase;
use rust_embed::RustEmbed;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::{LazyLock, Mutex, PoisonError};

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
    let embedded = file.metadata.sha256_hash();
    let (data, hash) = served(file.data, embedded, mime.starts_with("text/html"), &base);
    asset(data, hash, &mime, cache, request.headers()).await
}

/// The bytes a file answers with and the hash the gzip cache keys on. HTML goes through
/// `page()` for the URL base first, so a page under a subfolder never reuses the root
/// page's compressed copy; everything else is served as embedded.
fn served(
    data: Cow<'static, [u8]>,
    embedded: [u8; 32],
    html: bool,
    base: &str,
) -> (Cow<'static, [u8]>, [u8; 32]) {
    if !html {
        return (data, embedded);
    }
    let data = page(&data, base);
    let digest = Sha256::digest(&data);
    let mut hash = [0_u8; 32];
    hash.copy_from_slice(&digest);
    (Cow::Owned(data), hash)
}

/// One embedded file, gzipped when the browser accepts gzip and gzip makes it smaller.
/// Only this middleware's own files come through here, so `WebDAV`, streams, SSE and the
/// API stay uncompressed.
async fn asset(
    data: Cow<'static, [u8]>,
    hash: [u8; 32],
    mime: &str,
    cache: &'static str,
    headers: &HeaderMap,
) -> Response {
    let compressible = compressible(mime);
    let gzipped = if compressible && accepts_gzip(headers) {
        gzip_cached(&data, hash).await
    } else {
        None
    };
    let body = match &gzipped {
        Some(body) => axum::body::Body::from(body.clone()),
        None => match data {
            Cow::Borrowed(bytes) => axum::body::Body::from(bytes),
            Cow::Owned(bytes) => axum::body::Body::from(bytes),
        },
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, cache),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "same-origin"),
        ],
        body,
    )
        .into_response();
    if compressible {
        let headers = response.headers_mut();
        // A shared cache must not hand a gzipped copy to a client that refused gzip.
        headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
        if gzipped.is_some() {
            headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
    }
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

/// Text the UI build emits. Fonts and images are compressed formats already.
fn compressible(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or(mime).trim();
    essence.starts_with("text/")
        || matches!(
            essence,
            "application/javascript"
                | "application/json"
                | "application/manifest+json"
                | "application/wasm"
                | "image/svg+xml"
        )
}

/// `Accept-Encoding` names `gzip` (or `*`) with a nonzero `q`.
fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut star = false;
    for coding in headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
    {
        let mut parts = coding.split(';');
        let name = parts.next().unwrap_or_default().trim();
        let allowed = parts
            .filter_map(|p| {
                let p = p.trim();
                // Parameter names are case-insensitive: `Q=0` refuses gzip too.
                (p.len() >= 2 && p[..2].eq_ignore_ascii_case("q=")).then(|| &p[2..])
            })
            .all(|q| q.trim().parse::<f32>().is_ok_and(|q| q > 0.0));
        if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
            return allowed;
        }
        if name == "*" {
            star = allowed;
        }
    }
    star
}

/// The gzipped copy of a file content, made once per content and kept for the life of
/// the process. The map holds one entry per UI file and URL base, so it stays small.
// ponytail: gzip only, since `flate2` is already here and every browser takes it. (#353)
// Brotli or zstd would save another ~15% on the entry script; the upgrade path is a
// precompressed build step.
async fn gzip_cached(data: &[u8], hash: [u8; 32]) -> Option<Bytes> {
    static CACHE: LazyLock<Mutex<HashMap<[u8; 32], Option<Bytes>>>> = LazyLock::new(Mutex::default);
    let cached = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&hash)
        .cloned();
    if let Some(body) = cached {
        return body;
    }
    // One copy per content, on the first request only. The compression runs off the async
    // executor, and the task stores its result itself, so the work is kept when this
    // request goes away while it runs. A task that panics stores nothing: the next
    // request tries again.
    let data = data.to_vec();
    tokio::task::spawn_blocking(move || {
        let body = gzip(&data);
        CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(hash, body.clone());
        body
    })
    .await
    .ok()?
}

/// `None` when gzip does not make the file smaller.
fn gzip(data: &[u8]) -> Option<Bytes> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(data.len() / 3), Compression::best());
    encoder.write_all(data).ok()?;
    let body = encoder.finish().ok()?;
    (body.len() < data.len()).then(|| Bytes::from(body))
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};
    use flate2::read::GzDecoder;
    use std::borrow::Cow;
    use std::io::Read as _;

    fn accept(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(value));
        headers
    }

    async fn body_of(response: axum::response::Response) -> (HeaderMap, Vec<u8>) {
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        (headers, body)
    }

    fn inflate(body: &[u8]) -> Vec<u8> {
        let mut inflated = Vec::new();
        GzDecoder::new(body).read_to_end(&mut inflated).unwrap();
        inflated
    }

    #[tokio::test]
    async fn script_is_gzipped_only_when_the_browser_asks() {
        let script: Vec<u8> = (0..4_000)
            .flat_map(|i| format!("export const v{i} = {i};\n").into_bytes())
            .collect();
        let response = |headers: HeaderMap| {
            let script = script.clone();
            async move {
                let response = super::asset(
                    script.into(),
                    [7; 32],
                    "text/javascript",
                    "public, max-age=31536000, immutable",
                    &headers,
                )
                .await;
                body_of(response).await
            }
        };

        for accepted in ["gzip, deflate, br, zstd", "x-gzip", "br;q=1, *;q=0.5"] {
            let (headers, body) = response(accept(accepted)).await;
            assert_eq!(headers[header::CONTENT_ENCODING], "gzip", "{accepted}");
            assert_eq!(headers[header::VARY], "accept-encoding", "{accepted}");
            assert!(body.len() < script.len() / 4, "{accepted}");
            assert_eq!(inflate(&body), script, "{accepted}");
        }

        for refused in ["identity", "br, gzip;q=0", "gzip;q=0.0, *", "gzip;Q=0"] {
            let (headers, body) = response(accept(refused)).await;
            assert!(headers.get(header::CONTENT_ENCODING).is_none(), "{refused}");
            assert_eq!(headers[header::VARY], "accept-encoding", "{refused}");
            assert_eq!(body, script, "{refused}");
        }
        let (headers, body) = response(HeaderMap::new()).await;
        assert!(headers.get(header::CONTENT_ENCODING).is_none());
        assert_eq!(body, script);
    }

    #[tokio::test]
    async fn fonts_and_images_go_out_as_they_are() {
        for (hash, mime, data) in [
            ([8; 32], "font/woff2", vec![0_u8; 8_000]),
            ([9; 32], "image/png", vec![1_u8; 8_000]),
        ] {
            let response =
                super::asset(data.clone().into(), hash, mime, "no-cache", &accept("gzip")).await;
            assert!(
                response.headers().get(header::CONTENT_ENCODING).is_none(),
                "{mime}"
            );
            assert!(response.headers().get(header::VARY).is_none(), "{mime}");
            let (_, body) = body_of(response).await;
            assert_eq!(body, data, "{mime}");
        }
    }

    #[tokio::test]
    async fn html_is_gzipped_after_the_base_transformation() {
        // Long enough that gzip clearly wins. Root first, then the subfolder: a cache
        // keyed on the embedded file alone would hand the subfolder the root page's
        // compressed copy, and the round trip below would fail.
        let html = INDEX.repeat(20);
        for base in ["", "/neodysk"] {
            let (data, hash) =
                super::served(Cow::Owned(html.clone().into_bytes()), [6; 32], true, base);
            let expected = data.to_vec();
            let response = super::asset(data, hash, "text/html", "no-cache", &accept("gzip")).await;
            let (headers, body) = body_of(response).await;
            assert_eq!(headers[header::CONTENT_ENCODING], "gzip", "{base}");
            assert_eq!(headers[header::VARY], "accept-encoding", "{base}");
            assert_eq!(
                headers[header::CONTENT_SECURITY_POLICY],
                super::CSP,
                "{base}"
            );
            assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY", "{base}");
            assert!(body.len() < expected.len(), "{base}");
            assert_eq!(inflate(&body), expected, "{base}");
            let page = String::from_utf8(expected).unwrap();
            if base.is_empty() {
                assert!(page.contains("src=\"/assets/index-a1.js\""), "{base}");
            } else {
                assert!(
                    page.contains("src=\"/neodysk/assets/index-a1.js\""),
                    "{base}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_embedded_dist_round_trips_through_gzip() {
        // Every embedded file goes the way `serve()` sends it. CI runs this against the
        // placeholder page `build.rs` writes when no UI build exists, so the "at least
        // one file was gzipped" check only bites on a real `ui/dist`.
        let names: Vec<String> = super::Assets::iter().map(Cow::into_owned).collect();
        let mut gzipped = 0_usize;
        for name in &names {
            let Some(file) = super::Assets::get(name) else {
                continue;
            };
            let mime = super::mime_for(name, file.metadata.mimetype());
            let embedded = file.metadata.sha256_hash();
            let (data, hash) = super::served(
                file.data,
                embedded,
                mime.starts_with("text/html"),
                "/neodysk",
            );
            let expected = data.to_vec();
            let response = super::asset(data, hash, &mime, "no-cache", &accept("gzip")).await;
            let (headers, body) = body_of(response).await;
            assert_eq!(
                headers.get(header::VARY).is_some(),
                super::compressible(&mime),
                "{name}"
            );
            if headers.get(header::CONTENT_ENCODING).is_some() {
                assert_eq!(headers[header::CONTENT_ENCODING], "gzip", "{name}");
                assert!(body.len() < expected.len(), "{name}");
                assert_eq!(inflate(&body), expected, "{name}");
                gzipped += 1;
            } else {
                assert_eq!(body, expected, "{name}");
            }
        }
        // A real Vite build holds more than the single placeholder page.
        if names.len() > 1 {
            assert!(gzipped > 0, "no embedded file was gzipped");
        }
    }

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
