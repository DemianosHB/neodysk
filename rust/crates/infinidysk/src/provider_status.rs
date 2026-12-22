//! Provider connection checks: a one-off login with unsaved settings, and whether each
//! configured provider can connect right now, and a retry that ends a provider's pause.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use infinidysk_nntp::{Account, Connection, Error as NntpError, PauseKind, Paused};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::admin::{Admin, ApiError, Fail};
use crate::app;
use crate::config;

/// How long a login check waits for a free connection of its account.
const SLOT_TIMEOUT: Duration = Duration::from_secs(5);
/// The login of a check gives up after this long in total, whatever each step's timeout.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Serialize, ToSchema)]
pub struct ProviderCheck {
    /// Why the server could not be reached or refused the login; absent when it worked.
    error: Option<String>,
    /// The system's own words for `error`, where it leaves them out.
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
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
    let account = admin.live.accounts.of(&provider);
    connect_check(provider, &account).await.map(Json)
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
/// The login counts against the account's connection limit like every other connection.
async fn connect_check(
    mut provider: config::Provider,
    account: &Account,
) -> Result<ProviderCheck, Fail> {
    provider
        .resolve()
        .map_err(|error| Fail::Bad(error.to_string()))?;
    let endpoint = app::endpoint(&provider).map_err(|error| Fail::Bad(error.connect_problem()))?;
    let Ok(_slot) = tokio::time::timeout(SLOT_TIMEOUT, account.acquire()).await else {
        return Ok(ProviderCheck {
            error: Some(
                "Every connection of this account is in use; try again when less is running."
                    .to_owned(),
            ),
            detail: None,
        });
    };
    let result = tokio::time::timeout(CHECK_TIMEOUT, Connection::connect(&endpoint))
        .await
        .unwrap_or(Err(NntpError::Timeout));
    Ok(match result {
        Ok(_) => ProviderCheck {
            error: None,
            detail: None,
        },
        Err(error) => {
            let detail = error.connect_detail();
            tracing::warn!(provider = %provider.name, reason = %error, detail = detail.as_deref(), "provider connection check failed");
            ProviderCheck {
                error: Some(error.connect_problem()),
                detail,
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
    /// The provider refused the login: the username, password or account. New
    /// connections wait, then one tries again.
    LoginRejected,
}

#[derive(Serialize, ToSchema)]
pub struct ProviderStatus {
    /// The provider's settings id.
    id: String,
    state: ConnectionState,
    /// Why connecting fails, when `failing` or `login_rejected`.
    error: Option<String>,
    /// Pause left, when `paused`.
    open_for_ms: Option<u64>,
    /// Time until the next login try, while new connections wait after a refusal.
    retry_in_ms: Option<u64>,
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// A refused login outranks any other failure, then a failed connect, then the circuit.
pub(crate) fn connection_state(
    paused: Option<&Paused>,
    connect_error: Option<&str>,
    open: bool,
    connected: bool,
) -> (ConnectionState, Option<String>) {
    match paused {
        Some(paused) if paused.kind == PauseKind::Login => (
            ConnectionState::LoginRejected,
            Some(paused.reason.to_string()),
        ),
        Some(paused) => (ConnectionState::Failing, Some(paused.reason.to_string())),
        None => match connect_error {
            Some(error) => (ConnectionState::Failing, Some(error.to_owned())),
            None if open => (ConnectionState::Paused, None),
            None if connected => (ConnectionState::Connected, None),
            None => (ConnectionState::Waiting, None),
        },
    }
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
            .map(|p| {
                let (state, error) = connection_state(
                    p.paused.as_ref(),
                    p.connect_error.as_deref(),
                    p.open_for.is_some(),
                    p.connected,
                );
                ProviderStatus {
                    id: p.key,
                    state,
                    error,
                    open_for_ms: p
                        .open_for
                        .filter(|_| state == ConnectionState::Paused)
                        .map(millis),
                    retry_in_ms: p.paused.map(|paused| millis(paused.retry_in)),
                }
            })
            .collect(),
    )
}

/// Tries a login to a provider in use now, as its next automatic try would, and ends its
/// pause when that works. Shares a login already being tried. Changes no settings.
#[utoipa::path(post, path = "/api/v1/providers/{id}/retry", tag = "settings",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ProviderCheck), (status = 404, body = ApiError)))]
pub async fn post_provider_retry(
    State(admin): State<Arc<Admin>>,
    Path(id): Path<Uuid>,
) -> Result<Json<ProviderCheck>, Fail> {
    let result = admin
        .client
        .retry(&id.to_string())
        .await
        .ok_or(Fail::NotFound)?;
    if result.is_ok() {
        tracing::info!(provider = %id, "provider connects again after a retry");
    }
    Ok(Json(ProviderCheck {
        error: result.err().map(|reason| reason.to_string()),
        detail: None,
    }))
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
    fn a_refused_login_outranks_every_other_state() {
        let paused = |kind| Paused {
            kind,
            retry_in: Duration::from_secs(60),
            reason: "refused".into(),
        };
        let login = paused(PauseKind::Login);
        let limit = paused(PauseKind::Limit);
        let cases = [
            (
                Some(&login),
                Some("x"),
                true,
                true,
                ConnectionState::LoginRejected,
                Some("refused"),
            ),
            (
                Some(&limit),
                None,
                true,
                false,
                ConnectionState::Failing,
                Some("refused"),
            ),
            (
                None,
                Some("x"),
                true,
                true,
                ConnectionState::Failing,
                Some("x"),
            ),
            (None, None, true, true, ConnectionState::Paused, None),
            (None, None, false, true, ConnectionState::Connected, None),
            (None, None, false, false, ConnectionState::Waiting, None),
        ];
        for (paused, error, open, connected, state, shown) in cases {
            let (got, text) = connection_state(paused, error, open, connected);
            assert_eq!((got, text.as_deref()), (state, shown));
        }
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
        assert!(
            matches!(connect_check(p, &Account::default()).await, Ok(check) if check.error.is_none())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn check_stays_within_the_account_limit() {
        let account = Account::new(1);
        let _in_use = account.acquire().await;
        let check = connect_check(provider(), &account).await;
        assert!(matches!(check, Ok(check) if check.error.as_ref().unwrap().contains("in use")));
        assert_eq!(account.used(), 1);
    }

    #[tokio::test]
    async fn check_reports_a_refused_port_as_an_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut p = provider();
        p.port = port;
        assert!(
            matches!(connect_check(p, &Account::default()).await, Ok(check) if check.error.is_some())
        );
    }

    #[tokio::test]
    async fn check_rejects_invalid_settings_before_any_network_io() {
        let mut p = provider();
        p.port = 1;
        p.pipeline_depth = 0;
        assert!(matches!(
            connect_check(p, &Account::default()).await,
            Err(Fail::Bad(_))
        ));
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
        assert!(
            matches!(connect_check(p, &Account::default()).await, Ok(check) if check.error.is_some())
        );
    }
}
