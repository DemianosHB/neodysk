use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use infinidysk_core::wait::{Wait, age, now_ns};
use rustls::ClientConfig;
use rustls::client::UnbufferedClientConnection;
use rustls::pki_types::ServerName;
#[cfg(not(turmoil))]
use socket2::{SockRef, TcpKeepalive};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::article::{Body, Expect, field};
use crate::framing::{self, BodyFramer, Section, Step, is_terminator, parse_ypart};
use crate::pool::Pipeline;
use crate::sim::{Instant, TcpStream};
use crate::transport::{DrainOutcome, Metered};
use crate::{Bandwidth, Credentials, Error, Usage, Workload, resolve, tls};

/// Socket read buffer; large enough that one TLS record batch fits per fill.
pub(crate) const READ_BUFFER_LEN: usize = 128 * 1024;
/// Longest header/status line accepted.
const MAX_LINE_LEN: u64 = framing::MAX_LINE_LEN as u64;
/// A conservative bound on the NNTP bytes one connect attempt counts, failed or not.
pub const SETUP_ATTEMPT_MAX_BYTES: u64 = 3 * MAX_LINE_LEN + 2 * READ_BUFFER_LEN as u64;
/// A conservative bound on the NNTP bytes one closing socket's QUIT counts.
pub const QUIT_MAX_BYTES: u64 = MAX_LINE_LEN + 2 * READ_BUFFER_LEN as u64;
/// RFC 3977 caps message-ids at 250 octets.
const MAX_MESSAGE_ID_LEN: usize = 250;
const OTHER_PART: Error = Error::Yenc("article is another part of the file");
/// Reply text kept on [`Error::Status`] and [`Error::AuthRejected`].
const MAX_REPLY_LEN: usize = 120;
/// Longest TCP connect to an address with another one after it; also at most half the
/// time left, so a silent address cannot use up the connect deadline.
const ADDRESS_WAIT: Duration = Duration::from_secs(5);
/// Longest goodbye: QUIT, its reply and the close. A provider that is slow to answer
/// only loses the reply.
const QUIT_WAIT: Duration = Duration::from_secs(2);
/// Longest wait for a byte of a reply nobody waits for any more. Draining keeps a
/// connection in step for its next request; a provider that went silent is not worth
/// holding a connection and its download permit for the whole read timeout.
const DRAIN_STALL: Duration = Duration::from_secs(2);
/// Floor for the status-line timeout once a request is at the head of its connection
/// (`Phase::Reply`), scaled as `timeout / 3` and capped at the endpoint timeout.
const MIN_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// Floor for active socket wait before checking whether a body transfer is trickling,
/// scaled as `timeout / 6` and capped at the endpoint timeout.
const MIN_PROGRESS_GRACE: Duration = Duration::from_secs(5);
/// Minimum body receive rate (decimal bytes/s) over each `progress_grace` window of
/// active socket wait (excluding configured bandwidth pacing) before declaring the
/// connection stalled. Catches zombie tricklers while tolerating 50 connections sharing
/// a 0.25 MB/s link with uneven TCP sharing.
const MIN_BODY_BPS: u64 = 500;

fn reply_timeout_for(timeout: Duration) -> Duration {
    (timeout / 3).max(MIN_REPLY_TIMEOUT).min(timeout)
}

fn progress_grace_for(timeout: Duration) -> Duration {
    (timeout / 6).max(MIN_PROGRESS_GRACE).min(timeout)
}

/// Tries `addrs` in order, one at a time, until one connects by `deadline`. The last
/// address gets all the time left.
async fn connect_addresses<C, A>(
    addrs: &[std::net::SocketAddr],
    deadline: tokio::time::Instant,
    mut connect: C,
) -> Result<TcpStream, Error>
where
    C: FnMut(std::net::SocketAddr) -> A,
    A: Future<Output = io::Result<TcpStream>>,
{
    let mut last = None;
    for (i, &addr) in addrs.iter().enumerate() {
        let now = tokio::time::Instant::now();
        let Some(left) = deadline
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
        else {
            return Err(Error::Timeout);
        };
        let until = if i + 1 < addrs.len() {
            now + ADDRESS_WAIT.min(left / 2)
        } else {
            deadline
        };
        match tokio::time::timeout_at(until, connect(addr)).await {
            Ok(Ok(tcp)) => return Ok(tcp),
            Ok(Err(error)) => last = Some(Error::Io(error)),
            Err(_) => last = Some(Error::Timeout),
        }
    }
    Err(last.unwrap_or_else(|| {
        Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "could not resolve to any address",
        ))
    }))
}

/// What a connection is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nothing to do.
    Idle,
    /// Waiting for the provider to answer its oldest request.
    Reply,
    /// Receiving a body.
    Transfer,
    /// Held to the download limit.
    Bandwidth,
    /// Reading a reply nobody waits for any more.
    Draining,
}

impl Phase {
    const ALL: [Self; 5] = [
        Self::Idle,
        Self::Reply,
        Self::Transfer,
        Self::Bandwidth,
        Self::Draining,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Reply => "reply",
            Self::Transfer => "transfer",
            Self::Bandwidth => "bandwidth",
            Self::Draining => "draining",
        }
    }
}

/// Where a connect failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Resolve,
    Tcp,
    Proxy,
    Tls,
    Greeting,
    Auth,
}

impl Stage {
    /// Whether the server had accepted the TCP connection.
    pub(crate) const fn reached(self) -> bool {
        matches!(self, Self::Tls | Self::Greeting | Self::Auth)
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Resolve => "resolve",
            Self::Tcp => "tcp",
            Self::Proxy => "proxy",
            Self::Tls => "tls",
            Self::Greeting => "greeting",
            Self::Auth => "auth",
        }
    }
}

/// Wire silence of a connection's diagnostic reads. Local bandwidth pacing, decode work
/// and time without a request are not silence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Silence {
    /// Longest silence, including one still in progress.
    pub longest: Duration,
    /// Silences of at least the configured threshold, including one still in progress.
    pub stalls: u32,
}

#[derive(Default)]
struct Quiet {
    pending: Option<u64>,
    stall: u64,
    longest: u64,
    stalls: u32,
}

/// Live state of one connection, shared with its pool.
pub(crate) struct Link {
    pub(crate) id: u32,
    phase: AtomicU8,
    /// Still draining earlier replies, but no longer eligible for dispatch.
    pub(crate) write_broken: AtomicBool,
    /// Commands sent behind other replies fail while those still arrive.
    #[cfg(test)]
    pub(crate) fail_followers: AtomicBool,
    /// Nanoseconds until the replies it was asked for have arrived, as its worker last
    /// estimated. `0` when it owes none or has not counted its last fetch yet.
    backlog: AtomicU64,
    /// [`now_ns`] stamps: when `phase` began, and when the last byte arrived.
    since: AtomicU64,
    last_byte: AtomicU64,
    /// The caller of the reply being read has left; see [`DRAIN_STALL`].
    left: AtomicBool,
    /// The last read ended because the local [`DRAIN_STALL`] cutoff expired before the
    /// read's own budget.
    drain_cut: AtomicBool,
    /// Wakes a read waiting on the socket when `left` is set.
    leaving: Notify,
    /// Wire silence of diagnostic reads.
    quiet: Mutex<Quiet>,
}

impl Link {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            phase: AtomicU8::new(Phase::Idle as u8),
            write_broken: AtomicBool::new(false),
            #[cfg(test)]
            fail_followers: AtomicBool::new(false),
            backlog: AtomicU64::new(0),
            since: AtomicU64::new(now_ns()),
            last_byte: AtomicU64::new(0),
            left: AtomicBool::new(false),
            drain_cut: AtomicBool::new(false),
            leaving: Notify::new(),
            quiet: Mutex::default(),
        }
    }

    /// Starts a new diagnostic silence window. A read already pending counts from now.
    pub(crate) fn watch(&self, stall: Duration) {
        let mut quiet = self.quiet.lock().unwrap_or_else(PoisonError::into_inner);
        *quiet = Quiet {
            pending: quiet.pending.map(|_| now_ns()),
            stall: u64::try_from(stall.as_nanos()).unwrap_or(u64::MAX),
            ..Quiet::default()
        };
    }

    pub(crate) fn socket_wait(&self, pending: bool, now: u64) {
        let mut quiet = self.quiet.lock().unwrap_or_else(PoisonError::into_inner);
        if pending {
            quiet.pending.get_or_insert(now);
        } else if let Some(start) = quiet.pending.take() {
            let gap = now.saturating_sub(start);
            quiet.longest = quiet.longest.max(gap);
            quiet.stalls = quiet.stalls.saturating_add(u32::from(gap >= quiet.stall));
        }
    }

    pub(crate) fn record_byte(&self, now: u64) {
        self.last_byte.store(now, Ordering::Relaxed);
    }

    /// Counts a pending wait once, in the same snapshot as the completed waits.
    pub(crate) fn silence(&self) -> Silence {
        let quiet = self.quiet.lock().unwrap_or_else(PoisonError::into_inner);
        if quiet.stall == 0 {
            return Silence::default();
        }
        let ongoing = quiet
            .pending
            .map_or(0, |start| now_ns().saturating_sub(start));
        Silence {
            longest: Duration::from_nanos(quiet.longest.max(ongoing)),
            stalls: quiet
                .stalls
                .saturating_add(u32::from(ongoing >= quiet.stall)),
        }
    }

    pub(crate) fn set_backlog(&self, time: Duration) {
        let nanos = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX);
        self.backlog.store(nanos, Ordering::Relaxed);
    }

    /// When a command sent now could be answered at the earliest, in nanoseconds.
    pub(crate) fn backlog(&self) -> u64 {
        self.backlog.load(Ordering::Relaxed)
    }

    /// The caller of the reply being read has left: the rest of it is drained, and a
    /// silent provider is given up on after [`DRAIN_STALL`].
    pub(crate) fn leave(&self) {
        self.left.store(true, Ordering::Relaxed);
        // Keep `since` intact so a socket already suspected stalled stays suspected,
        // and leave `Phase::Bandwidth` to restore `Phase::Draining` when pacing ends.
        if matches!(self.phase(), Phase::Reply | Phase::Transfer) {
            self.phase.store(Phase::Draining as u8, Ordering::Release);
        }
        self.leaving.notify_waiters();
    }

    pub(crate) fn set(&self, phase: Phase) {
        self.since.store(now_ns(), Ordering::Relaxed);
        self.phase.store(phase as u8, Ordering::Relaxed);
    }

    fn phase(&self) -> Phase {
        Phase::ALL
            .get(usize::from(self.phase.load(Ordering::Relaxed)))
            .copied()
            .unwrap_or(Phase::Idle)
    }

    pub(crate) fn view(&self, requests: usize) -> ConnectionStats {
        ConnectionStats {
            id: self.id,
            phase: self.phase(),
            elapsed: age(self.since.load(Ordering::Relaxed)).unwrap_or_default(),
            since_byte: age(self.last_byte.load(Ordering::Relaxed)),
            requests,
        }
    }
}

/// One open connection, as [`ProviderStats`](crate::ProviderStats) lists it.
#[derive(Clone, Copy, Debug)]
pub struct ConnectionStats {
    /// Unique for the process lifetime; matches trace `connection` fields.
    pub id: u32,
    pub phase: Phase,
    /// How long it has been in `phase`.
    pub elapsed: Duration,
    /// Time since it last received a byte; `None` before the first.
    pub since_byte: Option<Duration>,
    /// Requests on it, the one being answered included.
    pub requests: usize,
}

/// Receives a body's decoded bytes as they arrive, as `(offset, chunk)`, for a reader
/// that cannot wait for the whole article. Nothing is copied until `wanted` is set; the
/// first chunk after that starts at offset 0 and holds everything decoded so far. A
/// retry on another provider starts again at offset 0. Bytes are sent before the
/// article's CRC is checked.
#[derive(Clone)]
pub struct Progress {
    pub tx: tokio::sync::mpsc::UnboundedSender<(usize, Bytes)>,
    /// Set by the reader once it may read this body before the whole article is in.
    /// Never cleared.
    pub wanted: Arc<AtomicBool>,
    /// Promoted by the reader once it is blocked on this fetch: its download permit is then
    /// served in the blocking lane, before every read-ahead waiter, so the first byte of a
    /// read never queues behind the bulk of parallel ones (#386, #487). Only a short step
    /// back demotes its old head, and not while another reader shares the fetch.
    pub demand: Arc<crate::Demand>,
    /// The read's watch, to accumulate the fetch's download-permit wait into the read's
    /// metrics (#386).
    pub watch: Option<Arc<infinidysk_core::wait::Watch>>,
}

