//! Settings-coupled search helpers that stay in the binary: the `Settings` →
//! `SearchSettings`/`SearchService` mapping, and the coalesced NZB fetch used by the
//! forkapi search routes through the `ForkContext` seam. The routes themselves live in
//! `infinidysk_forkapi::search` (#73).

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use infinidysk_forkapi::NzbFetchRequest;
use infinidysk_profiles::resolvers::ResolverConfig;
use infinidysk_profiles::{Resolvers, SearchService, SearchSettings};

use crate::config::Settings;
use crate::nzb_fetch::{FetchError, FetchKey, NzbFetchCoalescer};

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
        result_cache_seconds: s.search.effective_result_cache_seconds(),
        require_access_tokens: s.addon.require_access_tokens,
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

/// Coalesced, bounded NZB fetch from a source indexer (v1 `NzbProxyController.Get`),
/// called by the forkapi search routes through [`crate::forkctx`].
pub(crate) async fn fetch_nzb(
    coalescer: &Arc<NzbFetchCoalescer>,
    req: &NzbFetchRequest,
    policy: crate::fetch::Policy,
    indexer_host: Option<String>,
    ct: &CancellationToken,
    timeout: std::time::Duration,
    warn_oversized: bool,
) -> Result<Option<Vec<u8>>, FetchError> {
    let key = FetchKey {
        url: req.url.clone(),
        proxy_url: req.proxy_url.clone(),
        skip_tls_verification: req.skip_tls_verification,
    };
    let req = req.clone();
    coalescer
        .get_or_fetch(key, ct, move |hard| async move {
            crate::fetch::get_indexer_nzb(
                &crate::fetch::IndexerNzb {
                    url: &req.url,
                    user_agent: &req.user_agent,
                    skip_tls_verification: req.skip_tls_verification,
                    proxy: Some(req.proxy_url.as_str()),
                    policy: &policy,
                    indexer_host: indexer_host.as_deref(),
                    timeout,
                    warn_oversized,
                },
                &hard,
            )
            .await
        })
        .await
        .map(|opt| opt.map(|arc| arc.as_ref().clone()))
}
