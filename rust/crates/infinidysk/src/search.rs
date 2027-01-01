//! Settings-coupled search helpers that stay in the binary: the `Settings` →
//! `SearchSettings`/`SearchService` mapping, and the coalesced NZB fetch used by the
//! forkapi search routes through the `ForkContext` seam. The routes themselves live in
//! `infinidysk_forkapi::search` (#73).

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use infinidysk_forkapi::NzbFetchRequest;
use infinidysk_forkapi::NzbMiss;
use infinidysk_profiles::health;
use infinidysk_profiles::hits::HitType;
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

/// Downloads one NZB from `indexer` and counts the download hit when it arrived.
///
/// This runs inside the coalesced fetch, so a hit is one transfer the indexer served: a
/// caller that joins the transfer or reads the cache adds none, and one that gives up
/// before the transfer ends does not hide it.
pub(crate) async fn transfer_nzb(
    search: &SearchService,
    indexer: &str,
    nzb: &crate::fetch::IndexerNzb<'_>,
    cancel: &CancellationToken,
) -> Result<Option<Vec<u8>>, FetchError> {
    let fetched = crate::fetch::get_indexer_nzb(nzb, cancel).await;
    if matches!(fetched, Ok(Some(_))) {
        search
            .hit_tracker()
            .record(indexer, HitType::Download, jiff::Timestamp::now())
            .await;
    }
    match &fetched {
        Ok(Some(_)) => search.indexer_health().downloaded(indexer),
        Err(FetchError::Failed(miss @ (NzbMiss::TimedOut | NzbMiss::Transport))) => {
            let reason = match miss {
                NzbMiss::TimedOut => "it did not send an NZB in time",
                _ => "an NZB download from it failed",
            };
            search.indexer_health().failed(
                indexer,
                None,
                health::Failure::Temporary(reason.to_owned()),
                jiff::Timestamp::now(),
            );
        }
        _ => {}
    }
    fetched
}

/// Coalesced, bounded NZB fetch from a source indexer (v1 `NzbProxyController.Get`),
/// called by the forkapi search routes through [`crate::forkctx`]. Counts the download
/// hit itself (see [`transfer_nzb`]), so no caller records one.
#[expect(
    clippy::too_many_arguments,
    reason = "the fetch's context: tracker, coalescer, request, policy, host, token, limits"
)]
pub(crate) async fn fetch_nzb(
    search: Arc<SearchService>,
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
            transfer_nzb(
                &search,
                &req.indexer_name,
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
