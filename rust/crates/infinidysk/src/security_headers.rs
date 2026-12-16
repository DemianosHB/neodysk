//! #829: baseline HTTP security headers on every response, so the app is safe without a
//! hardened reverse proxy. `network.security_headers` picks `off`, `baseline` or `strict`,
//! read per request, so a change applies at once.
//!
//! A header the route already set stays (the UI's own `Content-Security-Policy`). The
//! document headers (`Content-Security-Policy`, `X-Frame-Options`) go only on HTML and JSON
//! answers: a media stream, a `WebDAV` listing and the SAB API are read by players and Arr
//! apps, not framed by a page, and a policy there could only get in their way.
//! `Strict-Transport-Security` is sent only when the request itself came in over TLS.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use infinidysk_config::{ConfigStore, SecurityHeaders};
use tokio::sync::RwLock;

/// For a JSON answer: nothing may be loaded or framed.
const API_CSP: &str = "default-src 'none'; frame-ancestors 'none'; base-uri 'none'";
const PERMISSIONS: &str = "camera=(), microphone=(), geolocation=(), payment=(), usb=()";
const HSTS: &str = "max-age=31536000; includeSubDomains";
const HSTS_PRELOAD: &str = "max-age=31536000; includeSubDomains; preload";

/// Adds the headers [`SecurityHeaders`] asks for to the response of `next`.
pub async fn apply(
    State(config): State<Arc<RwLock<ConfigStore>>>,
    request: Request,
    next: Next,
) -> Response {
    // Decided before the route runs: the request is gone afterwards.
    let guard = config.read().await;
    let settings = guard.settings();
    let mode = settings.network.security_headers;
    let https = mode != SecurityHeaders::Off
        && infinidysk_auth::https_request(settings, request.headers(), request.extensions());
    drop(guard);
    let sab = request.uri().path().ends_with("/api");
    let mut response = next.run(request).await;
    if mode != SecurityHeaders::Off {
        add(response.headers_mut(), mode, https, sab);
    }
    response
}

fn add(headers: &mut HeaderMap, mode: SecurityHeaders, https: bool, sab: bool) {
    let mut put = |name: header::HeaderName, value: &'static str| {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    };
    put(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    put(header::REFERRER_POLICY, "strict-origin-when-cross-origin");
    put(
        header::HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin",
    );
    put(
        header::HeaderName::from_static("permissions-policy"),
        PERMISSIONS,
    );
    if https {
        put(
            header::STRICT_TRANSPORT_SECURITY,
            if mode == SecurityHeaders::Strict {
                HSTS_PRELOAD
            } else {
                HSTS
            },
        );
    }
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let html = kind.starts_with("text/html");
    let json = kind.starts_with("application/json") && !sab;
    if html || json {
        let mut put = |name: header::HeaderName, value: &'static str| {
            headers
                .entry(name)
                .or_insert(HeaderValue::from_static(value));
        };
        put(header::CONTENT_SECURITY_POLICY, API_CSP);
        put(header::X_FRAME_OPTIONS, "DENY");
        if mode == SecurityHeaders::Strict {
            put(
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(kind: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_str(kind).unwrap());
        h
    }

    fn has(h: &HeaderMap, name: &str) -> bool {
        h.contains_key(name)
    }

    #[test]
    fn every_answer_gets_the_baseline_and_documents_get_a_policy() {
        let mut h = headers("application/json");
        add(&mut h, SecurityHeaders::Baseline, false, false);
        for name in [
            "x-content-type-options",
            "referrer-policy",
            "cross-origin-opener-policy",
            "permissions-policy",
            "content-security-policy",
            "x-frame-options",
        ] {
            assert!(has(&h, name), "{name}");
        }
        assert!(!has(&h, "strict-transport-security"));
        assert!(!has(&h, "cross-origin-resource-policy"));
    }

    #[test]
    fn streams_and_the_sab_api_get_no_document_policy() {
        let mut video = headers("video/x-matroska");
        add(&mut video, SecurityHeaders::Strict, false, false);
        assert!(has(&video, "x-content-type-options"));
        for name in [
            "content-security-policy",
            "x-frame-options",
            "cross-origin-resource-policy",
        ] {
            assert!(!has(&video, name), "{name}");
        }
        let mut sab = headers("application/json");
        add(&mut sab, SecurityHeaders::Baseline, false, true);
        assert!(!has(&sab, "content-security-policy"));
        let mut none = HeaderMap::new();
        add(&mut none, SecurityHeaders::Baseline, false, false);
        assert!(!has(&none, "x-frame-options"));
    }

    #[test]
    fn hsts_is_only_for_tls_and_strict_adds_preload_and_corp() {
        let mut plain = headers("text/html");
        add(&mut plain, SecurityHeaders::Baseline, false, false);
        assert!(!has(&plain, "strict-transport-security"));
        let mut tls = headers("text/html");
        add(&mut tls, SecurityHeaders::Baseline, true, false);
        assert_eq!(tls["strict-transport-security"], HSTS);
        let mut strict = headers("text/html");
        add(&mut strict, SecurityHeaders::Strict, true, false);
        assert_eq!(strict["strict-transport-security"], HSTS_PRELOAD);
        assert_eq!(strict["cross-origin-resource-policy"], "same-origin");
    }

    #[test]
    fn a_header_the_route_set_stays() {
        let mut h = headers("text/html");
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'self'"),
        );
        h.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
        add(&mut h, SecurityHeaders::Baseline, false, false);
        assert_eq!(h["content-security-policy"], "default-src 'self'");
        assert_eq!(h["referrer-policy"], "same-origin");
    }
}
