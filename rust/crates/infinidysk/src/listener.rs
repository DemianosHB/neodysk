//! The HTTP listener: closes connections whose client stops reading.
//!
//! A player that pauses or hangs but keeps its connection open stops draining the
//! socket. hyper then stops polling the response body, so a `WebDAV` or `/view` body
//! would keep its reader, its read session and its prefetch until the peer goes away.
//! Each write therefore has a deadline. A write that makes no progress for the timeout
//! fails, hyper closes the connection, and dropping the body ends the read. Time spent
//! waiting on Usenet does not count: nothing is written then. 1.x had the same rule
//! (`usenet.streaming-write-timeout-seconds`).
//!
//! The timeout is `webdav.idle_timeout_seconds`, shared live with the body idle guard
//! in the `WebDAV` crate: a change applies to open connections at their next stall.
//! `0` turns both guards off.

use std::convert::Infallible;
use std::future::{Future as _, Ready, ready};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::{ConnectInfo, Request};
use axum::serve::IncomingStream;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::sync::futures::OwnedNotified;
use tokio::time::{Instant, Sleep};
use tower::Service;

/// Bytes that must flow per timeout window, or the connection is cut even though every
/// write made progress: a client draining a few bytes per minute must not keep its
/// read. A window that misses it first puts the connection on probation (a paced
/// player resumes with megabytes after a pause); only a second miss cuts.
const MIN_WINDOW_BYTES: u64 = 64 * 1024;

/// The shortest throughput window: a short idle timeout shortens the write-stall
/// deadline, but a client that keeps writing must still be measured over a minute.
const MIN_DRIP_WINDOW: Duration = Duration::from_secs(60);

/// Seconds a connection's write may make no progress before it closes; 0 disables.
/// Shared, so the setting applies without a restart.
pub type SharedTimeout = Arc<AtomicU64>;

/// Shared lock-free cutoff for playback HTTP writes during graceful shutdown.
///
/// Writes check one atomic flag; pending playback writes wake when
/// [`trigger`](Self::trigger) fires. Connections that are not marked as playback (admin
/// API replies, backups) are not affected and finish inside the HTTP drain budget.
#[derive(Clone, Default)]
pub struct WriteCutoff {
    triggered: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl WriteCutoff {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ends every stalled or trickling playback write now and rejects further writes on
    /// playback-marked connections.
    pub fn trigger(&self) {
        self.triggered.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Whether the cutoff has fired (one atomic load).
    #[must_use]
    pub fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::Acquire)
    }
}

/// Request extension marking the connection as serving a playback stream, so the
/// shutdown [`WriteCutoff`] applies to it.
#[derive(Clone)]
pub(crate) struct PlaybackMark(Arc<AtomicBool>);

