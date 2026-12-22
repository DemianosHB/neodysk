//! NNTP client for fetching yEnc article bodies from Usenet providers.

mod account;
mod article;
mod bandwidth;
mod breaker;
pub mod catalog;
mod client;
mod connection;
mod connections;
mod downloads;
#[doc(hidden)] // Public for the `nntp_body` fuzz target; not a supported API.
pub mod framing;
mod io_runtime;
mod missing;
pub mod patch;
mod pool;
mod resolve;
mod sim;
mod stall;
mod stats;
mod task;
mod tls;
mod transport;
mod usage;

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;

pub use account::Account;
pub use article::{
    Body, Expect, MAX_DECODED_LEN, PLACEMENT_QUORUM, Placement, decoding_article_bytes,
    decoding_foreground_article_bytes,
};
pub use bandwidth::Bandwidth;
pub use client::{
    BodySink, Busy, CheckSlot, Client, Diagnostic, ImportChecks, Lease, Provider, RepairKey,
    RepairLookup,
};
pub use connection::{
    Connection, ConnectionStats, Endpoint, Phase, Progress, QUIT_MAX_BYTES,
    SETUP_ATTEMPT_MAX_BYTES, Silence, Timing, TlsMode,
};
pub use connections::{ConnectionSlot, Connections};
pub use downloads::{Demand, Downloads, Lane};
pub use io_runtime::{IoRuntime, IoRuntimeConfig, IoRuntimeStats, PrimaryHooks};
pub use pool::{
    DiagnosticReply, HANDOVER_DRAIN, Pool, PoolConfig, PoolConnectError, PoolConnectErrorKind,
    PrewarmReport, QuitReport, ReplyMeter, ShutdownReport, TrackedRequest,
};
pub use stats::{
    LATENCY_BUCKETS, PauseKind, Paused, ProviderStats, Rescue, Workload, WorkloadStats,
};
pub use task::{TASK_SPAN_TARGET, spawn_named, spawn_named_in, spawn_named_on};
pub use usage::{RunBudget, Usage};

/// Provider login. `Debug` never prints the password.
#[derive(Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("connection i/o failed")]
    Io(#[from] std::io::Error),
    #[error("timed out waiting for the server")]
    Timeout,
    #[error("server closed the connection")]
    Closed,
    #[error("malformed server response")]
    Protocol,
    /// A 222 or 223 named another article than the one requested: the connection is
    /// out of step with its requests. Carries no ids, since they can name a release.
    #[error("server answered with a different article than requested")]
    WrongArticle,
    #[error("article not found")]
    NotFound,
    /// Some provider was skipped for a transient reason or unreachable, so a miss is not
    /// conclusive.
    #[error("provider unavailable")]
    Unavailable,
    /// Every provider that could still have the article has used up its download quota.
    #[error("all providers have used up their download quota")]
    QuotaExhausted,
    /// The answer some provider gave, a miss or a bad copy, while another that may have
    /// the article was skipped for its quota. Inconclusive, so neither
    /// [`is_bad_copy`](Self::is_bad_copy) nor a miss. Only [`Client::repair_body`] reports it.
    #[error("{0}, but a provider over its download quota was not asked")]
    PartialQuota(Box<Self>),
    /// The run's provider download budget cannot cover another transfer. A limit of the
    /// caller, never a verdict on the article or a provider.
    #[error("the run's download budget is spent")]
    BudgetSpent,
    #[error("unexpected server response {code} {reply}")]
    Status { code: u16, reply: Box<str> },
    /// The provider refused the login: the credentials or the account.
    #[error("authentication rejected ({code} {reply})")]
    AuthRejected { code: u16, reply: Box<str> },
    /// The provider has no free connection for this account.
    #[error("connection limit reached ({code} {reply})")]
    ConnectionLimit { code: u16, reply: Box<str> },
    #[error("invalid {0}")]
    InvalidArgument(&'static str),
    #[error("local repair unavailable: {0}")]
    Repair(&'static str),
    #[error("local repair unavailable: stored article is missing or corrupt")]
    DamagedRepair(usize),
    /// Storage that holds a committed repair cannot be read right now. Never a verdict on
    /// the article: callers try providers for a named article, and otherwise stay
    /// inconclusive, fill no gap and charge no attempt. Carries no storage detail.
    #[error("repair storage is unavailable")]
    RepairUnavailable,
    #[error("tls setup failed")]
    Tls(#[from] rustls::Error),
    #[error("{0}")]
    Proxy(#[from] infinidysk_proxy::Socks5Error),
    #[error("article body exceeds {} bytes", article::MAX_DECODED_LEN)]
    TooLarge,
    #[error("invalid yEnc article: {0}")]
    Yenc(&'static str),
    #[error("yEnc CRC mismatch (expected {expected:08x}, got {actual:08x})")]
    CrcMismatch { expected: u32, actual: u32 },
    /// The provider's copy is posted somewhere other than the caller's layout expects.
    #[error(
        "article is posted at offset {} with {} bytes, not where the layout expects it",
        .0.offset,
        .0.decoded.unwrap_or(.0.len)
    )]
    Placement(Box<Placement>),
}

/// A TLS error that a socket read or write carried.
fn tls_cause(error: &std::io::Error) -> Option<&rustls::Error> {
    error.get_ref().and_then(|inner| inner.downcast_ref())
}

/// A boxed [`Articles`] request.
pub type ArticleFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// STAT and BODY under a caller's own budget, workload and reuse of bodies it already
/// holds, so one check runs the same within an import and on its own.
pub trait Articles: Send + Sync {
    fn stat<'a>(&'a self, id: &'a str) -> ArticleFuture<'a, ()>;
    /// The decoded body; `expect` as in [`Client::body_with`].
    fn body<'a>(&'a self, id: &'a str, expect: Option<Expect>) -> ArticleFuture<'a, Bytes>;
    /// Original NZB and generation captured with the metadata or NZB being read.
    fn repair_source(&self) -> Option<(infinidysk_core::BlobId, i64)> {
        None
    }

    /// Verified local bytes only; unsupported access never falls back to an empty ID.
    fn omitted<'a>(
        &'a self,
        _key: &'a infinidysk_core::repair::Omitted,
    ) -> ArticleFuture<'a, Bytes> {
        Box::pin(async { Err(Error::NotFound) })
    }

    /// A metadata segment, including an omitted article with a trusted posted identity.
    fn read<'a>(
        &'a self,
        segment: &'a infinidysk_core::Segment,
        expect: Option<Expect>,
        proof: Option<&'a infinidysk_core::Par2Proof>,
    ) -> ArticleFuture<'a, Bytes> {
        Box::pin(async move {
            if !segment.id.is_empty() {
                return self.body(&segment.id, expect).await;
            }
            let key = infinidysk_core::repair::Omitted::for_segment(
                self.repair_source(),
                segment,
                expect.map(|expect| expect.offset),
                proof,
            )
            .map_err(|_| Error::Repair("invalid omitted article layout"))?
            .ok_or(Error::NotFound)?;
            if key.range.len() > MAX_DECODED_LEN as u64 {
                return Err(Error::Repair(
                    "omitted article exceeds the decoded size limit",
                ));
            }
            let bytes = self.omitted(&key).await?;
            if bytes.len() as u64 != u64::from(segment.size) {
                return Err(Error::Repair("omitted article size differs from layout"));
            }
            Ok(bytes)
        })
    }
}