/// How to reach and log in to one provider. Build once and share: TLS sessions are
/// resumed across connections made from the same endpoint.
#[derive(Clone)]
pub struct Endpoint {
    host: String,
    port: u16,
    tls: Option<(Arc<ClientConfig>, ServerName<'static>)>,
    credentials: Option<Credentials>,
    timeout: Duration,
    usage: Option<Arc<Usage>>,
    bandwidth: Option<Arc<Bandwidth>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMode {
    Plain,
    /// Implicit TLS with certificate and hostname verification.
    Verified,
    /// Implicit TLS that accepts any certificate.
    Unverified,
}

impl Endpoint {
    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    pub(crate) const fn port(&self) -> u16 {
        self.port
    }

    pub const fn usage(&self) -> Option<&Arc<Usage>> {
        self.usage.as_ref()
    }

    pub(crate) const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Counts every byte read on connections from this endpoint into `usage`.
    #[must_use]
    pub fn with_usage(mut self, usage: Arc<Usage>) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Holds reads on connections from this endpoint to `bandwidth`'s limit.
    #[must_use]
    pub fn with_bandwidth(mut self, bandwidth: Arc<Bandwidth>) -> Self {
        self.bandwidth = Some(bandwidth);
        self
    }

    /// `timeout` bounds the whole connect and login, and every later single read or
    /// write.
    pub fn new(
        host: impl Into<String>,
        port: u16,
        tls: TlsMode,
        credentials: Option<Credentials>,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let host = host.into();
        let tls = match tls {
            TlsMode::Plain => None,
            TlsMode::Verified | TlsMode::Unverified => {
                let name = ServerName::try_from(host.clone())
                    .map_err(|_| Error::InvalidArgument("host"))?;
                let config = tls::client_config(tls == TlsMode::Verified)?;
                Some((Arc::new(config), name))
            }
        };
        Ok(Self {
            host,
            port,
            tls,
            credentials,
            timeout,
            usage: None,
            bandwidth: None,
        })
    }
}

/// One NNTP connection. BODY and STAT requests may be pipelined: queue with
/// [`send_body`](Self::send_body) / [`send_stat`](Self::send_stat),
/// [`flush`](Self::flush), then read the replies in order with
/// [`read_body`](Self::read_body) / [`read_stat`](Self::read_stat). A 222 or 223 that
/// names another article than the one its request asked for fails as
/// [`Error::WrongArticle`].
pub struct Connection {
    stream: Metered,
    line: Vec<u8>,
    write_buf: Vec<u8>,
    /// Message-ids of the requests sent or queued and not yet answered, oldest first.
    pending: VecDeque<String>,
    timeout: Duration,
    timing: Timing,
    bandwidth: Option<Arc<Bandwidth>>,
    /// A body read's no-progress watchdog: how long any read may take without new bytes,
    /// and when the last ones arrived. `None` between requests.
    watchdog: Option<(Duration, Instant)>,
}

/// Where the last body read spent its time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    /// Spent decoding yEnc and checking the CRC.
    pub decode: Duration,
}

impl Connection {
    /// Timing of the last [`read_body`](Self::read_body).
    #[must_use]
    pub const fn timing(&self) -> Timing {
        self.timing
    }

    pub(crate) fn link(&self) -> &Arc<Link> {
        &self.stream.link
    }

    /// Detaches the underlying TCP socket from the current Tokio reactor so the
    /// connection can move to another NNTP I/O shard without dropping TLS or buffered bytes.
    pub(crate) fn detach_tcp(&mut self) -> io::Result<()> {
        self.stream.tcp.detach()
    }

    /// Re-attaches a previously detached TCP socket to the currently entered Tokio reactor.
    pub(crate) fn attach_tcp(&mut self) -> io::Result<()> {
        self.stream.tcp.attach()
    }

    /// Starts reading the reply to the oldest request: `wait` hears of its progress,
    /// `left` says its caller already left, `watch` measures wire silence, and `progress`
    /// records metered wire bytes consumed for this reply. Until [`served`](Self::served).
    pub(crate) fn serve(
        &mut self,
        wait: Option<Arc<Wait>>,
        left: bool,
        watch: bool,
        progress: Option<Arc<AtomicU64>>,
    ) {
        let tcp = &mut self.stream.tcp;
        tcp.wait.clone_from(&wait);
        if tcp.watch && !watch {
            // A timeout can end a reply while its socket read is still pending.
            tcp.link.socket_wait(false, now_ns());
        }
        tcp.watch = watch;
        self.stream.wait = wait;
        self.stream.diag_base = self.stream.consumed;
        self.stream.diag_progress = progress;
        self.stream.link.left.store(left, Ordering::Relaxed);
        self.stream.link.drain_cut.store(false, Ordering::Relaxed);
    }

    /// Ends [`serve`](Self::serve) and takes this reply's timing, so a failure before
    /// the next read cannot inherit it. The flag marks a [`DRAIN_STALL`] cut.
    pub(crate) fn served(&mut self) -> (bool, Timing) {
        let drain_cut = self.stream.link.drain_cut.load(Ordering::Relaxed);
        self.serve(None, false, false, None);
        (drain_cut, std::mem::take(&mut self.timing))
    }

    /// Reply bytes metered on this connection so far.
    pub(crate) const fn consumed(&self) -> u64 {
        self.stream.consumed
    }

    /// Bounds a body read's reads by a no-progress watchdog: any read that sees no new
    /// bytes for `budget` fails as [`Error::Timeout`], so a stalled body ends and the
    /// next provider is asked instead. `None` (the default) keeps only the endpoint
    /// timeout.
    pub(crate) fn arm_watchdog(&mut self, budget: Option<Duration>) {
        self.watchdog = budget.map(|budget| (budget, Instant::now()));
    }

    /// The budget of one read under the armed watchdog, `None` for only `limit` and the
    /// endpoint timeout.
    fn watchdog_budget_left(&self) -> Option<Duration> {
        let (budget, last) = self.watchdog.as_ref()?;
        Some(budget.saturating_sub(last.elapsed()))
    }

    /// New bytes arrived: the watchdog's budget starts over.
    fn progressed(watchdog: &mut Option<(Duration, Instant)>) {
        if let Some((_, last)) = watchdog {
            *last = Instant::now();
        }
    }

    /// Connects, reads the greeting and authenticates.
    pub async fn connect(endpoint: &Endpoint) -> Result<Self, Error> {
        Self::connect_staged(endpoint)
            .await
            .map_err(|(_, error)| error)
    }

    /// [`connect`](Self::connect), with the stage a failure happened in.
    pub(crate) async fn connect_staged(endpoint: &Endpoint) -> Result<Self, (Stage, Error)> {
        Self::connect_staged_until(endpoint, tokio::time::Instant::now() + endpoint.timeout).await
    }

    /// [`connect_staged`](Self::connect_staged), with all of it ending by `deadline`.
    pub(crate) async fn connect_staged_until(
        endpoint: &Endpoint,
        deadline: tokio::time::Instant,
    ) -> Result<Self, (Stage, Error)> {
        let mut stage = Stage::Resolve;
        match tokio::time::timeout_at(deadline, Self::connect_at(endpoint, &mut stage, deadline))
            .await
        {
            Ok(result) => result.map_err(|error| (stage, error)),
            Err(_) => Err((stage, Error::Timeout)),
        }
    }

    async fn connect_at(
        endpoint: &Endpoint,
        stage: &mut Stage,
        deadline: tokio::time::Instant,
    ) -> Result<Self, Error> {
        let timeout_after = endpoint.timeout;
        let started = Instant::now();
        // A configured outbound proxy resolves the destination remotely (socks5h), so on
        // that path the provider host is not resolved locally; the proxy host is.
        let proxy = infinidysk_proxy::global()
            .proxy_for(&endpoint.host)
            .cloned();
        let (addrs, resolved) = match &proxy {
            Some(proxy) => (
                resolve::PROVIDERS
                    .resolve(proxy.host(), proxy.port(), resolve::system)
                    .await?,
                Instant::now(),
            ),
            None => (
                resolve::PROVIDERS
                    .resolve(&endpoint.host, endpoint.port, resolve::system)
                    .await?,
                Instant::now(),
            ),
        };
        *stage = Stage::Tcp;
        let tcp = connect_addresses(&addrs, deadline, TcpStream::connect).await?;
        let connected = Instant::now();
        let tcp = match proxy {
            Some(_) => {
                *stage = Stage::Proxy;
                infinidysk_proxy::socks5_connect(
                    tcp,
                    &endpoint.host,
                    endpoint.port,
                    None,
                    timeout_after,
                )
                .await
                .map_err(Error::Proxy)?
            }
            None => tcp,
        };
        let peer = tcp.peer_addr().ok();
        tcp.set_nodelay(true)?;
        // A simulated socket has no file descriptor, so the keepalive setup through
        // socket2 is compiled out; set_nodelay stays (turmoil implements it as a no-op).
        #[cfg(not(turmoil))]
        SockRef::from(&tcp).set_tcp_keepalive(
            &TcpKeepalive::new()
                .with_time(Duration::from_secs(60))
                .with_interval(Duration::from_secs(5))
                .with_retries(3),
        )?;
        *stage = Stage::Tls;
        let link = Arc::new(Link::new());
        let tls = match &endpoint.tls {
            None => None,
            Some((config, name)) => Some(UnbufferedClientConnection::new(
                Arc::clone(config),
                name.clone(),
            )?),
        };
        let mut conn = Self {
            stream: Metered::new(tcp, tls, endpoint.usage.clone(), link),
            line: Vec::with_capacity(1024),
            write_buf: Vec::with_capacity(4096),
            pending: VecDeque::new(),
            timeout: timeout_after,
            timing: Timing::default(),
            // Set after login, so the connect deadline never covers a local limit wait.
            bandwidth: None,
            watchdog: None,
        };
        let resumed = timeout(timeout_after, conn.stream.handshake())
            .await
            .map_err(|_| Error::Timeout)??;
        let secured = Instant::now();
        *stage = Stage::Greeting;
        match conn.read_status().await? {
            200 | 201 => {}
            code => {
                let reply = conn.reply();
                return Err(match greeting_reply(code, &reply) {
                    Refusal::Limit => Error::ConnectionLimit { code, reply },
                    _ => Error::Status { code, reply },
                });
            }
        }
        let greeted = Instant::now();
        *stage = Stage::Auth;
        if let Some(credentials) = &endpoint.credentials {
            conn.authenticate(credentials).await?;
        }
        // Login bytes stay unpaid until the first read after this.
        conn.bandwidth = endpoint.bandwidth.clone();
        let ms = |from: Instant, to: Instant| to.duration_since(from).as_millis();
        tracing::debug!(
            host = endpoint.host.as_str(),
            peer = ?peer,
            dns_ms = ms(started, resolved),
            tcp_ms = ms(resolved, connected),
            tls_ms = ms(connected, secured),
            tls_resumed = resumed,
            greeting_ms = ms(secured, greeted),
            auth_ms = ms(greeted, Instant::now()),
            total_ms = ms(started, Instant::now()),
            "connection opened"
        );
        Ok(conn)
    }

    /// Requests not yet answered by [`read_body`](Self::read_body).
    #[must_use]
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Fetches and decodes one body (message-id without angle brackets).
    pub async fn body(&mut self, message_id: &str) -> Result<Body, Error> {
        self.send_body(message_id)?;
        self.flush().await?;
        self.read_body().await
    }

    /// Queues a BODY command; nothing is sent until [`flush`](Self::flush).
    pub fn send_body(&mut self, message_id: &str) -> Result<(), Error> {
        self.queue(b"BODY <", message_id)
    }

    /// Queues a STAT command; nothing is sent until [`flush`](Self::flush).
    pub fn send_stat(&mut self, message_id: &str) -> Result<(), Error> {
        self.queue(b"STAT <", message_id)
    }