impl PlaybackMark {
    pub(crate) fn mark(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// A TCP listener whose connections close when a write stalls for the shared timeout,
/// or when the shared shutdown [`WriteCutoff`] fires on a playback connection.
pub struct Listener {
    inner: TcpListener,
    timeout: SharedTimeout,
    cutoff: WriteCutoff,
}

impl Listener {
    pub fn new(inner: TcpListener, timeout: SharedTimeout) -> Self {
        Self {
            inner,
            timeout,
            cutoff: WriteCutoff::new(),
        }
    }

    /// Shares a shutdown write cutoff across every accepted connection.
    #[must_use]
    pub fn with_cutoff(mut self, cutoff: WriteCutoff) -> Self {
        self.cutoff = cutoff;
        self
    }
}

impl axum::serve::Listener for Listener {
    type Io = Conn<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, peer) = axum::serve::Listener::accept(&mut self.inner).await;
        (
            Conn::new(io, Arc::clone(&self.timeout), peer).with_cutoff(self.cutoff.clone()),
            peer,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// How long a TLS handshake may take before the connection is dropped.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Handshakes finished and waiting for the server to take them.
const HANDSHAKES_WAITING: usize = 256;

/// A TLS connection from [`TlsListener`], with the same stalled-write guard as [`Conn`].
pub type TlsConn = Conn<tokio_rustls::server::TlsStream<TcpStream>>;

/// A listener for HTTPS: accepts TCP, completes the TLS handshake off the accept path, and
/// hands the server only connections that finished it. A client that never finishes its
/// handshake costs one short-lived task, not the accept loop.
pub struct TlsListener {
    ready: tokio::sync::mpsc::Receiver<(TlsConn, SocketAddr)>,
    local: SocketAddr,
    acceptor: tokio::task::JoinHandle<()>,
}

impl TlsListener {
    pub fn new(
        inner: TcpListener,
        config: Arc<rustls::ServerConfig>,
        timeout: SharedTimeout,
        cutoff: WriteCutoff,
    ) -> io::Result<Self> {
        let local = inner.local_addr()?;
        let (tx, ready) = tokio::sync::mpsc::channel(HANDSHAKES_WAITING);
        let acceptor = tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(config);
            let mut inner = inner;
            loop {
                let (tcp, peer) = axum::serve::Listener::accept(&mut inner).await;
                let (acceptor, tx, timeout, cutoff) = (
                    acceptor.clone(),
                    tx.clone(),
                    Arc::clone(&timeout),
                    cutoff.clone(),
                );
                tokio::spawn(async move {
                    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await {
                        Ok(Ok(tls)) => {
                            let conn = Conn::new(tls, timeout, peer).with_cutoff(cutoff);
                            let _ = tx.send((conn, peer)).await;
                        }
                        Ok(Err(error)) => {
                            tracing::debug!(%peer, reason = %error, "TLS handshake failed");
                        }
                        Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
                    }
                });
            }
        });
        Ok(Self {
            ready,
            local,
            acceptor,
        })
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        self.acceptor.abort();
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsConn;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(accepted) => accepted,
            // The accept task only ends with the listener.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}

/// Which rule closed a connection.
#[derive(Clone, Copy)]
enum Rule {
    WriteStall,
    SlowDrip,
}

/// A connection whose writes fail after the shared timeout without progress.
pub struct Conn<S> {
    inner: S,
    timeout: SharedTimeout,
    /// The timeout in force for the current stall or window, for the log line.
    armed: Duration,
    peer: SocketAddr,
    cutoff: WriteCutoff,
    /// The current request on this connection is a playback stream.
    playback: Arc<AtomicBool>,
    /// Boxed on the first stall and reset after, so connections that never stall do not
    /// allocate.
    timer: Option<Pin<Box<Sleep>>>,
    /// Boxed on the first playback stall so a pending write wakes when `cutoff` fires.
    cutoff_wait: Option<Pin<Box<OwnedNotified>>>,
    /// A write is pending and `timer` holds its deadline.
    stalled: bool,
    expired: bool,
    /// Start of the current throughput window.
    window_start: Instant,
    /// Bytes written in the current window.
    window_bytes: u64,
    /// The previous window stayed below [`MIN_WINDOW_BYTES`]; the next miss cuts.
    probation: bool,
}

impl<S> Conn<S> {
    pub fn new(inner: S, timeout: SharedTimeout, peer: SocketAddr) -> Self {
        Self {
            inner,
            timeout,
            armed: Duration::ZERO,
            peer,
            cutoff: WriteCutoff::new(),
            playback: Arc::new(AtomicBool::new(false)),
            timer: None,
            cutoff_wait: None,
            stalled: false,
            expired: false,
            window_start: Instant::now(),
            window_bytes: 0,
            probation: false,
        }
    }

    /// Attaches a shared shutdown write cutoff to this connection.
    #[must_use]
    pub fn with_cutoff(mut self, cutoff: WriteCutoff) -> Self {
        self.cutoff = cutoff;
        self
    }

    fn playback_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.playback)
    }

    #[cfg(test)]
    fn mark_playback(&self) {
        self.playback.store(true, Ordering::Release);
    }

    fn cutoff_active(&self) -> bool {
        self.cutoff.is_triggered() && self.playback.load(Ordering::Acquire)
    }

    fn shutdown_error(&mut self) -> io::Error {
        if !self.expired {
            self.expired = true;
            tracing::debug!(
                peer = %self.peer,
                reason = "server shutting down",
                "closing an open playback connection for shutdown"
            );
        }
        io::Error::new(io::ErrorKind::TimedOut, "server shutting down")
    }

    /// The timeout now in force; `None` when the guard is off.
    fn current(&self) -> Option<Duration> {
        match self.timeout.load(Ordering::Relaxed) {
            0 => None,
            secs => Some(Duration::from_secs(secs)),
        }
    }

    /// Fails the pending write, warning once per connection.
    fn cut<T>(&mut self, rule: Rule) -> Poll<io::Result<T>> {
        if !self.expired {
            self.expired = true;
            tracing::warn!(
                peer = %self.peer,
                idle_timeout_s = self.armed.as_secs(),
                rule = match rule {
                    Rule::WriteStall => "write_stall",
                    Rule::SlowDrip => "slow_drip",
                },
                reason = "the client stopped reading",
                "closing a stalled connection"
            );
        }
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the client stopped reading",
        )))
    }

    /// Passes `poll` through, failing it once the write it belongs to has stalled for
    /// the timeout. Any progress starts a new deadline. The timeout is read when a stall
    /// starts, so a changed setting applies at the next stall.
    fn deadline<T>(
        &mut self,
        cx: &mut Context<'_>,
        poll: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if poll.is_ready() {
            self.stalled = false;
            return poll;
        }
        if self.playback.load(Ordering::Acquire) {
            let wait = self
                .cutoff_wait
                .get_or_insert_with(|| Box::pin(Arc::clone(&self.cutoff.notify).notified_owned()));
            wait.as_mut().enable();
            if self.cutoff.is_triggered() || wait.as_mut().poll(cx).is_ready() {
                self.cutoff_wait = None;
                return Poll::Ready(Err(self.shutdown_error()));
            }
        }
        if !self.stalled {
            let Some(timeout) = self.current() else {
                return Poll::Pending;
            };
            self.stalled = true;
            self.armed = timeout;
            self.timer
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)))
                .as_mut()
                .reset(Instant::now() + timeout);
        }
        let Some(timer) = self.timer.as_mut() else {
            return Poll::Pending;
        };
        if timer.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.cut(Rule::WriteStall)
    }

    /// Counts written bytes into a sliding window: a window below [`MIN_WINDOW_BYTES`]
    /// puts the connection on probation, and a second one cuts it even though every
    /// write made progress. The first miss is forgiven because a paced player may have
    /// paused with a full buffer since its window began; it resumes with megabytes.
    fn throughput(&mut self, poll: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        let Poll::Ready(Ok(bytes)) = poll else {
            return poll;
        };
        let Some(timeout) = self.current() else {
            self.probation = false;
            return Poll::Ready(Ok(bytes));
        };
        let now = Instant::now();
        if now.duration_since(self.window_start) >= timeout.max(MIN_DRIP_WINDOW) {
            if self.window_bytes < MIN_WINDOW_BYTES {
                if self.probation {
                    self.armed = timeout;
                    return self.cut(Rule::SlowDrip);
                }
                self.probation = true;
            } else {
                self.probation = false;
            }
            self.window_start = now;
            self.window_bytes = 0;
        }
        self.window_bytes += u64::try_from(bytes).unwrap_or(u64::MAX);
        Poll::Ready(Ok(bytes))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Conn<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Conn<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.cutoff_active() {
            return Poll::Ready(Err(this.shutdown_error()));
        }
        let poll = Pin::new(&mut this.inner).poll_write(cx, buf);
        let poll = this.deadline(cx, poll);
        this.throughput(poll)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.cutoff_active() {
            return Poll::Ready(Err(this.shutdown_error()));
        }
        let poll = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        let poll = this.deadline(cx, poll);
        this.throughput(poll)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    /// Not timed: a TCP flush never waits, and a ready flush is no write progress.
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Serves `app` on each [`Listener`] connection with the peer as
/// `ConnectInfo<SocketAddr>`, as `into_make_service_with_connect_info` does for a plain
/// `TcpListener`.
#[derive(Clone)]
pub struct WithPeer<S>(pub S);

impl<S: Clone> Service<IncomingStream<'_, Listener>> for WithPeer<S> {
    type Response = Peer<S>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, stream: IncomingStream<'_, Listener>) -> Self::Future {
        ready(Ok(Peer {
            inner: self.0.clone(),
            peer: *stream.remote_addr(),
            playback: stream.io().playback_flag(),
            secure: false,
        }))
    }
}

