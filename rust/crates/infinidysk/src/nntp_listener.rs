//! The NNTP listener's backend (#570): scoped tokens from the database, articles from the
//! shared provider pool, and the listeners the settings ask for.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use infinidysk_db::{Db, hash_nntp_token, now_ms};
use infinidysk_nntp::{Client, Error, Workload};
use infinidysk_nntpd::{Backend, Body, Config, Fetch, Principal, Server};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::Settings;

/// What every token starts with, so a stray password never costs a database lookup.
const PREFIX: &str = "ndnntp_";

/// Tokens from the database, articles from the provider pool.
pub struct PoolBackend {
    db: Db,
    client: Arc<Client>,
}

impl PoolBackend {
    #[must_use]
    pub const fn new(db: Db, client: Arc<Client>) -> Self {
        Self { db, client }
    }
}

/// The provider pool wants the id without its angle brackets.
fn bare(id: &str) -> &str {
    id.strip_prefix('<')
        .and_then(|id| id.strip_suffix('>'))
        .unwrap_or(id)
}

const fn fetch(error: &Error) -> Fetch {
    match error {
        Error::NotFound => Fetch::Missing,
        _ => Fetch::Unavailable,
    }
}

impl Backend for PoolBackend {
    async fn login(&self, secret: &str) -> Option<Principal> {
        if !secret.starts_with(PREFIX) {
            return None;
        }
        let token = match self.db.nntp_token_by_hash(&hash_nntp_token(secret)).await {
            Ok(token) => token?,
            Err(error) => {
                warn!(reason = %error, "NNTP token lookup failed");
                return None;
            }
        };
        if !token.usable() {
            return None;
        }
        if let Err(error) = self.db.touch_nntp_token(token.id, now_ms()).await {
            warn!(reason = %error, "could not record the token's use");
        }
        Some(Principal {
            id: token.id.as_u128(),
            name: token.name,
            max_connections: token.max_connections,
        })
    }

    async fn valid(&self, principal: &Principal) -> bool {
        let id = Uuid::from_u128(principal.id);
        match self.db.nntp_token(id).await {
            Ok(token) => token.is_some_and(|t| t.usable()),
            Err(error) => {
                // A token that cannot be checked is not trusted: revocation must hold.
                warn!(reason = %error, "NNTP token check failed");
                false
            }
        }
    }

    async fn article(&self, id: &str) -> Result<Body, Fetch> {
        self.client
            .body(bare(id), Workload::Stream, None)
            .await
            .map_err(|e| fetch(&e))
    }

    async fn exists(&self, id: &str) -> Result<(), Fetch> {
        self.client
            .stat(bare(id), Workload::Stream, None)
            .await
            .map_err(|e| fetch(&e))
    }
}

/// Binds and serves the listener when `nntp_listener.enabled` is on, on the address HTTP
/// listens on. A port that cannot be bound is logged and leaves the rest running. The
/// certificate is the one the HTTPS web interface uses.
pub async fn start(
    settings: &Settings,
    tls: &crate::tls::Tls,
    db: Db,
    client: Arc<Client>,
    cancel: &CancellationToken,
    http: SocketAddr,
) -> Vec<tokio::task::JoinHandle<()>> {
    let nntp = &settings.nntp_listener;
    if !nntp.enabled {
        return Vec::new();
    }
    let config = match tls.server_config(&[]) {
        Ok(config) => Some(config),
        Err(error) => {
            warn!(reason = %format!("{error:#}"), "NNTP listener: no certificate, STARTTLS is not offered");
            None
        }
    };
    let no_certificate = config.is_none();
    let server = Server::new(
        PoolBackend::new(db, client),
        config,
        Config {
            allow_plaintext: nntp.allow_plaintext,
            max_connections: usize::from(nntp.max_connections),
            idle: Duration::from_secs(u64::from(nntp.idle_timeout_seconds)),
        },
    );
    let mut tasks = Vec::new();
    for (port, implicit) in [(nntp.port, false), (nntp.tls_port, true)] {
        if port == 0 {
            continue;
        }
        if implicit && no_certificate {
            warn!(
                port,
                "NNTP listener: no certificate, the implicit TLS port is not opened"
            );
            continue;
        }
        let addr = SocketAddr::new(http.ip(), port);
        match TcpListener::bind(addr)
            .await
            .with_context(|| format!("binding {addr}"))
        {
            Ok(listener) => {
                info!(%addr, implicit_tls = implicit, "listening for NNTP clients");
                tasks.push(tokio::spawn(Arc::clone(&server).serve(
                    listener,
                    implicit,
                    cancel.clone(),
                )));
            }
            Err(error) => {
                warn!(reason = %format!("{error:#}"), "the NNTP listener could not start on this port");
            }
        }
    }
    tasks
}
