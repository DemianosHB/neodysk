//! Settings-coupled search helpers that stay in the binary: the `Settings` →
//! `SearchSettings`/`SearchService` mapping, and the coalesced NZB fetch used by the
//! forkapi search routes through the `ForkContext` seam. The routes themselves live in
//! `infinidysk_forkapi::search` (#73).

use std::sync::{Arc, Mutex, PoisonError};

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
        merge_identical_releases: s.search.merge_identical_releases,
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

/// Whether `body` looks like an NZB, plain or compressed, by its start alone.
fn is_nzb(body: &[u8]) -> bool {
    let head = &body[..body.len().min(4096)];
    head.starts_with(&[0x1F, 0x8B])
        || head.starts_with(b"BZh")
        || head.windows(4).any(|w| w.eq_ignore_ascii_case(b"<nzb"))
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
    // A download that outlives its indexer's settings says nothing about the new ones.
    let started = search.indexer_health().shown(indexer);
    let refusal = Mutex::new(None);
    let on_refusal = |status: u16, body: &[u8]| {
        *refusal.lock().unwrap_or_else(PoisonError::into_inner) =
            health::classify_download(status, infinidysk_indexer::error_code(body));
    };
    let fetched = crate::fetch::get_indexer_nzb(nzb, Some(&on_refusal), cancel).await;
    if matches!(fetched, Ok(Some(_))) {
        search
            .hit_tracker()
            .record(indexer, HitType::Download, jiff::Timestamp::now())
            .await;
    }
    let temporary = |reason: &str| Some(health::Failure::Temporary(reason.to_owned()));
    let failure = match &fetched {
        // Some indexers answer a download they refuse with an error document.
        // Only an NZB ends an outage: some indexers answer 200 with an error document or a
        // login page. The parse is kept for those, which are small.
        Ok(Some(body)) if is_nzb(body) => {
            search.indexer_health().downloaded(indexer, started);
            None
        }
        Ok(Some(body)) => match infinidysk_indexer::error_code(body) {
            Some(code) => health::classify_download(200, Some(code)),
            None => temporary("it sent something other than an NZB"),
        },
        Ok(None) => refusal.into_inner().unwrap_or_else(PoisonError::into_inner),
        Err(FetchError::Failed(NzbMiss::TimedOut)) => temporary("it did not send an NZB in time"),
        Err(FetchError::Failed(NzbMiss::Transport)) => temporary("an NZB download from it failed"),
        Err(_) => None,
    };
    if let Some(failure) = failure {
        search
            .indexer_health()
            .failed(indexer, started, failure, jiff::Timestamp::now());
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