/// [`WithPeer`] for the HTTPS listener: the same peer tag, plus
/// [`infinidysk_auth::SecureTransport`] on every request, so cookies get `Secure`.
#[derive(Clone)]
pub struct WithTlsPeer<S>(pub S);

impl<S: Clone> Service<IncomingStream<'_, TlsListener>> for WithTlsPeer<S> {
    type Response = Peer<S>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, stream: IncomingStream<'_, TlsListener>) -> Self::Future {
        ready(Ok(Peer {
            inner: self.0.clone(),
            peer: *stream.remote_addr(),
            playback: stream.io().playback_flag(),
            secure: true,
        }))
    }
}

/// `inner` with every request tagged with the connection's peer.
#[derive(Clone)]
#[expect(
    clippy::struct_field_names,
    reason = "`peer` is the connection's peer, `inner` the service"
)]
pub struct Peer<S> {
    inner: S,
    peer: SocketAddr,
    playback: Arc<AtomicBool>,
    /// The connection is TLS.
    secure: bool,
}

impl<S: Service<Request>> Service<Request> for Peer<S> {
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        // A keep-alive connection serves one request at a time: the mark is per request.
        self.playback.store(false, Ordering::Release);
        request.extensions_mut().insert(ConnectInfo(self.peer));
        request
            .extensions_mut()
            .insert(PlaybackMark(Arc::clone(&self.playback)));
        if self.secure {
            request
                .extensions_mut()
                .insert(infinidysk_auth::SecureTransport);
        }
        self.inner.call(request)
    }
}