    fn queue(&mut self, command: &[u8], message_id: &str) -> Result<(), Error> {
        validate_message_id(message_id)?;
        self.write_buf.extend_from_slice(command);
        self.write_buf.extend_from_slice(message_id.as_bytes());
        self.write_buf.extend_from_slice(b">\r\n");
        self.pending.push_back(message_id.to_owned());
        Ok(())
    }

    /// Reads the reply to the oldest pending STAT request: `Ok` when the article exists.
    pub async fn read_stat(&mut self) -> Result<(), Error> {
        self.read_stat_pipelined(None).await
    }

    pub(crate) async fn read_stat_pipelined(
        &mut self,
        pipeline: Option<&mut Pipeline>,
    ) -> Result<(), Error> {
        let requested = self.take_pending()?;
        let mut remaining = self.reply_timeout();
        self.read_line_budget(&mut remaining, pipeline).await?;
        match self.status()? {
            223 => check_reply_id(&self.line, &requested),
            423 | 430 | 451 => Err(Error::NotFound),
            code => Err(self.unexpected(code)),
        }
    }

    fn reply_timeout(&self) -> Duration {
        reply_timeout_for(self.timeout)
    }

    fn progress_grace(&self) -> Duration {
        progress_grace_for(self.timeout)
    }

    fn take_pending(&mut self) -> Result<String, Error> {
        self.pending
            .pop_front()
            .ok_or(Error::InvalidArgument("no pending request"))
    }

    /// Waits silently on an idle connection until the provider closes it or sends
    /// something unasked (an idle-timeout notice); either way the connection is done.
    /// Sends nothing, since downloaders never ping idle connections. Cancel safe: it
    /// consumes no bytes, so a request may still use the connection if this loses a race.
    pub(crate) async fn hung_up(&mut self) {
        self.stream.hung_up().await;
    }

    /// After [`hung_up`](Self::hung_up): why the provider ended the connection.
    pub(crate) async fn hang_up_reason(&mut self) -> Error {
        match timeout(QUIT_WAIT, self.read_status()).await {
            Ok(Ok(code)) => self.unexpected(code),
            Ok(Err(error)) => error,
            Err(_) => Error::Timeout,
        }
    }

    /// Ends the connection the way downloaders do: QUIT, the 205 reply, then a clean
    /// close. Best effort within [`QUIT_WAIT`]. With replies still owed it only closes,
    /// since QUIT would queue behind them.
    pub async fn quit(self) {
        let _ = self.quit_inner().await;
    }

    /// `Ok(true)` after QUIT, its 205 reply and socket shutdown; `Ok(false)` when replies
    /// were still owed and only the socket could be closed.
    pub(crate) async fn quit_inner(mut self) -> Result<bool, Error> {
        if !self.pending.is_empty() {
            return Ok(false);
        }
        self.write_buf.clear();
        self.write_buf.extend_from_slice(b"QUIT\r\n");
        match timeout(QUIT_WAIT, async {
            self.flush().await?;
            let code = self.read_status().await?;
            if code != 205 {
                return Err(self.unexpected(code));
            }
            self.stream.shutdown().await?;
            Ok::<(), Error>(())
        })
        .await
        {
            Ok(result) => result.map(|()| true),
            Err(_) => Err(Error::Timeout),
        }
    }

    /// Sends all queued commands in one write.
    pub async fn flush(&mut self) -> Result<(), Error> {
        if self.write_buf.is_empty() {
            return Ok(());
        }
        timeout(self.timeout, self.stream.write_all_flushed(&self.write_buf))
            .await
            .map_err(|_| Error::Timeout)??;
        self.write_buf.clear();
        Ok(())
    }

    /// The tail was only partially written and is now at the head. Its
    /// original caller can still leave during this wait.
    pub(crate) async fn finish_follower(&mut self) -> Result<(), Error> {
        if self.stream.writing_follower() {
            let link = Arc::clone(self.link());
            bounded(&link, self.timeout, self.stream.flush_tx()).await?;
        }
        Ok(())
    }

    /// Writes the queued command as far as the socket takes it, without waiting.
    pub(crate) fn poll_follower(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Leave an outstanding TLS control flight to the read loop. This
        // poll is opportunistic and must not consume a request in that case.
        if self.stream.control_pending() {
            return Poll::Pending;
        }
        // All progress lives on the connection. Once staged, polling again
        // resumes at the TCP offset without encrypting the same command twice.
        let write = async {
            if !self.write_buf.is_empty() {
                let staged = self.stream.stage_follower(&self.write_buf);
                self.write_buf.clear();
                if let Err(error) = staged {
                    self.stream.try_flush_alert().await;
                    return Err(error);
                }
            }
            if self.stream.writing_follower() {
                #[cfg(test)]
                if self.link().fail_followers.load(Ordering::Relaxed) {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                self.stream.flush_tx().await?;
            }
            Ok(())
        };
        let result = std::pin::pin!(write).poll(cx);
        match result {
            Poll::Ready(Err(error)) => {
                self.pending.pop_back();
                self.stream.clear_tx();
                Poll::Ready(Err(error))
            }
            // TLS wants to answer first, so a next command could not leave yet.
            Poll::Ready(Ok(())) if self.stream.control_pending() => Poll::Pending,
            result => result,
        }
    }

    /// One deadline covers all wakeups, including new commands and write
    /// readiness. Only inbound bytes count as progress on the current reply.
    async fn read_more(
        &mut self,
        link: &Link,
        budget: Duration,
        mut pipeline: Option<&mut Pipeline>,
    ) -> Result<usize, Error> {
        bounded(
            link,
            budget,
            std::future::poll_fn(|cx| {
                if let Some(pipe) = &mut pipeline {
                    pipe.drive(self, cx);
                }
                std::pin::pin!(self.stream.read_tcp_more()).poll(cx)
            }),
        )
        .await
    }

    /// Reads the reply to the oldest pending BODY request.
    pub async fn read_body(&mut self) -> Result<Body, Error> {
        self.read_body_with(None, None, || {}).await
    }

    /// [`read_body`](Self::read_body), sending decoded bytes to `progress` as they arrive
    /// once it is wanted.
    /// With `expect`, an article posted elsewhere (its `=ypart` offset
    /// does not fit) fails as [`Error::Placement`] before any byte reaches `progress`, and
    /// a mismatched announced length withholds progress until decoded length is known.
    /// `replied` runs once the status line is in.
    pub async fn read_body_with(
        &mut self,
        progress: Option<&Progress>,
        expect: Option<Expect>,
        replied: impl FnOnce(),
    ) -> Result<Body, Error> {
        self.read_body_for(Workload::Stream, progress, expect, false, |_| replied())
            .await
    }

    /// [`read_body_with`](Self::read_body_with), counting the decode buffer under
    /// `workload` so routine health checks stay apart from foreground decodes.
    /// `replied` gets the wait for the status line.
    pub(crate) async fn read_body_for(
        &mut self,
        workload: Workload,
        progress: Option<&Progress>,
        expect: Option<Expect>,
        needs_size: bool,
        replied: impl FnOnce(Duration),
    ) -> Result<Body, Error> {
        self.read_body_pipelined(workload, progress, expect, needs_size, None, replied)
            .await
    }

    pub(crate) async fn read_body_pipelined(
        &mut self,
        workload: Workload,
        progress: Option<&Progress>,
        expect: Option<Expect>,
        needs_size: bool,
        mut pipeline: Option<&mut Pipeline>,
        replied: impl FnOnce(Duration),
    ) -> Result<Body, Error> {
        let requested = self.take_pending()?;
        self.timing = Timing::default();
        let reply_limit = self.reply_timeout();
        let waited = Instant::now();
        // Pay any carried-over bandwidth debt before reading the status line.
        self.pay_pipelined(pipeline.as_deref_mut()).await;
        let mut remaining = reply_limit;
        self.read_line_budget(&mut remaining, pipeline.as_deref_mut())
            .await?;
        let code = self.status()?;
        // How long the status line took: a stalled provider shows here, not in the body.
        replied(waited.elapsed());
        let link = self.link();
        if link.phase() == Phase::Reply {
            link.set(Phase::Transfer);
        }
        match code {
            // Before any line of the article is read, so nothing of another article is
            // decoded, published or delivered.
            222 => check_reply_id(&self.line, &requested)?,
            // 451 is a provider-specific "article unavailable".
            423 | 430 | 451 => return Err(Error::NotFound),
            code => return Err(self.unexpected(code)),
        }

        let mut framer = BodyFramer::new(workload, expect).needs_size(needs_size);
        let progress_grace = self.progress_grace();
        let trailer_allowance = progress_grace / 2;
        let mut window_wait = Duration::ZERO;
        let mut window_bytes: u64 = 0;
        let mut trailer_until: Option<Duration> = None;
        // Socket wait left for the current stage before its headers must be in; every
        // stage but the data starts a fresh one.
        let mut section = framer.section();
        let mut head_left = reply_limit;
        loop {
            if framer.section() != section {
                section = framer.section();
                head_left = reply_limit;
            }
            let mut done = false;
            let mut failed: Option<Error> = None;
            let mut consumed_any = false;
            let link = Arc::clone(self.link());
            let drain = self.stream.drain_buffered(|chunk| {
                let started = Instant::now();
                let (used, step) = framer.advance(chunk);
                self.timing.decode += started.elapsed();
                consumed_any |= used > 0;
                window_bytes = window_bytes.saturating_add(used as u64);
                if let Some(progress) = progress
                    && let Some((at, bytes)) = framer.unsent()
                    && progress.wanted.load(Ordering::Relaxed)
                    && !progress.tx.is_closed()
                {
                    let _ = progress.tx.send((at, Bytes::from(bytes.to_vec())));
                    framer.mark_sent();
                }
                match step {
                    Step::Done => {
                        done = true;
                        (used, true)
                    }
                    Step::Failed(error) => {
                        failed = Some(error);
                        (used, true)
                    }
                    Step::More => (used, false),
                }
            });
            if consumed_any {
                Self::progressed(&mut self.watchdog);
            }
            match drain {
                Ok(DrainOutcome::Stopped) => {
                    if done {
                        break;
                    }
                    if let Some(error) = failed {
                        return Err(error);
                    }
                    // Buffered bytes left without a terminal step: pay and drain again.
                    self.pay_pipelined(pipeline.as_deref_mut()).await;
                }
                Ok(DrainOutcome::Eof) => return Err(framer.eof()),
                Ok(outcome @ (DrainOutcome::NeedFlush | DrainOutcome::NeedRead)) => {
                    if framer.section() != section {
                        section = framer.section();
                        head_left = reply_limit;
                    }
                    if outcome == DrainOutcome::NeedRead {
                        // Check and reset per `progress_grace` window only while more body
                        // bytes remain, so completed small articles are never discarded and a
                        // fast initial burst cannot mask a later mid-body trickle. NeedRead
                        // means all buffered input is consumed, which also covers a full
                        // decode buffer: bytes already received are not a stall. On a low-rate
                        // window, allow a bounded extra active-wait allowance
                        // (`trailer_allowance`) so a fragmented `=yend` trailer (e.g. `=` then
                        // `yend`) still completes even when headers overstated payload length.
                        if section == Section::Data
                            && !progress_grace.is_zero()
                            && window_wait >= progress_grace
                        {
                            let wait_ms =
                                u64::try_from(window_wait.as_millis()).unwrap_or(u64::MAX);
                            let slow = window_bytes.saturating_mul(1000)
                                < wait_ms.saturating_mul(MIN_BODY_BPS);
                            if slow {
                                if framer.is_discarding() {
                                    return Err(Error::Timeout);
                                }
                                let limit = *trailer_until
                                    .get_or_insert_with(|| window_wait + trailer_allowance);
                                if window_wait > limit {
                                    return Err(Error::Timeout);
                                }
                            } else {
                                trailer_until = None;
                                window_wait = Duration::ZERO;
                                window_bytes = 0;
                            }
                        }
                        self.pay_pipelined(pipeline.as_deref_mut()).await;
                    }
                    let budget = if section == Section::Data {
                        self.read_budget(self.timeout)
                    } else {
                        self.read_budget(head_left)
                    };
                    if budget.is_zero() {
                        return Err(Error::Timeout);
                    }
                    let started = Instant::now();
                    let res = if outcome == DrainOutcome::NeedFlush {
                        timeout(budget, self.stream.flush_tx())
                            .await
                            .map_err(|_| Error::Timeout)
                            .and_then(|result| result.map_err(Error::from))
                    } else {
                        self.read_more(&link, budget, pipeline.as_deref_mut())
                            .await
                            .map(|_| ())
                    };
                    let waited = started.elapsed();
                    res?;
                    if section == Section::Data {
                        window_wait = window_wait.saturating_add(waited);
                    } else {
                        head_left = head_left.saturating_sub(waited);
                    }
                }
                Err(error) => {
                    self.stream.try_flush_alert().await;
                    return Err(error.into());
                }
            }
        }
        // The last read is held to the limit too, as the trailer line it carries used to
        // do: a body that arrives in one read is not free.
        self.pay().await;
        Ok(framer.take_body())
    }

    /// Reads one article's yEnc header only (`=ybegin`, `=ypart`): the rest of the body is
    /// drained undecoded, so no article bytes are buffered or checked. The returned
    /// [`Body`] has an empty `data`; `announced` carries the part length from `=ypart`
    /// (`file_size` for a single-part article). With `begin`, an article for another
    /// part fails as [`Error::Yenc`], like
    /// [`read_body_with`](Self::read_body_with).
    pub async fn read_head_with(
        &mut self,
        begin: Option<u64>,
        replied: impl FnOnce(),
    ) -> Result<Body, Error> {
        self.take_pending()?;
        self.timing = Timing::default();
        let code = self.read_status().await?;
        replied();
        let link = self.link();
        if link.phase() == Phase::Reply {
            link.set(Phase::Transfer);
        }
        match code {
            222 => {}
            // 451 is a provider-specific "article unavailable".
            423 | 430 | 451 => return Err(Error::NotFound),
            code => return Err(self.unexpected(code)),
        }
        let (file_size, part, total) = loop {
            self.read_line().await?;
            if is_terminator(&self.line) {
                return Err(Error::Yenc("missing =ybegin"));
            }
            if self.line.starts_with(b"=ybegin ") {
                break (
                    field::<u64>(&self.line, b"size"),
                    field::<u32>(&self.line, b"part"),
                    field::<u32>(&self.line, b"total"),
                );
            }
        };
        let Some(file_size) = file_size else {
            return self.fail_drained(Error::Yenc("missing =ybegin size")).await;
        };
        let mut offset = 0u64;
        let mut part_size = None;
        // Read the next line rather than peeking at buffered bytes: a `=ypart` line
        // fragmented across reads still parses, and the line is consumed either way, so
        // the drain below continues right after it.
        self.read_line().await?;
        if self.line.starts_with(b"=ypart ") {
            match parse_ypart(&self.line) {
                Some((at, len)) => {
                    offset = at;
                    part_size = Some(len as u64);
                    if begin.is_some_and(|expected| expected != at) {
                        return self.fail_drained(OTHER_PART).await;
                    }
                }
                None => return self.fail_drained(Error::Yenc("invalid =ypart")).await,
            }
        } else if part.is_none() {
            part_size = Some(file_size);
        }
        // Drain the rest undecoded: only the header was asked for.
        self.drain().await?;
        Ok(Body {
            data: Vec::new().into(),
            offset,
            file_size,
            part,
            total,
            announced: part_size.unwrap_or(file_size),
        })
    }

    async fn authenticate(&mut self, credentials: &Credentials) -> Result<(), Error> {
        let Credentials { username, password } = credentials;
        if username.is_empty()
            || !username.bytes().all(|b| b.is_ascii_graphic())
            || password.bytes().any(|b| b == b'\r' || b == b'\n')
        {
            return Err(Error::InvalidArgument("credentials"));
        }

        self.write_buf.extend_from_slice(b"AUTHINFO USER ");
        self.write_buf.extend_from_slice(username.as_bytes());
        self.write_buf.extend_from_slice(b"\r\n");
        self.flush().await?;
        match self.read_status().await? {
            281 => return Ok(()),
            381 => {}
            code => return Err(self.login_failed(code, password)),
        }
        self.write_buf.extend_from_slice(b"AUTHINFO PASS ");
        self.write_buf.extend_from_slice(password.as_bytes());
        self.write_buf.extend_from_slice(b"\r\n");
        self.flush().await?;
        match self.read_status().await? {
            281 => Ok(()),
            code => Err(self.login_failed(code, password)),
        }
    }

    /// The budget of one read taking at most `limit`: also bounded by the armed
    /// watchdog and the endpoint timeout.
    fn read_budget(&self, limit: Duration) -> Duration {
        let limit = limit.min(self.timeout);
        match self.watchdog_budget_left() {
            Some(left) => limit.min(left),
            None => limit,
        }
    }

    /// Reads one full line, including its `\n`, into `self.line`.
    async fn read_line(&mut self) -> Result<(), Error> {
        let mut remaining = self.timeout;
        self.read_line_budget(&mut remaining, None).await
    }

    /// Reads one full line while debiting active socket wait from `remaining` (strictly
    /// excluding local bandwidth pacing in [`pay`](Self::pay)).
    async fn read_line_budget(
        &mut self,
        remaining: &mut Duration,
        mut pipeline: Option<&mut Pipeline>,
    ) -> Result<(), Error> {
        self.pay_pipelined(pipeline.as_deref_mut()).await;
        if remaining.is_zero() {
            return Err(Error::Timeout);
        }
        self.line.clear();
        let link = Arc::clone(self.link());
        loop {
            let mut too_long = false;
            let mut consumed_any = false;
            let drain = self.stream.drain_buffered(|chunk| {
                let budget = framing::MAX_LINE_LEN.saturating_sub(self.line.len());
                if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
                    if nl < budget {
                        self.line.extend_from_slice(&chunk[..=nl]);
                        consumed_any = true;
                        (nl + 1, true)
                    } else {
                        too_long = true;
                        (0, true)
                    }
                } else if chunk.len() >= budget {
                    too_long = true;
                    (0, true)
                } else {
                    self.line.extend_from_slice(chunk);
                    consumed_any = true;
                    (chunk.len(), false)
                }
            });
            if consumed_any {
                Self::progressed(&mut self.watchdog);
            }
            match drain {
                Ok(DrainOutcome::Stopped) => {
                    if too_long {
                        // Over-long line.
                        return Err(Error::Protocol);
                    }
                    if self.line.last() == Some(&b'\n') {
                        return Ok(());
                    }
                }
                Ok(DrainOutcome::Eof) => {
                    return Err(if self.line.is_empty() {
                        Error::Closed
                    } else {
                        // EOF mid-line.
                        Error::Protocol
                    });
                }
                Ok(DrainOutcome::NeedFlush) => {
                    if remaining.is_zero() {
                        return Err(Error::Timeout);
                    }
                    let budget = self.read_budget(*remaining);
                    let started = Instant::now();
                    let res = timeout(budget, self.stream.flush_tx())
                        .await
                        .map_err(|_| Error::Timeout)
                        .and_then(|result| result.map_err(Error::from));
                    *remaining = remaining.saturating_sub(started.elapsed());
                    res?;
                }
                Ok(DrainOutcome::NeedRead) => {
                    if remaining.is_zero() {
                        return Err(Error::Timeout);
                    }
                    let budget = self.read_budget(*remaining);
                    let started = Instant::now();
                    let res = self.read_more(&link, budget, pipeline.as_deref_mut()).await;
                    *remaining = remaining.saturating_sub(started.elapsed());
                    if res? > 0 {
                        Self::progressed(&mut self.watchdog);
                    }
                }
                Err(error) => {
                    self.stream.try_flush_alert().await;
                    return Err(error.into());
                }
            }
        }
    }

