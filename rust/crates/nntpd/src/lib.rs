//! Reader-only NNTP listener for downstream clients (`SABnzbd`, `NZBGet` and the like).
//!
//! A client signs in with a scoped token (`AUTHINFO USER`/`PASS`, the token in either
//! field) and then fetches articles by message id; the listener asks a [`Backend`] for
//! them, which in the binary is the shared provider pool. There is no `POST`, no article
//! numbering and no group content: `GROUP` answers an empty group, so a client that
//! selects a group first still works.
//!
//! The listener serves plaintext only when [`Config::allow_plaintext`] is set. Otherwise a
//! client must `STARTTLS` (or connect to the implicit-TLS port) before `AUTHINFO`.

mod command;
mod conn;
mod encode;
mod session;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::rustls::ServerConfig;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

pub use command::{Command, List, MAX_LINE, Reject, Target, message_id, parse};
pub use encode::{headers, yenc};
pub use infinidysk_nntp::Body;

/// A signed-in token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub id: u128,
    pub name: String,
    /// Most connections the token may hold at once; 0 is no limit of its own.
    pub max_connections: u32,
}

/// Why an article could not be served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetch {
    /// No provider has it (430).
    Missing,
    /// It could not be fetched right now (403).
    Unavailable,
}

/// Where tokens and articles come from.
pub trait Backend: Send + Sync + 'static {
    /// The usable token behind `secret`, if any. Called once per sign-in.
    fn login(&self, secret: &str) -> impl Future<Output = Option<Principal>> + Send;
    /// Whether the token may still be used; asked while a session is open, so a revoked
    /// token ends its sessions.
    fn valid(&self, principal: &Principal) -> impl Future<Output = bool> + Send;
    /// The decoded article.
    fn article(&self, id: &str) -> impl Future<Output = Result<Body, Fetch>> + Send;
    /// Whether the article exists, without its body.
    fn exists(&self, id: &str) -> impl Future<Output = Result<(), Fetch>> + Send;
}

/// Listener limits.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Allow `AUTHINFO` on a connection that is not encrypted.
    pub allow_plaintext: bool,
    /// Most connections open at once across all tokens, the listener's own budget next to
    /// the pool's.
    pub max_connections: usize,
    /// How long a connection may sit idle, and how long one write may take.
    pub idle: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            allow_plaintext: false,
            max_connections: 20,
            idle: Duration::from_secs(120),
        }
    }
}

/// The listener's state: its backend, certificate (none: no encryption offered) and
/// connection accounting.
pub struct Server<B> {
    backend: B,
    tls: Option<Arc<ServerConfig>>,
    config: Config,
    total: Arc<Semaphore>,
    tokens: Mutex<HashMap<u128, usize>>,
}

/// One connection of a token; the count drops with it.
struct Slot<'a> {
    tokens: &'a Mutex<HashMap<u128, usize>>,
    id: u128,
}

/// Counts one more connection for `id` unless it holds `limit` already (0: no limit).
fn bump(tokens: &Mutex<HashMap<u128, usize>>, id: u128, limit: usize) -> bool {
    let mut tokens = tokens
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let n = tokens.entry(id).or_insert(0);
    let ok = limit == 0 || *n < limit;
    if ok {
        *n += 1;
    } else if *n == 0 {
        tokens.remove(&id);
    }
    ok
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut tokens = self
            .tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(n) = tokens.get_mut(&self.id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                tokens.remove(&self.id);
            }
        }
    }
}

impl<B: Backend> Server<B> {
    pub fn new(backend: B, tls: Option<Arc<ServerConfig>>, config: Config) -> Arc<Self> {
        Arc::new(Self {
            backend,
            tls,
            total: Arc::new(Semaphore::new(config.max_connections.max(1))),
            config,
            tokens: Mutex::new(HashMap::new()),
        })
    }

    /// Takes one connection for `principal`, unless it is at its limit.
    fn take_slot(&self, principal: &Principal) -> Option<Slot<'_>> {
        let limit = principal.max_connections as usize;
        let taken = bump(&self.tokens, principal.id, limit);
        taken.then_some(Slot {
            tokens: &self.tokens,
            id: principal.id,
        })
    }

    /// Connections `principal` holds now.
    #[must_use]
    pub fn connections(&self, id: u128) -> usize {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .copied()
            .unwrap_or(0)
    }

    /// Accepts connections on `listener` until `cancel` fires. With `implicit_tls` every
    /// connection starts encrypted; otherwise it starts plain and may `STARTTLS`.
    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        implicit_tls: bool,
        cancel: CancellationToken,
    ) {
        loop {
            let accepted = tokio::select! {
                () = cancel.cancelled() => return,
                accepted = listener.accept() => accepted,
            };
            let (tcp, peer) = match accepted {
                Ok(pair) => pair,
                Err(error) => {
                    warn!(reason = %error, "NNTP listener accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let permit = Arc::clone(&self.total).try_acquire_owned().ok();
            let server = Arc::clone(&self);
            let cancel = cancel.clone();
            tokio::spawn(async move {
                debug!(%peer, "NNTP client connected");
                session::run(&server, tcp, implicit_tls, permit.is_some(), &cancel).await;
                drop(permit);
                debug!(%peer, "NNTP client left");
            });
        }
    }
}
