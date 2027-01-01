//! `POST /api/v1/indexers/test`: whether a Newznab indexer, saved or not, answers and
//! accepts its key, before the user relies on a search finding nothing (#1133).

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use infinidysk_indexer::Error;
use infinidysk_indexer::client::NewznabClient;
use infinidysk_indexer::models::{ConnectionDetails, IndexerConfig};
use serde::Serialize;
use utoipa::ToSchema;

use super::{Admin, ApiError, Fail};
use crate::config;

/// What the test found.
#[derive(Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum IndexerOutcome {
    Ok,
    /// No connection: the name does not resolve, the port is closed or TLS failed.
    Unreachable,
    TimedOut,
    KeyRefused,
    /// Something answered, but not like a Newznab API.
    NotNewznab,
    /// The indexer answered with another error, such as a used-up request limit.
    Failed,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct IndexerTest {
    outcome: IndexerOutcome,
    /// The address answered.
    reachable: bool,
    /// Null when the answer did not say.
    #[schema(required = true)]
    key_accepted: Option<bool>,
    /// The indexer's own words or the HTTP status, without the URL and the key.
    #[schema(required = true)]
    detail: Option<String>,
}

fn verdict(
    outcome: IndexerOutcome,
    reachable: bool,
    key_accepted: Option<bool>,
    detail: Option<String>,
) -> IndexerTest {
    IndexerTest {
        outcome,
        reachable,
        key_accepted,
        detail,
    }
}

/// `t=caps` often works without a valid key, so one search with `limit=1` asks about the key.
async fn probe(client: &NewznabClient, ct: &tokio_util::sync::CancellationToken) -> IndexerTest {
    use IndexerOutcome::{Failed, KeyRefused, NotNewznab, Ok as Passed, TimedOut, Unreachable};

    let caps = match client.test(ct).await {
        Err(Error::Timeout(_)) => return verdict(TimedOut, false, None, None),
        Err(Error::Transport | Error::HttpClient) => {
            return verdict(Unreachable, false, None, None);
        }
        other => other.unwrap_or(false),
    };
    match client.search("test", 1, ct).await {
        Ok(_) if caps => verdict(Passed, true, Some(true), None),
        Ok(_) | Err(Error::Format { .. }) => verdict(NotNewznab, true, None, None),
        Err(Error::Status(status)) if matches!(status.as_u16(), 401 | 403) => verdict(
            KeyRefused,
            true,
            Some(false),
            Some(format!("HTTP {status}")),
        ),
        // Newznab codes 100 to 199 are about the account and its key.
        Err(Error::Indexer {
            code: Some(100..200),
            message,
        }) => verdict(KeyRefused, true, Some(false), Some(message)),
        Err(Error::Refused {
            status,
            code: 100..200,
        }) => verdict(
            KeyRefused,
            true,
            Some(false),
            Some(format!("HTTP {status}")),
        ),
        Err(Error::Timeout(_)) => verdict(TimedOut, true, None, None),
        Err(error) => verdict(Failed, true, None, Some(error.to_string())),
    }
}

/// Checks that an indexer, saved or not, answers and accepts its key. A masked key is the
/// saved key of the indexer with the same name.
#[utoipa::path(post, path = "/api/v1/indexers/test", tag = "settings",
    request_body = ConnectionDetails,
    responses((status = 200, body = IndexerTest), (status = 400, body = ApiError)))]
pub(super) async fn post_indexer_test(
    State(admin): State<Arc<Admin>>,
    Json(mut indexer): Json<ConnectionDetails>,
) -> Result<Json<IndexerTest>, Fail> {
    if !(indexer.url.starts_with("http://") || indexer.url.starts_with("https://")) {
        return Err(Fail::Bad("A http(s) indexer URL is required".to_owned()));
    }
    let store = admin.config.read().await;
    let settings = store.settings();
    let indexers: IndexerConfig = settings.indexers.clone();
    let default_agent = settings.search.search_user_agent.clone();
    drop(store);
    if indexer.api_key == config::MASK {
        indexer.api_key = indexers
            .indexers
            .iter()
            // An account's password goes only where it was saved for.
            .find(|x| match indexer.account() {
                Some(account) => x.url == indexer.url && x.account() == Some(account),
                None => x.name == indexer.name,
            })
            .map(|x| x.api_key.clone())
            .ok_or_else(|| Fail::Bad("no saved API key for this indexer".to_owned()))?;
    }
    let agent = IndexerConfig::per_indexer_search_user_agent(&indexer).unwrap_or(default_agent);
    let proxy = indexer
        .proxy_url
        .clone()
        .filter(|p| !p.trim().is_empty())
        .or_else(|| indexers.proxy_url.clone().filter(|p| !p.trim().is_empty()));
    let client = NewznabClient::with_options(
        indexer.url.trim(),
        &indexer.api_key,
        indexers.effective_max_response_bytes(&indexer),
        &agent,
        Duration::from_secs(indexers.effective_timeout_seconds(&indexer)),
        indexer.skip_tls_verification,
    )
    .map_err(|error| Fail::Bad(error.to_string()))?
    .with_proxy(proxy)
    .with_account(indexer.url.trim(), indexer.account());
    let mut found = probe(&client, &admin.cancel.child_token()).await;
    if !indexer.api_key.is_empty() {
        found.detail = found
            .detail
            .map(|d| d.replace(&indexer.api_key, "[REDACTED]"));
    }
    if !matches!(found.outcome, IndexerOutcome::Ok) {
        tracing::warn!(indexer = %indexer.name, reachable = found.reachable, "indexer connection test failed");
    }
    Ok(Json(found))
}