    /// Waits out the download limit for bytes already read. Outside the read timeout,
    /// so a slow limit never fails a healthy connection, and never counted as silence:
    /// the wait is our own, not the provider's.
    async fn pay(&mut self) {
        self.pay_pipelined(None).await;
    }

    async fn pay_pipelined(&mut self, mut pipeline: Option<&mut Pipeline>) {
        if let Some(bandwidth) = self.bandwidth.clone()
            && self.stream.unpaid > 0
        {
            let unpaid = std::mem::take(&mut self.stream.unpaid);
            let link = Arc::clone(&self.stream.link);
            let wait = self.stream.wait.clone();
            let (phase, since) = (link.phase(), link.since.load(Ordering::Relaxed));
            link.set(Phase::Bandwidth);
            if let Some(wait) = &wait {
                wait.pacing();
            }
            // New commands still go out while the limiter pauses inbound reads.
            let mut payment = std::pin::pin!(bandwidth.take(unpaid));
            std::future::poll_fn(|cx| {
                if let Some(pipe) = &mut pipeline {
                    pipe.drive(self, cx);
                }
                payment.as_mut().poll(cx)
            })
            .await;
            let now = now_ns();
            if let Some(wait) = &wait {
                wait.progressed(now);
            }
            let next = if link.left.load(Ordering::Relaxed) {
                Phase::Draining
            } else {
                phase
            };
            link.since.store(since, Ordering::Relaxed);
            link.phase.store(next as u8, Ordering::Release);
        }
    }

    async fn read_status(&mut self) -> Result<u16, Error> {
        let mut remaining = self.timeout;
        self.read_line_budget(&mut remaining, None).await?;
        self.status()
    }

    /// The status code of the reply line in `self.line`.
    fn status(&self) -> Result<u16, Error> {
        self.line
            .get(..3)
            .filter(|digits| digits.iter().all(u8::is_ascii_digit))
            .map(|digits| {
                digits
                    .iter()
                    .fold(0, |code, &d| code * 10 + u16::from(d - b'0'))
            })
            .ok_or(Error::Protocol)
    }

    fn unexpected(&self, code: u16) -> Error {
        Error::Status {
            code,
            reply: self.reply(),
        }
    }

    /// A failed AUTHINFO reply as a rejected login, a connection limit, or an
    /// unexplained status. Classified on the server's own words; the password is masked
    /// in the whole reply before it is cut to length, in case the server echoes it.
    fn login_failed(&self, code: u16, password: &str) -> Error {
        let text = String::from_utf8_lossy(self.line.get(3..).unwrap_or_default());
        let refusal = login_reply(code, &text);
        let reply = if password.is_empty() {
            clean_reply(&text)
        } else {
            clean_reply(&text.replace(password, "***"))
        };
        match refusal {
            Refusal::Limit => Error::ConnectionLimit { code, reply },
            Refusal::Login => Error::AuthRejected { code, reply },
            Refusal::Unexplained => Error::Status { code, reply },
        }
    }

    /// Text of the status line just read, cleaned for logs.
    fn reply(&self) -> Box<str> {
        clean_reply(&String::from_utf8_lossy(
            self.line.get(3..).unwrap_or_default(),
        ))
    }

    /// Skips lines through the article terminator, within one reply budget.
    async fn drain(&mut self) -> Result<(), Error> {
        let mut remaining = self.reply_timeout();
        while !is_terminator(&self.line) {
            self.read_line_budget(&mut remaining, None).await?;
        }
        Ok(())
    }

    /// Drains the rest of the article so the connection stays usable, then fails.
    async fn fail_drained<T>(&mut self, error: Error) -> Result<T, Error> {
        self.line.clear();
        self.drain().await?;
        Err(error)
    }
}

/// Waits for one socket read: [`Error::Timeout`] after `limit`, or after
/// [`DRAIN_STALL`] without a byte once the caller of the reply being read left,
/// whichever comes first. A line still trickling in keeps its read.
async fn bounded<T>(
    link: &Link,
    limit: Duration,
    read: impl Future<Output = io::Result<T>>,
) -> Result<T, Error> {
    let mut read = std::pin::pin!(read);
    // Buffered bytes need no timer.
    if let Poll::Ready(result) =
        std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx))).await
    {
        return Ok(result?);
    }
    let budget = tokio::time::Instant::now() + limit;
    let mut deadline = budget;
    let mut capped = false;
    loop {
        let leaving = link.leaving.notified();
        let mut leaving = std::pin::pin!(leaving);
        // Registered before `left` is checked, so a leave in between still wakes it.
        leaving.as_mut().enable();
        if !capped && link.left.load(Ordering::Relaxed) {
            capped = true;
            deadline = deadline.min(tokio::time::Instant::now() + DRAIN_STALL);
        }
        tokio::select! {
            biased;
            result = &mut read => return Ok(result?),
            () = tokio::time::sleep_until(deadline) => {
                // Silence counts from the last byte, not from the start of the read.
                let quiet = age(link.last_byte.load(Ordering::Relaxed))
                    .unwrap_or(DRAIN_STALL);
                let now = tokio::time::Instant::now();
                let next = budget.min(now + DRAIN_STALL.saturating_sub(quiet));
                if !capped || quiet >= DRAIN_STALL || next <= deadline {
                    if capped && deadline < budget && now < budget {
                        link.drain_cut.store(true, Ordering::Relaxed);
                    }
                    return Err(Error::Timeout);
                }
                deadline = next;
            }
            () = leaving, if !capped => {}
        }
    }
}