impl Error {
    /// Why a connect failed, worded for the person who set the provider up: one sentence
    /// with a next step. The system's own words are in [`Self::connect_detail`].
    #[must_use]
    pub fn connect_problem(&self) -> String {
        const TLS: &str =
            "The TLS handshake failed. Check the port (usually 563) and the TLS setting.";
        match self {
            Self::AuthRejected { code, reply } => format!(
                "The server rejected the login: {code} {reply}. Check the username, password and account."
            ),
            Self::ConnectionLimit { code, reply } => format!(
                "The server has no free connection for this account: {code} {reply}. Lower the connection count or stop other clients."
            ),
            Self::Timeout => {
                "The server did not answer in time. Check the server address and port, then try again."
                    .to_owned()
            }
            Self::Closed => {
                "The server closed the connection. Check the port and the TLS setting.".to_owned()
            }
            Self::Protocol => {
                "The server did not answer like a news server; check the port and TLS setting."
                    .to_owned()
            }
            Self::Status { code, reply } => {
                format!("The server refused the connection: {code} {reply}")
            }
            Self::Tls(_) => TLS.to_owned(),
            Self::Io(error) if tls_cause(error).is_some() => TLS.to_owned(),
            Self::Io(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                "Could not reach the server: it refused the connection. Check the server address and port."
                    .to_owned()
            }
            // The resolver has no error kind of its own.
            Self::Io(error) if error.to_string().contains("failed to lookup address") => {
                "Could not reach the server: its name was not found. Check the spelling of the server address."
                    .to_owned()
            }
            Self::Io(_) => {
                "Could not reach the server. Check the address, the port and the network connection."
                    .to_owned()
            }
            Self::InvalidArgument(what) => format!("Invalid {what}."),
            other => other.to_string(),
        }
    }

    /// The system's own text behind [`Self::connect_problem`], where the sentence leaves it out.
    #[must_use]
    pub fn connect_detail(&self) -> Option<String> {
        match self {
            Self::Tls(error) => Some(error.to_string()),
            Self::Io(error) => {
                Some(tls_cause(error).map_or_else(|| error.to_string(), ToString::to_string))
            }
            _ => None,
        }
    }

    /// Whether the connection is still in a clean command state after this error. A 400
    /// is not: the server ends the session with it.
    #[must_use]
    pub const fn is_connection_reusable(&self) -> bool {
        match self {
            Self::Status { code, .. } => *code != 400,
            _ => matches!(
                self,
                Self::NotFound
                    | Self::InvalidArgument(_)
                    | Self::Yenc(_)
                    | Self::CrcMismatch { .. }
                    | Self::Placement(_)
            ),
        }
    }

    /// The provider answered with a copy that cannot be used, so another provider may
    /// still hold a good one: corrupt, too large, or posted somewhere else.
    #[must_use]
    pub const fn is_bad_copy(&self) -> bool {
        matches!(
            self,
            Self::Yenc(_) | Self::CrcMismatch { .. } | Self::TooLarge | Self::Placement(_)
        )
    }
}