/// Answers HTTP/2 requests with 505. The S3 client's dependencies compile HTTP/2 into
/// the server as well, which would then accept cleartext HTTP/2 (h2c). Its multiplexed
/// requests would share one connection's write timeout and playback cutoff.
pub async fn refuse_http2(request: Request) -> Result<Request, axum::http::StatusCode> {
    if request.version() >= axum::http::Version::HTTP_2 {
        Err(axum::http::StatusCode::HTTP_VERSION_NOT_SUPPORTED)
    } else {
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    const PEER: SocketAddr =
        SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 1);
    const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

    fn shared(seconds: u64) -> SharedTimeout {
        Arc::new(AtomicU64::new(seconds))
    }

    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // The test talks to a loopback server directly (#630).
    async fn cleartext_http2_gets_505_and_http1_is_served() {
        let app = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
        let app = tower::Layer::layer(&axum::middleware::map_request(refuse_http2), app);
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", tcp.local_addr().unwrap());
        let listener = Listener::new(tcp, shared(60));
        tokio::spawn(async move { axum::serve(listener, WithPeer(app)).await });
        let get = |client: reqwest::Client| {
            let url = url.clone();
            async move { client.get(url).send().await.unwrap().status() }
        };
        let h2 = reqwest::Client::builder()
            .http2_prior_knowledge()
            .build()
            .unwrap();
        assert_eq!(
            get(h2).await,
            axum::http::StatusCode::HTTP_VERSION_NOT_SUPPORTED
        );
        let h1 = reqwest::Client::builder().http1_only().build().unwrap();
        assert_eq!(get(h1).await, axum::http::StatusCode::OK);
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_nobody_reads_fails_after_the_timeout() {
        let (near, _far) = tokio::io::duplex(64);
        let mut conn = Conn::new(near, shared(60), PEER);
        let started = Instant::now();
        let error = conn.write_all(&[0; 1024]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), WRITE_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reader_above_the_floor_keeps_the_connection_past_the_timeout() {
        let floor = usize::try_from(MIN_WINDOW_BYTES).unwrap_or(usize::MAX);
        let (near, mut far) = tokio::io::duplex(2 * floor);
        let mut conn = Conn::new(near, shared(60), PEER);
        let reader = tokio::spawn(async move {
            let mut buf = vec![0; floor];
            let mut read = 0;
            while read < 6 * floor {
                tokio::time::sleep(WRITE_TIMEOUT / 2).await;
                read += far.read(&mut buf).await.unwrap();
            }
        });
        let started = Instant::now();
        conn.write_all(&vec![0; 6 * floor]).await.unwrap();
        reader.await.unwrap();
        assert!(
            started.elapsed() >= WRITE_TIMEOUT * 2,
            "two full windows above the floor, no cut: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_trickle_reader_is_cut_after_two_windows_below_the_floor() {
        // Every write makes progress, but fewer than MIN_WINDOW_BYTES per window flow.
        let (near, mut far) = tokio::io::duplex(64);
        let mut conn = Conn::new(near, shared(60), PEER);
        let reader = tokio::spawn(async move {
            let mut buf = [0; 64];
            let mut read = 0;
            while read < 1024 {
                tokio::time::sleep(WRITE_TIMEOUT / 2).await;
                read += far.read(&mut buf).await.unwrap();
            }
        });
        let started = Instant::now();
        let error = conn.write_all(&[0; 1024]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() >= WRITE_TIMEOUT * 2,
            "cut at the second window boundary, not before: {:?}",
            started.elapsed()
        );
        drop(conn);
        reader.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stall_shorter_than_the_timeout_is_not_cut() {
        let (near, mut far) = tokio::io::duplex(64);
        let mut conn = Conn::new(near, shared(120), PEER);
        let reader = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(90)).await;
            let mut buf = vec![0; 4096];
            let mut read = 0;
            while read < 1024 {
                read += far.read(&mut buf).await.unwrap();
            }
        });
        conn.write_all(&[0; 1024]).await.unwrap();
        reader.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_timeout_changed_at_runtime_applies_to_the_next_stall() {
        let (near, _far) = tokio::io::duplex(64);
        let timeout = shared(60);
        let mut conn = Conn::new(near, Arc::clone(&timeout), PEER);
        timeout.store(10, Ordering::Relaxed);
        let started = Instant::now();
        let error = conn.write_all(&[0; 1024]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn zero_disables_the_stall_deadline() {
        let (near, mut far) = tokio::io::duplex(64);
        let mut conn = Conn::new(near, shared(0), PEER);
        let reader = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            let mut buf = vec![0; 4096];
            let mut read = 0;
            while read < 1024 {
                read += far.read(&mut buf).await.unwrap();
            }
        });
        conn.write_all(&[0; 1024]).await.unwrap();
        reader.await.unwrap();
    }

    /// A short idle timeout shortens the stall deadline only: a client that keeps
    /// reading 8 KB every half second is slow, but never stalled, and is judged over
    /// the minimum window.
    #[tokio::test(start_paused = true)]
    async fn a_short_timeout_does_not_shrink_the_throughput_window() {
        let (near, mut far) = tokio::io::duplex(64 * 1024);
        let mut conn = Conn::new(near, shared(1), PEER);
        let reader = tokio::spawn(async move {
            let mut buf = vec![0; 8192];
            let mut read = 0;
            while read < 8 * 8192 {
                read += far.read(&mut buf).await.unwrap();
            }
        });
        for _ in 0..8 {
            conn.write_all(&[0; 8192]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        reader.await.unwrap();
    }

    /// A tiny write opens a window, the player pauses just under the timeout, then reads
    /// megabytes: the first write after the pause must not be cut.
    #[tokio::test(start_paused = true)]
    async fn a_paced_burst_after_a_pause_is_not_cut() {
        let floor = usize::try_from(MIN_WINDOW_BYTES).unwrap_or(usize::MAX);
        let (near, mut far) = tokio::io::duplex(4 * floor);
        let mut conn = Conn::new(near, shared(60), PEER);
        let reader = tokio::spawn(async move {
            let mut buf = vec![0; 8 * floor];
            let mut read = 0;
            while read < 8 * floor + 16 {
                read += far.read(&mut buf).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        conn.write_all(&[0; 16]).await.unwrap();
        tokio::time::sleep(Duration::from_secs(61)).await;
        conn.write_all(&vec![0; 8 * floor]).await.unwrap();
        reader.await.unwrap();
    }

    /// End to end through hyper: a client that sends a GET and never reads loses the
    /// connection, and the response body (the reader, in production) is dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_client_drops_the_response_body() {
        struct Dropped(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }

        static CHUNK: [u8; 64 * 1024] = [0; 64 * 1024];
        let (tx, rx) = tokio::sync::oneshot::channel();
        let guard = std::sync::Arc::new(std::sync::Mutex::new(Some(Dropped(Some(tx)))));
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(move |ConnectInfo(peer): ConnectInfo<SocketAddr>| {
                assert!(peer.ip().is_loopback());
                let dropped = guard.lock().unwrap().take();
                let chunks = futures_util::stream::repeat_with(move || {
                    let _ = &dropped;
                    Ok::<_, Infallible>(axum::body::Bytes::from_static(&CHUNK))
                });
                async move { axum::body::Body::from_stream(chunks) }
            }),
        );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let listener = Listener::new(tcp, shared(1));
        tokio::spawn(async move { axum::serve(listener, WithPeer(app)).await });

        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nhost: test\r\n\r\n")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), rx)
            .await
            .expect("the body is dropped once the write stalls")
            .unwrap();
        drop(client);
    }

    /// A TLS client over `addr` that trusts `tls`'s certificate.
    async fn tls_client(
        tls: &crate::tls::Tls,
        addr: SocketAddr,
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        use rustls::pki_types::pem::PemObject as _;
        let leaf =
            rustls::pki_types::CertificateDer::from_pem_slice(tls.leaf_pem().as_bytes()).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(leaf).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(
                rustls::pki_types::ServerName::try_from("localhost").unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap()
    }

    /// The HTTPS listener serves the application over TLS, tags every request with the
    /// peer and the secure transport, and one client that never finishes its handshake
    /// does not hold the others up.
    #[tokio::test]
    async fn the_https_listener_serves_over_tls_and_marks_requests_secure() {
        use axum::Router;
        use axum::routing::get;
        let dir = std::env::temp_dir().join(format!("infinidysk-https-{}", uuid::Uuid::new_v4()));
        let tls = crate::tls::Tls::new(&dir, &crate::config::Settings::default()).unwrap();
        let app = Router::new().route(
            "/",
            get(|request: Request| async move {
                let ext = request.extensions();
                format!(
                    "secure={} peer={}",
                    ext.get::<infinidysk_auth::SecureTransport>().is_some(),
                    ext.get::<ConnectInfo<SocketAddr>>().is_some()
                )
            }),
        );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let listener = TlsListener::new(
            tcp,
            tls.server_config(&[b"http/1.1"]).unwrap(),
            shared(30),
            WriteCutoff::new(),
        )
        .unwrap();
        tokio::spawn(async move { axum::serve(listener, WithTlsPeer(app)).await });

        // A client that connects and says nothing.
        let _idle = TcpStream::connect(addr).await.unwrap();
        let mut client = tokio::time::timeout(Duration::from_secs(5), tls_client(&tls, addr))
            .await
            .expect("a silent client does not block the handshake of another");
        client
            .write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.ends_with("secure=true peer=true"), "{reply}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_write_wakes_immediately_when_shutdown_cutoff_fires() {
        let (near, _far) = tokio::io::duplex(64);
        let cutoff = WriteCutoff::new();
        let mut conn = Conn::new(near, shared(60), PEER).with_cutoff(cutoff.clone());
        conn.mark_playback();
        let trigger = cutoff.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            trigger.trigger();
        });
        let started = Instant::now();
        let error = conn.write_all(&[0; 1024]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "server shutting down");
        assert_eq!(started.elapsed(), Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_stall_and_trickling_write_cannot_extend_past_shutdown_cutoff() {
        let cutoff = WriteCutoff::new();

        // A responsive non-playback write still succeeds before and after the cutoff.
        let (near_ok, mut far_ok) = tokio::io::duplex(128);
        let mut conn_ok = Conn::new(near_ok, shared(60), PEER).with_cutoff(cutoff.clone());
        conn_ok
            .write_all(b"HTTP/1.1 202 Accepted\r\n\r\n")
            .await
            .unwrap();
        let mut reply = [0; 25];
        far_ok.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"HTTP/1.1 202 Accepted\r\n\r\n");

        // A trickling playback peer still stops when the shared cutoff fires.
        let (near, mut far) = tokio::io::duplex(64);
        let mut conn = Conn::new(near, shared(60), PEER).with_cutoff(cutoff.clone());
        conn.mark_playback();
        let reader = tokio::spawn(async move {
            let mut buf = [0; 64];
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if far.read(&mut buf).await.unwrap_or(0) == 0 {
                    break;
                }
            }
        });
        let trigger = cutoff.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            trigger.trigger();
        });
        let started = Instant::now();
        let error = conn.write_all(&[0; 4096]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "server shutting down");
        assert_eq!(started.elapsed(), Duration::from_millis(250));
        reader.abort();

        // Vectored writes and late playback connections fail immediately after the cutoff.
        let vectored_err = conn
            .write_vectored(&[io::IoSlice::new(b"more")])
            .await
            .unwrap_err();
        assert_eq!(vectored_err.kind(), io::ErrorKind::TimedOut);

        let (near_late, _far_late) = tokio::io::duplex(64);
        let mut conn_late = Conn::new(near_late, shared(60), PEER).with_cutoff(cutoff.clone());
        conn_late.mark_playback();
        let late_start = Instant::now();
        let late_err = conn_late.write_all(&[0; 1024]).await.unwrap_err();
        assert_eq!(late_err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(late_start.elapsed(), Duration::ZERO);

        // Unmarked (non-playback) connections keep writing cleanly after the cutoff fires.
        conn_ok.write_all(b"still-ok").await.unwrap();
        let mut after = [0; 8];
        far_ok.read_exact(&mut after).await.unwrap();
        assert_eq!(&after, b"still-ok");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_client_drops_body_on_shutdown_cutoff() {
        struct Dropped(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }

        static CHUNK: [u8; 64 * 1024] = [0; 64 * 1024];
        let (drop_tx, drop_rx) = tokio::sync::oneshot::channel();
        let (sent_tx, sent_rx) = tokio::sync::oneshot::channel();
        let guard = Arc::new(std::sync::Mutex::new(Some(Dropped(Some(drop_tx)))));
        let first_sent = Arc::new(std::sync::Mutex::new(Some(sent_tx)));
        let app = axum::Router::new()
            .route(
                "/play",
                axum::routing::get(
                    move |axum::Extension(playback): axum::Extension<PlaybackMark>| {
                        playback.mark();
                        let dropped = guard.lock().unwrap().take();
                        let first_sent = Arc::clone(&first_sent);
                        let chunks = futures_util::stream::repeat_with(move || {
                            let _ = &dropped;
                            if let Some(tx) = first_sent.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            Ok::<_, Infallible>(axum::body::Bytes::from_static(&CHUNK))
                        });
                        async move { axum::body::Body::from_stream(chunks) }
                    },
                ),
            )
            .route(
                "/short-play",
                axum::routing::get(
                    |axum::Extension(playback): axum::Extension<PlaybackMark>| async move {
                        playback.mark();
                        "ok"
                    },
                ),
            )
            .route("/api", axum::routing::get(|| async { "unrelated-ok" }));
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let cutoff = WriteCutoff::new();
        // Normal WRITE_TIMEOUT is 60 s; only `cutoff` can drop the body within 5 s.
        let listener = Listener::new(tcp, shared(60)).with_cutoff(cutoff.clone());
        tokio::spawn(async move { axum::serve(listener, WithPeer(app)).await });

        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET /play HTTP/1.1\r\nhost: test\r\n\r\n")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), sent_rx)
            .await
            .expect("handler started streaming")
            .unwrap();

        // Reuse one keep-alive connection for a playback request followed by a non-playback
        // request after cutoff fires: Peer::call must clear the playback flag on the new request.
        let mut reuse = TcpStream::connect(addr).await.unwrap();
        reuse
            .write_all(b"GET /short-play HTTP/1.1\r\nhost: test\r\n\r\n")
            .await
            .unwrap();
        // TCP keeps no write boundaries: read until the headers and the 2-byte body are in,
        // without waiting for EOF so the connection stays open for `/api`.
        let mut first = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut buf = [0_u8; 256];
            while !first.ends_with(b"\r\n\r\nok") {
                let n = reuse.read(&mut buf).await.unwrap();
                assert!(
                    n > 0,
                    "connection closed before the /short-play response ended"
                );
                first.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .expect("/short-play response arrives");
        assert!(first.starts_with(b"HTTP/1.1 200 OK\r\n"));

        cutoff.trigger();
        tokio::time::timeout(Duration::from_secs(5), drop_rx)
            .await
            .expect("the body drops promptly once the shutdown cutoff fires")
            .unwrap();
        drop(client);

        reuse
            .write_all(b"GET /api HTTP/1.1\r\nhost: test\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut api_reply = String::new();
        tokio::time::timeout(Duration::from_secs(5), reuse.read_to_string(&mut api_reply))
            .await
            .expect("non-playback response completes after cutoff")
            .unwrap();
        assert!(api_reply.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(api_reply.ends_with("unrelated-ok"));
    }
}