/// Reply text without control characters, trimmed and cut to [`MAX_REPLY_LEN`] bytes.
fn clean_reply(text: &str) -> Box<str> {
    let reply: String = text.chars().filter(|c| !c.is_control()).collect();
    let reply = reply.trim();
    let mut end = reply.len().min(MAX_REPLY_LEN);
    while !reply.is_char_boundary(end) {
        end -= 1;
    }
    reply[..end].into()
}

/// What a refused greeting or login says about the provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// No free connection for this account; the login itself may be fine.
    Limit,
    /// The credentials or the account were refused.
    Login,
    /// Nothing definite: treated like any other failed connect.
    Unexplained,
}

/// A greeting other than 200 or 201: only explicit connection-limit text is definite.
fn greeting_reply(code: u16, reply: &str) -> Refusal {
    if matches!(code, 400 | 481 | 482 | 502) && names_connection_limit(reply) {
        Refusal::Limit
    } else {
        Refusal::Unexplained
    }
}

/// A refused `AUTHINFO USER` or `AUTHINFO PASS`. Connection-limit text comes first:
/// providers send it with 481 too (as SABnzbd and the C# client also treat it).
fn login_reply(code: u16, reply: &str) -> Refusal {
    match code {
        400 | 481 | 482 | 502 if names_connection_limit(reply) => Refusal::Limit,
        // RFC 4643 §2.3.2: 481 rejected, 482 out of sequence; RFC 2980: 452 rejected.
        452 | 481 | 482 => Refusal::Login,
        500 | 502 if names_login_problem(reply) => Refusal::Login,
        _ => Refusal::Unexplained,
    }
}

/// "Too many connections", "connection limit (8) reached", "maximum 20 connections".
/// Byte and download quotas are account problems, not connection limits.
fn names_connection_limit(reply: &str) -> bool {
    let lower = reply.to_ascii_lowercase();
    if ["quota", "byte", "download"]
        .iter()
        .any(|w| lower.contains(w))
    {
        return false;
    }
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let connections = |w: &&str| matches!(*w, "connection" | "connections" | "sessions" | "logins");
    words.iter().enumerate().any(|(i, word)| {
        let ahead = |skip: usize, within: usize| words.iter().skip(i + skip).take(within);
        match *word {
            "connection" | "connections" => words.get(i + 1) == Some(&"limit"),
            "too" if words.get(i + 1) == Some(&"many") => {
                ahead(2, 3).any(|w| connections(w) || *w == "users")
            }
            "max" | "maximum" => ahead(1, 3).any(connections),
            _ => false,
        }
    })
}

