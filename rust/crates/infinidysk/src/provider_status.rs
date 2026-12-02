//! Provider connection checks: a one-off login with unsaved settings, and whether each
//! configured provider can connect right now.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use infinidysk_nntp::{Connection, Error as NntpError};
use serde::Serialize;
use utoipa::ToSchema;

use crate::admin::{Admin, ApiError, Fail};
use crate::app;
use crate::config;

/// A check gives up after this long in total, whatever each step's own timeout.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Serialize, ToSchema)]
pub struct ProviderCheck {
    /// Why the server could not be reached or refused the login; absent when it worked.
    error: Option<String>,
}

/// Opens one connection with a provider's settings, saved or not, and logs in. A masked
/// password is the saved password of the provider with the same id.
#[utoipa::path(post, path = "/api/v1/providers/check", tag = "settings", request_body = config::Provider,
    responses((status = 200, body = ProviderCheck), (status = 400, body = ApiError)))]
pub async fn post_provider_check(
    State(admin): State<Arc<Admin>>,
    Json(mut provider): Json<config::Provider>,
) -> Result<Json<ProviderCheck>, Fail> {
    let saved = admin
        .config
        .read()
        .await
        .settings()
        .providers
        .iter()
        .find(|p| p.id == provider.id)
        .map(|p| p.password.clone());
    restore_masked(&mut provider, saved.as_ref())?;
    connect_check(provider).await.map(Json)
}

/// Replaces a masked password with the saved one; a mask without a saved provider is a bad request.
fn restore_masked(
    provider: &mut config::Provider,
    saved: Option<&config::Secret>,
) -> Result<(), Fail> {
    if provider.password.0 == config::MASK {
        let saved =
            saved.ok_or_else(|| Fail::Bad("no saved password for this provider".to_owned()))?;
        provider.password.restore(saved);
    }
    Ok(())
}

/// Validates the settings and tries one login within [`CHECK_TIMEOUT`].
async fn connect_check(mut provider: config::Provider) -> Result<ProviderCheck, Fail> {
    provider
        .resolve()
        .map_err(|error| Fail::Bad(error.to_string()))?;
    let endpoint = app::endpoint(&provider).map_err(|error| Fail::Bad(error.connect_problem()))?;
    let result = tokio::time::timeout(CHECK_TIMEOUT, Connection::connect(&endpoint))
        .await
        .unwrap_or(Err(NntpError::Timeout));
    Ok(match result {
        Ok(_) => ProviderCheck { error: None },
        Err(error) => {
            tracing::warn!(provider = %provider.name, reason = %error, "provider connection check failed");
            ProviderCheck {
                error: Some(error.connect_problem()),
            }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    /// A connection opened and the last connect did not fail.
    Connected,
    /// Nothing has needed a connection since the provider was saved.
    Waiting,
    /// Requests failed and the circuit breaker paused the provider.
    Paused,
    /// No connection could be opened.
    Failing,
}

#[derive(Serialize, ToSchema)]
pub struct ProviderStatus {
    /// The provider's settings id.
    id: String,
    state: ConnectionState,
    /// Why connecting fails, when `failing`.
    error: Option<String>,
    /// Pause left, when `paused`.
    open_for_ms: Option<u64>,
}

/// Connection state of each enabled provider.
#[utoipa::path(get, path = "/api/v1/providers/status", tag = "settings",
    responses((status = 200, body = Vec<ProviderStatus>)))]
pub async fn get_provider_status(State(admin): State<Arc<Admin>>) -> Json<Vec<ProviderStatus>> {
    Json(
        admin
            .client
            .stats()
            .into_iter()
            .map(|p| status_of(p.key, p.connect_error, p.open_for, p.connected))
            .collect(),
    )
}

/// Maps one provider's pool state onto its API status; `failing` outranks `paused`.
fn status_of(
    key: String,
    connect_error: Option<Arc<str>>,
    open_for: Option<Duration>,
    connected: bool,
) -> ProviderStatus {
    let state = if connect_error.is_some() {
        ConnectionState::Failing
    } else if open_for.is_some() {
        ConnectionState::Paused
    } else if connected {
        ConnectionState::Connected
    } else {
        ConnectionState::Waiting
    };
    ProviderStatus {
        id: key,
        state,
        error: connect_error.map(|e| e.to_string()),
        open_for_ms: open_for.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> config::Provider {
        config::Provider {
            hostname: "127.0.0.1".to_owned(),
            tls: false,
            ..config::Provider::default()
        }
    }

    #[test]
    fn status_mapping_prefers_failing_then_paused_then_connected_then_waiting() {
        let s = status_of(
            "k".into(),
            Some("boom".into()),
            Some(Duration::from_secs(30)),
            true,
        );
        assert_eq!(s.state, ConnectionState::Failing);
        assert_eq!(s.error.as_deref(), Some("boom"));

        let s = status_of("k".into(), None, Some(Duration::from_secs(30)), true);
        assert_eq!(s.state, ConnectionState::Paused);
        assert_eq!(s.open_for_ms, Some(30_000));
        assert_eq!(s.error, None);

        let s = status_of("k".into(), None, None, true);
        assert_eq!(s.state, ConnectionState::Connected);

        let s = status_of("k".into(), None, None, false);
        assert_eq!(s.state, ConnectionState::Waiting);
        assert_eq!(s.open_for_ms, None);
        assert_eq!(s.id, "k");
    }

    #[test]
    fn masked_password_is_restored_from_the_saved_provider_only() {
        let mut p = provider();
        p.password = config::Secret(config::MASK.to_owned());
        let saved = config::Secret("real".to_owned());

        assert!(restore_masked(&mut p, Some(&saved)).is_ok());
        assert_eq!(p.password.0, "real");

        let mut p = provider();
        p.password = config::Secret(config::MASK.to_owned());
        assert!(matches!(restore_masked(&mut p, None), Err(Fail::Bad(_))));

        let mut p = provider();
        p.password = config::Secret("typed".to_owned());
        assert!(restore_masked(&mut p, None).is_ok());
        assert_eq!(p.password.0, "typed");
    }

    #[tokio::test]
    async fn check_succeeds_against_a_loopback_server() {
        let server = infinidysk_testkit::LoopbackServer::start([]).await.unwrap();
        let mut p = provider();
        p.port = server.addr().port();
        assert!(matches!(connect_check(p).await, Ok(check) if check.error.is_none()));
    }

    #[tokio::test]
    async fn check_reports_a_refused_port_as_an_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut p = provider();
        p.port = port;
        assert!(matches!(connect_check(p).await, Ok(check) if check.error.is_some()));
    }

    #[tokio::test]
    async fn check_rejects_invalid_settings_before_any_network_io() {
        let mut p = provider();
        p.port = 1;
        p.pipeline_depth = 0;
        assert!(matches!(connect_check(p).await, Err(Fail::Bad(_))));
    }

    /// A server that accepts the TCP connection but never sends the NNTP greeting must hit
    /// [`CHECK_TIMEOUT`]; paused time makes the 15 s wait instant.
    #[tokio::test(start_paused = true)]
    async fn check_times_out_when_the_server_never_greets() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = socket;
                    std::future::pending::<()>().await;
                });
            }
        });
        let mut p = provider();
        p.port = port;
        assert!(matches!(connect_check(p).await, Ok(check) if check.error.is_some()));
    }
}
