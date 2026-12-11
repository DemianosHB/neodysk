//! Settings-coupled search helpers that stay in the binary: the v1 `ApiKeyValidator`
//! gate (shared with the other fork routes via `forkctx`), the `Settings` →
//! `SearchSettings`/`SearchService` mapping, and the coalesced NZB fetch used by the
//! forkapi search routes through the `ForkContext` seam. The routes themselves live in
//! `infinidysk_forkapi::search` (#73).

use std::sync::Arc;

use axum::http::{Extensions, HeaderMap};
use reqwest::Url;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use infinidysk_core::redact;
use infinidysk_forkapi::NzbFetchRequest;
use infinidysk_forkapi::sab::same;
use infinidysk_indexer::http;
use infinidysk_profiles::resolvers::ResolverConfig;
use infinidysk_profiles::{Resolvers, SearchService, SearchSettings};

use crate::auth::Auth;
use crate::config::{ConfigStore, Settings};
use crate::nzb_fetch::{FetchError, FetchKey, MAX_RESPONSE_BYTES, NzbFetchCoalescer};

/// Builds the [`SearchSettings`] snapshot for the service from the app settings.
pub fn search_settings(s: &Settings) -> SearchSettings {
    SearchSettings {
        profiles: s.profiles.clone().normalized(),
        indexers: s.indexers.clone(),
        exclude_patterns_raw: s.search.exclude_patterns.clone(),
        search_user_agent: s.search.search_user_agent.clone(),
        user_agent: s.search.user_agent.clone(),
        watchtower_enabled: s.watchtower.enabled,
        warden_hide_dead: s.warden.hide_dead,
    }
}

fn resolver_config(s: &Settings) -> ResolverConfig {
    ResolverConfig {
        enabled: s.search.resolvers_enabled,
        ..Default::default()
    }
}

/// Builds the shared search service from the boot settings.
#[must_use]
pub fn service_from_settings(s: &Settings) -> SearchService {
    SearchService::new(search_settings(s), Resolvers::new(resolver_config(s)))
}

/// v1 `ApiKeyValidator`: exempt like the admin routes (`Auth::exempt`), session cookie /
/// admin key via `Auth::allowed`, or the SAB-style `apikey` query param / `X-Api-Key`
/// header matching `sab.api_key` or `auth.api_key`.
pub(crate) async fn api_key_allowed(
    config: &Arc<RwLock<ConfigStore>>,
    auth: &Arc<Auth>,
    headers: &HeaderMap,
    extensions: &Extensions,
    query: Option<&str>,
) -> bool {
    if auth.exempt(headers, extensions).await || auth.allowed(headers).await {
        return true;
    }
    let given = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| {
            query.and_then(|q| {
                q.split('&').find_map(|p| {
                    p.split_once('=')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("apikey"))
                        .map(|(_, v)| v.to_owned())
                })
            })
        });
    if let Some(given) = given {
        let (sab, admin) = {
            let store = config.read().await;
            let s = store.settings();
            let keys = (s.sab.api_key.0.clone(), s.auth.api_key.0.clone());
            drop(store);
            keys
        };
        if (!sab.is_empty() && same(given.as_bytes(), sab.as_bytes()))
            || (!admin.is_empty() && same(given.as_bytes(), admin.as_bytes()))
        {
            return true;
        }
    }
    false
}

/// Coalesced, bounded NZB fetch from a source indexer (v1 `NzbProxyController.Get`),
/// called by the forkapi search routes through [`crate::forkctx`].
pub(crate) async fn fetch_nzb(
    coalescer: &Arc<NzbFetchCoalescer>,
    req: &NzbFetchRequest,
    ct: &CancellationToken,
    timeout: std::time::Duration,
    warn_oversized: bool,
) -> Result<Option<Vec<u8>>, FetchError> {
    let skip_tls = req.skip_tls_verification;
    let key = FetchKey {
        url: req.url.clone(),
        proxy_url: req.proxy_url.clone(),
        skip_tls_verification: skip_tls,
    };
    let url = req.url.clone();
    let ua = req.user_agent.clone();
    let proxy = req.proxy_url.clone();
    coalescer
        .get_or_fetch(key, ct, move |hard| {
            let url = url.clone();
            let ua = ua.clone();
            let proxy = proxy.clone();
            async move {
                // v1: linked token with CancelAfter(FetchTimeout = 60s).
                let fetch_ct = CancellationToken::new();
                let link = hard.clone();
                let watcher = fetch_ct.clone();
                tokio::spawn(async move {
                    link.cancelled().await;
                    watcher.cancel();
                });
                let host = Url::parse(&url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_default();
                let client = http::build_client_with_proxy(skip_tls, &host, Some(proxy.as_str()))
                    .map_err(|_| FetchError::Failed)?;
                let resp = http::with_timeout(
                    timeout,
                    &fetch_ct,
                    http::get(&client, &url, &ua, &fetch_ct, 1),
                )
                .await
                .map_err(|e| match e {
                    infinidysk_indexer::Error::Cancelled => FetchError::Cancelled,
                    _ => FetchError::Failed,
                })?;
                if !resp.status().is_success() {
                    return Ok(None);
                }
                match http::read_bounded(resp, MAX_RESPONSE_BYTES).await {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(infinidysk_indexer::Error::TooLarge { max_bytes, .. }) => {
                        if warn_oversized {
                            warn!(
                                url = %redact::credentials(&url),
                                limit = max_bytes,
                                "NZB proxy rejected oversized response"
                            );
                        }
                        Ok(None)
                    }
                    Err(infinidysk_indexer::Error::Cancelled) => Err(FetchError::Cancelled),
                    Err(_) => Err(FetchError::Failed),
                }
            }
        })
        .await
        .map(|opt| opt.map(|arc| arc.as_ref().clone()))
}