/// Words a 500 or 502 to AUTHINFO uses for refused credentials or a closed account.
fn names_login_problem(reply: &str) -> bool {
    let lower = reply.to_ascii_lowercase();
    [
        "username",
        "password",
        "authen",
        "invalid",
        "access denied",
        "account",
        "expired",
        "suspended",
        "disabled",
        "credits",
        "paym",
        "quota",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

pub(crate) fn validate_message_id(message_id: &str) -> Result<(), Error> {
    if !is_message_id(message_id.as_bytes()) {
        return Err(Error::InvalidArgument("message-id"));
    }
    Ok(())
}

/// A message-id without its angle brackets that we would send.
fn is_message_id(id: &[u8]) -> bool {
    !id.is_empty()
        && id.len() <= MAX_MESSAGE_ID_LEN
        && id
            .iter()
            .all(|&b| b.is_ascii_graphic() && b != b'<' && b != b'>')
}

/// Checks the message-id a 222 or 223 status line names against the one requested.
/// The id is the first word after the code, or the second when the first is the article
/// number; later words are free text. A reply without one (`222 body follows`, `223 0`)
/// passes. A named id must match byte for byte: two ids differing only in case are two
/// articles. A word that starts like an id but is not one we could have sent (`<`, `<>`,
/// `<a`, `<a><b>`) fails as [`Error::Protocol`], never as another article.
fn check_reply_id(line: &[u8], requested: &str) -> Result<(), Error> {
    let mut words = line
        .get(3..)
        .unwrap_or_default()
        .split(u8::is_ascii_whitespace)
        .filter(|word| !word.is_empty());
    let mut word = words.next();
    if word.is_some_and(|w| w.iter().all(u8::is_ascii_digit)) {
        word = words.next();
    }
    let Some(word) = word.filter(|w| w.first() == Some(&b'<')) else {
        return Ok(());
    };
    match word.strip_prefix(b"<").and_then(|w| w.strip_suffix(b">")) {
        Some(id) if is_message_id(id) => {
            if id == requested.as_bytes() {
                Ok(())
            } else {
                Err(Error::WrongArticle)
            }
        }
        _ => Err(Error::Protocol),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinidysk_testkit::LoopbackServer;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// The process-wide outbound proxy is global state; serialize the tests that set
    /// it via `ProxyGuard` so a concurrent reset cannot clobber another test's proxy.
    static PROXY_GLOBAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct Dropped(Arc<AtomicBool>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn diagnostic_reader_counts_direct_reads_and_delegates_writes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let tcp = TcpStream::connect(listener.local_addr().expect("address"))
            .await
            .expect("connect");
        let mut metered = Metered::new(tcp, None, None, Arc::new(Link::new()));
        let progress = Arc::new(AtomicU64::new(0));
        metered.diag_progress = Some(Arc::clone(&progress));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            socket.write_all(b"abc").await.expect("write greeting");
            let mut ping = [0; 4];
            socket.read_exact(&mut ping).await.expect("read ping");
            assert_eq!(&ping, b"ping");
        });

        let mut greeting = Vec::new();
        loop {
            match metered
                .drain_buffered(|chunk| {
                    greeting.extend_from_slice(chunk);
                    (chunk.len(), true)
                })
                .expect("drain")
            {
                DrainOutcome::Stopped => break,
                DrainOutcome::NeedRead => {
                    metered.read_tcp_more().await.expect("read greeting");
                }
                outcome => panic!("unexpected drain outcome: {outcome:?}"),
            }
        }
        assert_eq!(&greeting, b"abc");
        assert_eq!(metered.consumed, 3);
        assert_eq!(progress.load(Ordering::Acquire), 3);
        metered
            .write_all_flushed(b"ping")
            .await
            .expect("write ping");
        metered.shutdown().await.expect("shutdown");
        server.await.expect("server task");
    }

    #[tokio::test]
    async fn connect_addresses_skips_a_stalled_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let good = listener.local_addr().unwrap();
        let stalled: std::net::SocketAddr = "192.0.2.1:119".parse().unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        let dropped_first = Arc::new(AtomicBool::new(false));
        let start = tokio::time::Instant::now();
        let deadline = start + Duration::from_secs(1);

        let tcp = connect_addresses(&[stalled, good], deadline, |addr| {
            let guard = (addr == stalled).then(|| Dropped(Arc::clone(&dropped)));
            if addr == good {
                dropped_first.store(dropped.load(Ordering::SeqCst), Ordering::SeqCst);
            }
            async move {
                if let Some(_guard) = guard {
                    std::future::pending::<()>().await;
                }
                TcpStream::connect(addr).await
            }
        })
        .await
        .unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), good);
        assert!(
            dropped_first.load(Ordering::SeqCst),
            "the stalled attempt ended first"
        );
        // Half the budget went to the stalled address, not all of it.
        assert!(
            start.elapsed() < Duration::from_millis(900),
            "{:?}",
            start.elapsed()
        );

        // A single address keeps the whole budget.
        let tcp = connect_addresses(
            &[good],
            tokio::time::Instant::now() + Duration::from_secs(1),
            |addr| async move {
                tokio::time::sleep(Duration::from_millis(700)).await;
                TcpStream::connect(addr).await
            },
        )
        .await
        .unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), good);
    }

    #[tokio::test]
    async fn a_body_that_goes_silent_ends_by_the_progress_watchdog() {
        // A provider that stalls mid-body used to hold the fetch until the endpoint
        // timeout; the watchdog ends it as soon as no bytes arrive for the budget.
        const STALL: Duration = Duration::from_secs(5);
        let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 4096);
        let (message_id, articles) = (
            corpus.articles[0].message_id.clone(),
            corpus.articles.clone(),
        );
        let server = LoopbackServer::start_stalling_midway(articles, 0, STALL)
            .await
            .unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(30),
        )
        .unwrap();
        let mut conn = Connection::connect(&endpoint).await.unwrap();
        conn.arm_watchdog(Some(Duration::from_millis(300)));
        let started = Instant::now();
        let result = conn.body(&message_id).await;
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        assert!(
            started.elapsed() < STALL,
            "the watchdog ended the silent body, took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn login_preserves_bandwidth_debt_until_the_limiter_is_attached() {
        let server = LoopbackServer::start(Vec::new()).await.unwrap();
        let usage = Arc::new(Usage::default());
        let bandwidth = Arc::new(Bandwidth::new(Some(1)));
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            Some(Credentials {
                username: "user".into(),
                password: "pass".into(),
            }),
            Duration::from_secs(5),
        )
        .unwrap()
        .with_usage(Arc::clone(&usage))
        .with_bandwidth(Arc::clone(&bandwidth));
        let mut conn = Connection::connect(&endpoint).await.unwrap();
        let debt = usage.used();
        assert!(debt > 0);
        assert_eq!(conn.stream.unpaid, debt);

        let mut payment = Box::pin(conn.pay());
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(payment.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        bandwidth.set_limit(None);
        payment.await;
        assert_eq!(conn.stream.unpaid, 0);
        assert_eq!(usage.used(), debt);
    }

    /// Restores the process-wide outbound proxy state when the test ends.
    struct ProxyGuard;

    impl ProxyGuard {
        fn set(url: &str) -> Self {
            infinidysk_proxy::set_global(infinidysk_proxy::OutboundProxy::new(Some(url), None));
            Self
        }
    }

    impl Drop for ProxyGuard {
        fn drop(&mut self) {
            infinidysk_proxy::set_global(infinidysk_proxy::OutboundProxy::default());
        }
    }

    #[tokio::test]
    async fn connect_via_socks5_proxy_tunnels_to_the_provider() {
        let _proxy_global = PROXY_GLOBAL_LOCK.lock().await;
        let server = LoopbackServer::start(Vec::new()).await.unwrap();
        let inner = server.addr();
        // A fake SOCKS5 proxy on loopback that really tunnels to the inner server, so the
        // NNTP greeting arrives through the SOCKS5 handshake.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let (handshake_done_tx, handshake_done_rx) = tokio::sync::oneshot::channel::<()>();
        let tunnel = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 3];
            client.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [0x05, 0x01, 0x00]);
            client.write_all(&[0x05, 0x00]).await.unwrap();
            let mut header = [0u8; 4];
            client.read_exact(&mut header).await.unwrap();
            assert_eq!(&header[..3], &[0x05, 0x01, 0x00]);
            assert_eq!(
                header[3], 0x03,
                "the host name goes to the proxy as a domain"
            );
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await.unwrap();
            let mut host = vec![0u8; usize::from(len[0])];
            client.read_exact(&mut host).await.unwrap();
            assert_eq!(host, b"nntp.example.com");
            let mut port = [0u8; 2];
            client.read_exact(&mut port).await.unwrap();
            assert_eq!(u16::from_be_bytes(port), inner.port());
            let upstream = TcpStream::connect(inner).await.unwrap();
            client
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            let _ = handshake_done_tx.send(());
            let (mut cr, mut cw) = tokio::io::split(client);
            let (mut ur, mut uw) = tokio::io::split(upstream);
            let up = tokio::spawn(async move { tokio::io::copy(&mut cr, &mut uw).await });
            let down = tokio::spawn(async move { tokio::io::copy(&mut ur, &mut cw).await });
            let _ = tokio::join!(up, down);
        });

        let _guard = ProxyGuard::set(&format!("socks5://127.0.0.1:{}", proxy_addr.port()));
        let endpoint = Endpoint::new(
            "nntp.example.com",
            inner.port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let conn = Connection::connect(&endpoint).await.unwrap();
        drop(conn);
        // The proxy saw the expected handshake; the pipes end with the connection.
        handshake_done_rx.await.unwrap();
        tunnel.abort();
    }

    #[tokio::test]
    async fn connect_bypasses_proxy_for_local_destinations() {
        let _proxy_global = PROXY_GLOBAL_LOCK.lock().await;
        // Loopback destinations always connect directly, even with a proxy configured.
        let server = LoopbackServer::start(Vec::new()).await.unwrap();
        let _guard = ProxyGuard::set("socks5://127.0.0.1:1"); // unreachable on purpose
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let conn = Connection::connect(&endpoint).await.unwrap();
        drop(conn);
    }
    #[test]
    fn a_reply_id_is_checked_only_where_the_id_belongs() {
        let check = |line: &str| check_reply_id(line.as_bytes(), "a@test");
        // Named and matching, with or without the article number.
        assert!(check("222 0 <a@test> body follows\r\n").is_ok());
        assert!(check("223 <a@test>\r\n").is_ok());
        assert!(check("222 12\t<a@test>\r\n").is_ok());
        // Omitted: short replies pass, and free text after the id field is never read.
        assert!(check("222 body follows\r\n").is_ok());
        assert!(check("223 0\r\n").is_ok());
        assert!(check("222\r\n").is_ok());
        assert!(check("222 0 body follows <b@test>\r\n").is_ok());
        // Another article, including one differing only in case.
        assert!(matches!(
            check("223 0 <b@test>\r\n"),
            Err(Error::WrongArticle)
        ));
        assert!(matches!(
            check("222 <A@test>\r\n"),
            Err(Error::WrongArticle)
        ));
        // A damaged id where the server meant to send one.
        for line in [
            "222 0 <\r\n",
            "222 0 <>\r\n",
            "223 <a@test\r\n",
            "222 0 <a b>\r\n",
            "222 0 <a@test><b@test>\r\n",
            "223 0 <<a@test>>\r\n",
        ] {
            assert!(matches!(check(line), Err(Error::Protocol)), "{line:?}");
        }
    }

    #[test]
    fn reply_and_progress_timeouts_scale_with_endpoint_timeout() {
        assert_eq!(
            (
                reply_timeout_for(Duration::from_secs(1)),
                progress_grace_for(Duration::from_secs(1)),
            ),
            (Duration::from_secs(1), Duration::from_secs(1))
        );
        assert_eq!(
            (
                reply_timeout_for(Duration::from_secs(30)),
                progress_grace_for(Duration::from_secs(30)),
            ),
            (Duration::from_secs(10), Duration::from_secs(5))
        );
        assert_eq!(
            (
                reply_timeout_for(Duration::from_secs(60)),
                progress_grace_for(Duration::from_secs(60)),
            ),
            (Duration::from_secs(20), Duration::from_secs(10))
        );
    }

    #[tokio::test]
    async fn zombie_trickler_times_out_after_fast_initial_burst() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = stream.set_nodelay(true);
            let (read, mut write) = stream.into_split();
            write.write_all(b"200 ready\r\n").await.unwrap();
            let mut lines = BufReader::new(read);
            let mut line = String::new();
            lines.read_line(&mut line).await.unwrap();
            // Send a fast 32 KB initial burst, then trickle 32 bytes every 150 ms
            // (~213 B/s << MIN_BODY_BPS). The resetting window must still catch it.
            write
                .write_all(b"222 0 <trickle@test>\r\n=ybegin line=128 size=200000 name=t.bin\r\n")
                .await
                .unwrap();
            let burst = vec![b'a'; 32 * 1024];
            write.write_all(&burst).await.unwrap();
            write.flush().await.unwrap();
            let chunk = [b'a'; 32];
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(150)).await;
                if write.write_all(&chunk).await.is_err() || write.flush().await.is_err() {
                    break;
                }
            }
        });

        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_millis(600),
        )
        .unwrap();
        let mut conn = Connection::connect(&endpoint).await.unwrap();
        let started = Instant::now();
        let result = conn.body("trickle@test").await;
        assert!(
            matches!(result, Err(Error::Timeout)),
            "expected Timeout, got {result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "mid-body trickler should time out soon after progress grace: {:?}",
            started.elapsed()
        );
        server.abort();
    }

    /// Answers one BODY with `reply`, then closes the connection.
    async fn body_then_close(reply: &'static [u8]) -> u16 {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            write.write_all(b"200 ready\r\n").await.unwrap();
            let mut lines = BufReader::new(read);
            let mut line = String::new();
            lines.read_line(&mut line).await.unwrap();
            write.write_all(reply).await.unwrap();
            write.shutdown().await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn a_body_cut_off_mid_line_is_a_protocol_fault_and_between_lines_a_close() {
        let head = b"222 0 <a@test>\r\n";
        let cases: [(&[u8], bool); 4] = [
            (b"222 0 <a@test>\r\nX-Header: yes\r\n", false),
            (b"222 0 <a@test>\r\nX-Head", true),
            (
                b"222 0 <a@test>\r\n=ybegin line=128 size=9 name=x\r\nabc",
                false,
            ),
            (
                b"222 0 <a@test>\r\n=ybegin line=128 size=9 name=x\r\nabc\r\n=yend si",
                true,
            ),
        ];
        assert!(cases.iter().all(|(reply, _)| reply.starts_with(head)));
        for (reply, mid_line) in cases {
            let port = body_then_close(reply).await;
            let endpoint = Endpoint::new(
                "127.0.0.1",
                port,
                TlsMode::Plain,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            let result = conn.body("a@test").await;
            if mid_line {
                assert!(
                    matches!(result, Err(Error::Protocol)),
                    "{reply:?}: {result:?}"
                );
            } else {
                assert!(
                    matches!(result, Err(Error::Closed)),
                    "{reply:?}: {result:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_misplaced_article_that_trickles_times_out() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = stream.set_nodelay(true);
            let (read, mut write) = stream.into_split();
            write.write_all(b"200 ready\r\n").await.unwrap();
            let mut lines = BufReader::new(read);
            let mut line = String::new();
            lines.read_line(&mut line).await.unwrap();
            write
                .write_all(b"222 0 <slow@test>\r\n=ybegin line=128 size=200000 name=t.bin\r\n")
                .await
                .unwrap();
            write.write_all(&vec![b'a'; 32 * 1024]).await.unwrap();
            let chunk = [b'a'; 32];
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(150)).await;
                if write.write_all(&chunk).await.is_err() {
                    break;
                }
            }
        });
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_millis(600),
        )
        .unwrap();
        let mut conn = Connection::connect(&endpoint).await.unwrap();
        conn.send_body("slow@test").unwrap();
        conn.flush().await.unwrap();
        // Posted at offset 0 where offset 5 is expected: decoded to its end and discarded,
        // so a trickle cannot hold the connection for the trailer allowance.
        let result = conn
            .read_body_with(None, Some(crate::Expect::at(5)), || {})
            .await;
        assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
        server.abort();
    }

    #[tokio::test]
    async fn endless_preamble_before_ybegin_times_out_within_reply_budget() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = stream.set_nodelay(true);
            let (read, mut write) = stream.into_split();
            write.write_all(b"200 ready\r\n").await.unwrap();
            let mut lines = BufReader::new(read);
            let mut line = String::new();
            lines.read_line(&mut line).await.unwrap();
            write.write_all(b"222 0 <preamble@test>\r\n").await.unwrap();
            write.flush().await.unwrap();
            // Send complete preamble lines every 120 ms (each well under the 400 ms
            // endpoint timeout) without ever sending `=ybegin`.
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(120)).await;
                if write.write_all(b"preamble line\r\n").await.is_err()
                    || write.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_millis(400),
        )
        .unwrap();
        let mut conn = Connection::connect(&endpoint).await.unwrap();
        let started = Instant::now();
        let result = conn.body("preamble@test").await;
        assert!(
            matches!(result, Err(Error::Timeout)),
            "expected Timeout, got {result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "preamble loop must time out within shared reply budget: {:?}",
            started.elapsed()
        );
        server.abort();
    }

    #[tokio::test]
    async fn buffered_escaped_article_is_not_a_stall() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        // Every byte of 214 encodes as an escape pair, so the wire is about twice the
        // announced size and one decode fills the buffer before the input runs out.
        let data = vec![214u8; 1024];
        let article = infinidysk_testkit::post("escaped", "e.bin", &data, data.len()).remove(0);
        let wire = article.wire;
        let id = article.message_id;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn({
            let id = id.clone();
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                let _ = stream.set_nodelay(true);
                let (read, mut write) = stream.into_split();
                write.write_all(b"200 ready\r\n").await.unwrap();
                let mut lines = BufReader::new(read);
                let mut line = String::new();
                lines.read_line(&mut line).await.unwrap();
                let ypart = wire.windows(7).position(|w| w == b"=ypart ").unwrap();
                let data_start =
                    ypart + wire[ypart..].iter().position(|&b| b == b'\n').unwrap() + 1;
                write
                    .write_all(format!("222 0 <{id}>\r\n").as_bytes())
                    .await
                    .unwrap();
                write.write_all(&wire[..data_start + 128]).await.unwrap();
                write.flush().await.unwrap();
                // Two waits under the 1 s timeout add up past the 1 s progress grace;
                // the last piece is the rest of the article in one read.
                tokio::time::sleep(Duration::from_millis(650)).await;
                write
                    .write_all(&wire[data_start + 128..data_start + 192])
                    .await
                    .unwrap();
                write.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(650)).await;
                write.write_all(&wire[data_start + 192..]).await.unwrap();
                write.flush().await.unwrap();
            }
        });

        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(1),
        )
        .unwrap();
        let mut conn = Connection::connect(&endpoint).await.unwrap();
        let body = conn
            .body(&id)
            .await
            .expect("an article already received must not be a stall");
        assert_eq!(body.data.as_ref(), data.as_slice());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn bandwidth_paced_connection_survives_progress_guard() {
        use infinidysk_testkit::Corpus;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        // 1 KB article delivered in 256 B pieces spaced 25 ms apart (~10 KB/s server rate,
        // well above MIN_BODY_BPS = 500 B/s) so `fill_timed` loops with an empty buffer and
        // sleeps inside `pay()` under a 300 B/s Bandwidth cap (below MIN_BODY_BPS).
        let corpus = Corpus::generate(1025, 1, 1000);
        let wire = corpus.articles[0].wire.clone();
        let id = corpus.articles[0].message_id.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn({
            let id = id.clone();
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                let _ = stream.set_nodelay(true);
                let (read, mut write) = stream.into_split();
                write.write_all(b"200 ready\r\n").await.unwrap();
                let mut lines = BufReader::new(read);
                let mut line = String::new();
                lines.read_line(&mut line).await.unwrap();
                write
                    .write_all(format!("222 0 <{id}>\r\n").as_bytes())
                    .await
                    .unwrap();
                for piece in wire.chunks(256) {
                    write.write_all(piece).await.unwrap();
                    write.flush().await.unwrap();
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        });

        let bandwidth = Arc::new(Bandwidth::new(Some(300)));
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_millis(500),
        )
        .unwrap()
        .with_bandwidth(bandwidth);
        let mut conn = Connection::connect(&endpoint).await.unwrap();
        let started = Instant::now();
        let body = conn
            .body(&id)
            .await
            .expect("bandwidth pacing must not trip progress guard");
        assert_eq!(body.data.as_ref(), corpus.data.as_slice());
        assert!(
            started.elapsed() >= Duration::from_secs(2),
            "transfer should actually be paced by Bandwidth: {:?}",
            started.elapsed()
        );
        server.await.unwrap();
    }

    /// TLS edge-case tests ported from upstream infinidysk/infinidysk#2281. They drive a
    /// real loopback socket with a hand-rolled rustls server driver to control record-level
    /// timing, so they only run on the real Tokio stack, not under the turmoil sim.
    #[cfg(not(turmoil))]
    mod tls_edge {
        use super::super::*;
        use infinidysk_testkit::{Corpus, self_signed_server_config_for};
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        /// Minimal async `rustls::ServerConnection` driver over a `TcpStream` so tests can
        /// control TLS 1.2/1.3 versions, pipelined handshake greetings, `KeyUpdate`, and
        /// clean vs unclean closure without adding dependencies to `infinidysk-nntp`.
        struct TestTlsServer {
            tcp: TcpStream,
            conn: rustls::ServerConnection,
            buf: Vec<u8>,
        }

        impl TestTlsServer {
            fn new(tcp: TcpStream, config: Arc<rustls::ServerConfig>) -> Self {
                Self {
                    tcp,
                    conn: rustls::ServerConnection::new(config).unwrap(),
                    buf: Vec::new(),
                }
            }

            async fn flush_tls(&mut self) -> io::Result<()> {
                // Coalesce all queued TLS records into a single write so multi-record
                // flights (such as ServerFinished + half-RTT greeting + close_notify) land
                // in one loopback segment rather than splitting across per-record syscalls.
                let mut out = Vec::new();
                while self.conn.wants_write() {
                    if self.conn.write_tls(&mut out)? == 0 {
                        break;
                    }
                }
                if !out.is_empty() {
                    self.tcp.write_all(&out).await?;
                    self.tcp.flush().await?;
                }
                Ok(())
            }

            async fn read_once(&mut self) -> io::Result<usize> {
                let mut raw = [0u8; 8192];
                let n = self.tcp.read(&mut raw).await?;
                if n == 0 {
                    return Ok(0);
                }
                let mut slice = &raw[..n];
                while !slice.is_empty() {
                    let taken = self.conn.read_tls(&mut slice)?;
                    if taken == 0 {
                        break;
                    }
                    self.conn
                        .process_new_packets()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                }
                Ok(n)
            }

            async fn complete_handshake(&mut self) -> io::Result<()> {
                while self.conn.is_handshaking() {
                    if self.conn.wants_read() && self.read_once().await? == 0 {
                        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                    }
                    self.flush_tls().await?;
                }
                Ok(())
            }

            /// Waits for a real TLS `close_notify` alert from the peer (failing on raw TCP
            /// EOF).
            async fn expect_clean_close(&mut self) -> io::Result<()> {
                let mut byte = [0u8; 1];
                loop {
                    match io::Read::read(&mut self.conn.reader(), &mut byte) {
                        Ok(0) => return Ok(()),
                        Ok(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "unexpected data before close_notify",
                            ));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            if self.read_once().await? == 0 {
                                return Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "TCP EOF before TLS close_notify",
                                ));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            }

            async fn write_plain(&mut self, data: &[u8]) -> io::Result<()> {
                io::Write::write_all(&mut self.conn.writer(), data)?;
                self.flush_tls().await
            }

            async fn read_line(&mut self) -> io::Result<Option<String>> {
                let mut chunk = [0u8; 4096];
                loop {
                    if let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = self.buf.drain(..=nl).collect();
                        return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
                    }
                    let mut eof = false;
                    loop {
                        match io::Read::read(&mut self.conn.reader(), &mut chunk) {
                            Ok(0) => {
                                eof = true;
                                break;
                            }
                            Ok(n) => {
                                self.buf.extend_from_slice(&chunk[..n]);
                                if self.buf.contains(&b'\n') {
                                    break;
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(e) => return Err(e),
                        }
                    }
                    if self.buf.contains(&b'\n') {
                        continue;
                    }
                    if eof || self.read_once().await? == 0 {
                        return Ok(None);
                    }
                    self.flush_tls().await?;
                }
            }
        }

        #[tokio::test]
        async fn tls_clean_close_notify_vs_unclean_tcp_eof() {
            for (clean, with_key_update) in [(true, false), (true, true), (false, false)] {
                let config = self_signed_server_config_for(&[&rustls::version::TLS13]).unwrap();
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let (close_tx, close_rx) = tokio::sync::oneshot::channel::<()>();
                let server = tokio::spawn(async move {
                    let (tcp, _) = listener.accept().await.unwrap();
                    let mut srv = TestTlsServer::new(tcp, config);
                    srv.complete_handshake().await.unwrap();
                    srv.write_plain(b"200 ready\r\n").await.unwrap();
                    let _ = close_rx.await;
                    if with_key_update {
                        srv.conn.refresh_traffic_keys().unwrap();
                    }
                    if clean {
                        srv.conn.send_close_notify();
                        srv.flush_tls().await.unwrap();
                    }
                    let _ = srv.tcp.shutdown().await;
                });

                let endpoint = Endpoint::new(
                    "localhost",
                    port,
                    TlsMode::Unverified,
                    None,
                    Duration::from_secs(5),
                )
                .unwrap();
                let mut conn = Connection::connect(&endpoint).await.unwrap();
                let _ = close_tx.send(());
                let err = conn.read_status().await.unwrap_err();
                if clean {
                    assert!(
                        matches!(err, Error::Closed),
                        "close_notify must report Error::Closed, got {err:?}"
                    );
                } else {
                    assert!(
                        matches!(&err, Error::Io(io_err) if io_err.kind() == io::ErrorKind::UnexpectedEof),
                        "unclean TCP EOF without close_notify must report UnexpectedEof, got {err:?}"
                    );
                }
                tokio::time::timeout(Duration::from_secs(5), server)
                    .await
                    .unwrap()
                    .unwrap();
            }
        }

        #[tokio::test]
        async fn late_tls_commands_overlap_stat_and_body_in_reply_order() {
            let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 4096);
            let config =
                infinidysk_testkit::self_signed_server_config_for(rustls::DEFAULT_VERSIONS)
                    .unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let article = corpus.articles[0].clone();
            let id = article.message_id.clone();
            let (stat_seen, stat) = tokio::sync::oneshot::channel();
            let (body_seen, body) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut srv = TestTlsServer::new(tcp, config);
                srv.complete_handshake().await.unwrap();
                srv.write_plain(b"200 ready\r\n").await.unwrap();
                assert_eq!(srv.read_line().await.unwrap().unwrap(), "STAT <a@test>\r\n");
                stat_seen.send(()).unwrap();
                assert_eq!(
                    srv.read_line().await.unwrap().unwrap(),
                    format!("BODY <{}>\r\n", article.message_id)
                );
                srv.write_plain(
                    format!("223 0 <a@test>\r\n222 0 <{}>\r\n", article.message_id).as_bytes(),
                )
                .await
                .unwrap();
                let (first, rest) = article.wire.split_at(512);
                srv.write_plain(first).await.unwrap();
                body_seen.send(()).unwrap();
                assert_eq!(srv.read_line().await.unwrap().unwrap(), "STAT <b@test>\r\n");
                srv.write_plain(rest).await.unwrap();
                srv.write_plain(b"430 missing\r\n").await.unwrap();
            });
            let endpoint = Endpoint::new(
                "localhost",
                port,
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let config = crate::PoolConfig {
                max_connections: 1,
                pipeline_depth: 2,
                idle_timeout: Duration::from_secs(60),
                min_connections: 0,
            };
            let pool = crate::Pool::new(endpoint, config, crate::Downloads::new(8)).unwrap();
            let (first, fetched, last) = tokio::time::timeout(Duration::from_secs(4), async {
                tokio::join!(
                    pool.stat("a@test"),
                    async {
                        stat.await.unwrap();
                        pool.body(&id).await
                    },
                    async {
                        body.await.unwrap();
                        pool.stat("b@test").await
                    },
                )
            })
            .await
            .unwrap();
            first.unwrap();
            assert_eq!(fetched.unwrap().data.as_ref(), corpus.data.as_slice());
            assert!(matches!(last, Err(Error::NotFound)));
            server.await.unwrap();
        }

        #[tokio::test]
        async fn staged_tls_write_does_not_block_an_earlier_reply() {
            let corpus = infinidysk_testkit::Corpus::generate(1025, 1, 4096);
            let server = infinidysk_testkit::LoopbackServer::start_tls(corpus.articles.clone())
                .await
                .unwrap();
            let endpoint = Endpoint::new(
                "localhost",
                server.addr().port(),
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            let id = corpus.articles[0].message_id.clone();
            let (seen, release) = server.hold_article(&id);
            conn.send_body(&id).unwrap();
            conn.flush().await.unwrap();
            seen.await.unwrap();
            // Keep the next encrypted command pending until its turn at the head.
            conn.send_stat("next@test").unwrap();
            conn.stream.stage_follower(&conn.write_buf).unwrap();
            conn.write_buf.clear();
            conn.stream.write_prefix().await;
            release.send(()).unwrap();
            assert!(conn.read_body().await.is_ok());
            assert!(conn.stream.writing_follower());
            conn.finish_follower().await.unwrap();
            assert!(matches!(conn.read_stat().await, Err(Error::NotFound)));
            conn.quit().await;
            assert_eq!(server.stat_commands(), 1);
        }

        /// Without the error the worker would keep a command that never left.
        #[tokio::test]
        async fn a_failed_follower_is_reported_while_tls_has_something_to_answer() {
            let server = infinidysk_testkit::LoopbackServer::start_tls(Vec::new())
                .await
                .unwrap();
            let endpoint = Endpoint::new(
                "localhost",
                server.addr().port(),
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            conn.send_stat("next@test").unwrap();
            conn.stream.stage_follower(&conn.write_buf).unwrap();
            conn.write_buf.clear();
            conn.stream.break_write().await;
            let sent = std::future::poll_fn(|cx| Poll::Ready(conn.poll_follower(cx))).await;
            assert!(matches!(sent, Poll::Ready(Err(_))), "{sent:?}");
            assert!(conn.pending.is_empty());
        }

        #[tokio::test]
        async fn tls_12_handshake_pipelined_bodies_and_clean_quit() {
            let corpus = Corpus::generate(1025, 2, 24 * 1024);
            let config = self_signed_server_config_for(&[&rustls::version::TLS12]).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let articles = corpus.articles.clone();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut srv = TestTlsServer::new(tcp, config);
                srv.complete_handshake().await.unwrap();
                assert_eq!(
                    srv.conn.protocol_version(),
                    Some(rustls::ProtocolVersion::TLSv1_2)
                );
                srv.write_plain(b"200 ready\r\n").await.unwrap();
                for article in &articles {
                    let cmd = srv.read_line().await.unwrap().unwrap();
                    assert!(cmd.starts_with("BODY <"), "{cmd}");
                    let mut reply = format!("222 0 <{}>\r\n", article.message_id).into_bytes();
                    reply.extend_from_slice(&article.wire);
                    srv.write_plain(&reply).await.unwrap();
                }
                let quit = srv.read_line().await.unwrap().unwrap();
                assert_eq!(quit, "QUIT\r\n");
                srv.write_plain(b"205 bye\r\n").await.unwrap();
                // Client must send a genuine TLS close_notify during `quit`.
                srv.expect_clean_close().await.unwrap();
            });

            let endpoint = Endpoint::new(
                "localhost",
                port,
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            for article in &corpus.articles {
                conn.send_body(&article.message_id).unwrap();
            }
            conn.flush().await.unwrap();
            for (i, _) in corpus.articles.iter().enumerate() {
                let body = conn.read_body().await.unwrap();
                let start = i * 24 * 1024;
                assert_eq!(body.data.as_ref(), &corpus.data[start..start + 24 * 1024]);
            }
            conn.quit().await;
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
        }

        impl TestTlsServer {
            /// Processes `ClientHello`, queues `greeting` (and optional `close_notify`) into
            /// the `ServerFinished` flight before reading `ClientFinished` (requires
            /// `ServerConfig::send_half_rtt_data = true`), then finishes the handshake.
            async fn complete_handshake_half_rtt(
                &mut self,
                greeting: &[u8],
                close_after: bool,
            ) -> io::Result<()> {
                while self.conn.wants_read() && !self.conn.wants_write() {
                    if self.read_once().await? == 0 {
                        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                    }
                }
                io::Write::write_all(&mut self.conn.writer(), greeting)?;
                if close_after {
                    self.conn.send_close_notify();
                }
                self.flush_tls().await?;
                while self.conn.is_handshaking() {
                    if self.conn.wants_read() && self.read_once().await? == 0 {
                        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                    }
                    self.flush_tls().await?;
                }
                Ok(())
            }
        }

        #[tokio::test]
        async fn tls_post_handshake_key_update_mid_pipeline() {
            let corpus = Corpus::generate(1025, 2, 20 * 1024);
            let config = self_signed_server_config_for(&[&rustls::version::TLS13]).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let articles = corpus.articles.clone();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut srv = TestTlsServer::new(tcp, config);
                srv.complete_handshake().await.unwrap();
                srv.write_plain(b"200 ready\r\n").await.unwrap();

                let cmd1 = srv.read_line().await.unwrap().unwrap();
                assert!(cmd1.starts_with("BODY <"), "{cmd1}");
                let mut r1 = format!("222 0 <{}>\r\n", articles[0].message_id).into_bytes();
                r1.extend_from_slice(&articles[0].wire);
                srv.write_plain(&r1).await.unwrap();

                let cmd2 = srv.read_line().await.unwrap().unwrap();
                assert!(cmd2.starts_with("BODY <"), "{cmd2}");

                // Force a TLS 1.3 KeyUpdate(UpdateRequested) before sending r2: the client
                // must rotate its rx key to decrypt r2, then piggyback its KeyUpdate reply
                // and rotate its tx key on the next command (STAT).
                srv.conn.refresh_traffic_keys().unwrap();
                srv.flush_tls().await.unwrap();

                let mut r2 = format!("222 0 <{}>\r\n", articles[1].message_id).into_bytes();
                r2.extend_from_slice(&articles[1].wire);
                srv.write_plain(&r2).await.unwrap();

                let cmd3 = srv.read_line().await.unwrap().unwrap();
                assert_eq!(cmd3, format!("STAT <{}>\r\n", articles[1].message_id));
                srv.write_plain(format!("223 0 <{}>\r\n", articles[1].message_id).as_bytes())
                    .await
                    .unwrap();
            });

            let endpoint = Endpoint::new(
                "localhost",
                port,
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            let b1 = conn.body(&corpus.articles[0].message_id).await.unwrap();
            assert_eq!(b1.data.as_ref(), &corpus.data[..20 * 1024]);
            let b2 = conn.body(&corpus.articles[1].message_id).await.unwrap();
            assert_eq!(b2.data.as_ref(), &corpus.data[20 * 1024..]);
            conn.send_stat(&corpus.articles[1].message_id).unwrap();
            conn.flush().await.unwrap();
            conn.read_stat().await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
        }

        #[tokio::test]
        async fn tls_half_rtt_refusal_with_close_notify_is_a_connection_limit() {
            // Upstream tls_server_pipelined_greeting_during_handshake_is_preserved, case 2:
            // a half-RTT 502 refusal + immediate close_notify in the ServerFinished flight
            // must classify as ConnectionLimit, not as a TLS handshake EOF error. Case 1
            // (greeting preserved in the plain buffer) asserts new-transport internals and
            // is added with the transport port.
            let mut raw_cfg = Arc::unwrap_or_clone(
                self_signed_server_config_for(&[&rustls::version::TLS13]).unwrap(),
            );
            raw_cfg.send_half_rtt_data = true;
            let config = Arc::new(raw_cfg);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let refusal = b"502 too many connections\r\n";
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut srv = TestTlsServer::new(tcp, config);
                srv.complete_handshake_half_rtt(refusal, true)
                    .await
                    .unwrap();
                let _ = srv.tcp.shutdown().await;
            });

            let endpoint = Endpoint::new(
                "localhost",
                port,
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let Err(err) = Connection::connect(&endpoint).await else {
                panic!("half-RTT 502 refusal must fail connect");
            };
            assert!(
                matches!(err, Error::ConnectionLimit { .. }),
                "expected ConnectionLimit from half-RTT 502 + close_notify, got {err:?}"
            );

            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
        }

        #[tokio::test]
        async fn tls_trickled_odd_chunks_and_compaction_across_multiple_articles() {
            // 3 * 64 KB > READ_BUFFER_LEN (128 KB), relayed in 333-byte chunks so every TLS
            // record splits across odd boundaries and forces repeated compaction shifts.
            let corpus = Corpus::generate(1025, 3, 64 * 1024);
            let server = infinidysk_testkit::LoopbackServer::start_tls(corpus.articles.clone())
                .await
                .unwrap();
            let backend_addr = server.addr();
            let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let relay_addr = relay_listener.local_addr().unwrap();
            let relay = tokio::spawn(async move {
                let (client_sock, _) = relay_listener.accept().await.unwrap();
                let _ = client_sock.set_nodelay(true);
                let backend_sock = TcpStream::connect(backend_addr).await.unwrap();
                let _ = backend_sock.set_nodelay(true);
                let (mut c_read, mut c_write) = client_sock.into_split();
                let (mut b_read, mut b_write) = backend_sock.into_split();
                let c2b = tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut c_read, &mut b_write).await;
                });
                let mut buf = [0u8; 333];
                loop {
                    match b_read.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if c_write.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                            let _ = c_write.flush().await;
                        }
                    }
                }
                c2b.abort();
            });

            let endpoint = Endpoint::new(
                "localhost",
                relay_addr.port(),
                TlsMode::Unverified,
                None,
                Duration::from_secs(10),
            )
            .unwrap();
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            for article in &corpus.articles {
                conn.send_body(&article.message_id).unwrap();
            }
            conn.flush().await.unwrap();
            for (i, _) in corpus.articles.iter().enumerate() {
                let body = conn.read_body().await.unwrap();
                let start = i * 64 * 1024;
                assert_eq!(body.data.as_ref(), &corpus.data[start..start + 64 * 1024]);
            }
            drop(conn);
            relay.abort();
            let _ = relay.await;
        }

        #[tokio::test]
        async fn tls_half_rtt_greeting_connects_and_handshake_kind_is_full() {
            // Upstream tls_server_pipelined_greeting_during_handshake_is_preserved, case 1:
            // a half-RTT 200 greeting in the ServerFinished flight must survive the
            // handshake so connect reads it as the greeting, not as a TLS error.
            let corpus = Corpus::generate(1025, 1, 4 * 1024);
            let mut raw_cfg = Arc::unwrap_or_clone(
                self_signed_server_config_for(&[&rustls::version::TLS13]).unwrap(),
            );
            raw_cfg.send_half_rtt_data = true;
            let config = Arc::new(raw_cfg);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let article = corpus.articles[0].clone();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut srv = TestTlsServer::new(tcp, config);
                srv.complete_handshake_half_rtt(b"200 ready\r\n", false)
                    .await
                    .unwrap();
                let cmd = srv.read_line().await.unwrap().unwrap();
                assert!(cmd.starts_with("BODY <"), "{cmd}");
                let mut reply = format!("222 0 <{}>\r\n", article.message_id).into_bytes();
                reply.extend_from_slice(&article.wire);
                srv.write_plain(&reply).await.unwrap();
                let quit = srv.read_line().await.unwrap().unwrap();
                assert_eq!(quit, "QUIT\r\n");
                srv.write_plain(b"205 bye\r\n").await.unwrap();
                srv.expect_clean_close().await.unwrap();
            });

            let endpoint = Endpoint::new(
                "localhost",
                port,
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            assert!(conn.stream.is_tls());
            assert_eq!(
                conn.stream.handshake_kind(),
                Some(rustls::HandshakeKind::Full)
            );
            // The half-RTT greeting was stashed in the plain buffer during the
            // handshake and fully consumed by the greeting read.
            assert_eq!(conn.stream.plain_buffered_len(), 0);
            let body = conn.body(&corpus.articles[0].message_id).await.unwrap();
            assert_eq!(body.data.as_ref(), &corpus.data[..4 * 1024]);
            conn.quit().await;
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
        }

        #[tokio::test]
        async fn tls_second_connect_on_same_endpoint_resumes_session() {
            let corpus = Corpus::generate(1025, 1, 4 * 1024);
            let server = infinidysk_testkit::LoopbackServer::start_tls(corpus.articles.clone())
                .await
                .unwrap();
            let endpoint = Endpoint::new(
                "localhost",
                server.addr().port(),
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap();

            let mut first = Connection::connect(&endpoint).await.unwrap();
            assert_eq!(
                first.stream.handshake_kind(),
                Some(rustls::HandshakeKind::Full)
            );
            // Read a body so the NewSessionTicket records are processed before closing.
            let body = first.body(&corpus.articles[0].message_id).await.unwrap();
            assert_eq!(body.data.as_ref(), &corpus.data[..4 * 1024]);
            first.quit().await;

            let second = Connection::connect(&endpoint).await.unwrap();
            assert_eq!(
                second.stream.handshake_kind(),
                Some(rustls::HandshakeKind::Resumed)
            );
            second.quit().await;
        }

        #[tokio::test]
        async fn tls_malformed_record_fails_read_then_write_and_drop_is_safe() {
            let config = self_signed_server_config_for(&[&rustls::version::TLS13]).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut srv = TestTlsServer::new(tcp, config);
                srv.complete_handshake().await.unwrap();
                srv.write_plain(b"200 ready\r\n").await.unwrap();
                let cmd = srv.read_line().await.unwrap().unwrap();
                assert!(cmd.starts_with("BODY <"), "{cmd}");
                // Inject a syntactically framed TLS record with corrupted ciphertext,
                // bypassing TLS, and hold the socket open silently so any socket wait
                // would time out rather than fail fast.
                let mut bad = vec![0x17, 0x03, 0x03, 0x00, 0x20];
                bad.extend_from_slice(&[0xde; 32]);
                srv.tcp.write_all(&bad).await.unwrap();
                srv.tcp.flush().await.unwrap();
                tokio::time::sleep(Duration::from_secs(10)).await;
            });

            // A Usage meter makes `drop` exercise `Metered::drop` after the fatal TLS
            // error (must not re-enter `process_tls_records` or panic).
            let usage = Arc::new(Usage::default());
            let endpoint = Endpoint::new(
                "localhost",
                port,
                TlsMode::Unverified,
                None,
                Duration::from_secs(5),
            )
            .unwrap()
            .with_usage(usage);
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            conn.send_body("m@test").unwrap();
            conn.flush().await.unwrap();
            let read_err = conn.read_body().await.unwrap_err();
            assert!(
                matches!(read_err, Error::Io(_)),
                "malformed record must fail the read as Io, got {read_err:?}"
            );
            // The sticky TLS failure must fail the next write immediately, not hang.
            conn.send_stat("m@test").unwrap();
            let write_err = tokio::time::timeout(Duration::from_millis(500), conn.flush())
                .await
                .expect("write after fatal TLS error must fail immediately")
                .unwrap_err();
            assert!(
                matches!(write_err, Error::Io(_)),
                "malformed record must fail the write as Io, got {write_err:?}"
            );
            // Drop with a failed TLS state must neither panic nor hang.
            drop(conn);
            tokio::time::timeout(Duration::from_secs(15), server)
                .await
                .unwrap()
                .unwrap();
        }

        #[tokio::test]
        async fn hung_up_leaves_unasked_notice_buffered_and_accounts_usage() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (notice_tx, notice_rx) = tokio::sync::oneshot::channel::<()>();
            let server = tokio::spawn(async move {
                let (mut tcp, _) = listener.accept().await.unwrap();
                tcp.write_all(b"200 ready\r\n").await.unwrap();
                let _ = notice_rx.await;
                tcp.write_all(b"400 idle timeout\r\n").await.unwrap();
                // Keep the socket open so the notice is data, not EOF.
                tokio::time::sleep(Duration::from_secs(2)).await;
            });

            let usage = Arc::new(Usage::default());
            let endpoint = Endpoint::new(
                "127.0.0.1",
                port,
                TlsMode::Plain,
                None,
                Duration::from_secs(5),
            )
            .unwrap()
            .with_usage(Arc::clone(&usage));
            let mut conn = Connection::connect(&endpoint).await.unwrap();
            assert!(!conn.stream.is_tls());
            assert_eq!(conn.stream.handshake_kind(), None);
            assert!(usage.used() > 0);

            let _ = notice_tx.send(());
            conn.hung_up().await;
            // Cancel-safe: the unasked notice is still buffered, not consumed.
            assert_ne!(conn.stream.rx_buffered(), []);
            assert_eq!(conn.stream.unpaid, usage.used());

            let reason = conn.hang_up_reason().await;
            assert!(
                matches!(reason, Error::Status { code: 400, .. }),
                "idle notice must surface as Status 400, got {reason:?}"
            );
            assert_eq!(conn.stream.unpaid, usage.used());
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
        }
    }
}
