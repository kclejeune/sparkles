//! The server's connections: how many are open, and how long one may stay quiet.
//!
//! These limits act before authentication, the rate limiter and the query budgets, which
//! only see complete requests. [`serve`] runs a router over a listener with
//!
//! * a cap on open connections and one per peer address, checked when a connection is
//!   accepted (before a TLS handshake) and held until its socket closes, upgraded
//!   WebSockets included,
//! * a deadline for the head of each request, a header count and a header size,
//! * an idle limit for connections without a request in flight, and
//! * HTTP/2 stream and reset limits, with pings that find dead peers.
//!
//! A connection over a cap is closed without an answer. [`Stats`] counts it apart from
//! the requests that a rate limit or a query budget refuses.

use crate::auth::Peer;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::serve::Listener;
use hyper::body::{Frame, Incoming, SizeHint};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv6Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::Instant;
use tower::Service;

/// The most connections of one peer address unless `--max-connections-per-peer` says
/// otherwise.
pub const DEFAULT_PER_PEER: usize = 256;
/// Hyper's own limit on the headers of an HTTP/1 request. Any other limit makes it
/// allocate per request.
const DEFAULT_MAX_HEADERS: usize = 100;
/// The largest header list of an HTTP/2 request, which each stream may hold at once.
const H2_MAX_HEADER_LIST: u32 = 16 << 10;
/// An HTTP/2 ping that is not answered within this time closes the connection.
const H2_PING_TIMEOUT: Duration = Duration::from_secs(20);
/// Streams that an HTTP/2 peer reset before the server took them, before the connection
/// is closed.
const H2_MAX_PENDING_RESETS: usize = 20;
/// Streams that the server reset for an HTTP/2 peer's errors, before the connection is
/// closed.
const H2_MAX_ERROR_RESETS: usize = 1024;
/// How long an idle connection has to close after it was asked to.
const CLOSE_GRACE: Duration = Duration::from_secs(5);
/// A write of at most this many bytes is no progress of a response: HTTP/2 pings and
/// acknowledgements are smaller.
const CONTROL_WRITE: usize = 64;

/// The `serve` flags of the transport limits.
#[derive(clap::Args, Clone, Debug)]
pub struct TransportArgs {
    /// The most connections open at once; further ones are closed (0: no limit)
    #[arg(long, value_name = "N", default_value_t = 4096)]
    pub max_connections: usize,
    /// The most connections one peer address (or IPv6 /64) holds at once (0: no limit).
    /// By default 256, which leaves out loopback peers. Trusted proxies are never
    /// limited
    #[arg(long, value_name = "N")]
    pub max_connections_per_peer: Option<usize>,
    /// Seconds a client has to send the head of a request. HTTP/1 connections kept open
    /// between requests are closed after this time too (0: no limit)
    #[arg(long, value_name = "SECS", default_value = "75", value_parser = parse_limit)]
    pub http_header_timeout: Duration,
    /// Seconds a connection stays open without a request in flight (0: no limit)
    #[arg(long, value_name = "SECS", default_value = "75", value_parser = parse_limit)]
    pub http_idle_timeout: Duration,
    /// The most headers of an HTTP/1 request; more are refused with 431
    #[arg(
        long,
        value_name = "N",
        default_value_t = DEFAULT_MAX_HEADERS as u16,
        value_parser = clap::value_parser!(u16).range(1..),
        hide_short_help = true
    )]
    pub http_max_headers: u16,
    /// Largest head of an HTTP/1 request in KiB, the request line included; HTTP/2
    /// allows the smaller of this and 16 KiB
    #[arg(
        long,
        value_name = "KIB",
        default_value_t = 408,
        value_parser = clap::value_parser!(u32).range(8..=65_536),
        hide_short_help = true
    )]
    pub http_max_header_kb: u32,
    /// The most requests in flight on one HTTP/2 connection
    #[arg(
        long,
        value_name = "N",
        default_value_t = 200,
        value_parser = clap::value_parser!(u32).range(1..),
        hide_short_help = true
    )]
    pub http2_max_streams: u32,
    /// Seconds between HTTP/2 pings, which close connections whose peer is gone (0: none)
    #[arg(
        long,
        value_name = "SECS",
        default_value = "30",
        value_parser = parse_limit,
        hide_short_help = true
    )]
    pub http2_ping_interval: Duration,
}

/// Seconds of a limit that 0 turns off.
fn parse_limit(text: &str) -> Result<Duration, String> {
    let seconds: f64 = text
        .parse()
        .map_err(|_| "expected a number of seconds".to_string())?;
    // a year is as good as no limit, and stays representable as a deadline
    if !(0.0..=31_536_000.0).contains(&seconds) {
        return Err("expected seconds from 0 to 31536000".into());
    }
    let d = Duration::from_secs_f64(seconds);
    if seconds > 0.0 && d < Duration::from_millis(1) {
        return Err("expected 0 or at least a millisecond".into());
    }
    Ok(d)
}

impl TransportArgs {
    pub fn limits(&self) -> Limits {
        let on = |d: Duration| (!d.is_zero()).then_some(d);
        Limits {
            max_connections: (self.max_connections > 0).then_some(self.max_connections),
            max_per_peer: match self.max_connections_per_peer {
                None => Some(DEFAULT_PER_PEER),
                Some(0) => None,
                Some(n) => Some(n),
            },
            count_loopback: self.max_connections_per_peer.is_some(),
            header_timeout: on(self.http_header_timeout),
            idle_timeout: on(self.http_idle_timeout),
            max_headers: self.http_max_headers.into(),
            max_header_bytes: self.http_max_header_kb << 10,
            h2_max_streams: self.http2_max_streams,
            h2_ping_interval: on(self.http2_ping_interval),
        }
    }
}

/// What [`serve`] and [`Admission`] enforce; `None` is no limit.
#[derive(Clone, Debug)]
pub struct Limits {
    pub max_connections: Option<usize>,
    pub max_per_peer: Option<usize>,
    /// whether loopback peers count against `max_per_peer`
    pub count_loopback: bool,
    pub header_timeout: Option<Duration>,
    pub idle_timeout: Option<Duration>,
    pub max_headers: usize,
    pub max_header_bytes: u32,
    pub h2_max_streams: u32,
    pub h2_ping_interval: Option<Duration>,
}

impl Default for Limits {
    /// The limits of a server started without transport flags.
    fn default() -> Limits {
        Limits {
            max_connections: Some(4096),
            max_per_peer: Some(DEFAULT_PER_PEER),
            count_loopback: false,
            header_timeout: Some(Duration::from_secs(75)),
            idle_timeout: Some(Duration::from_secs(75)),
            max_headers: DEFAULT_MAX_HEADERS,
            max_header_bytes: 408 << 10,
            h2_max_streams: 200,
            h2_ping_interval: Some(Duration::from_secs(30)),
        }
    }
}

impl Limits {
    fn builder(&self) -> Builder<TokioExecutor> {
        let mut b = Builder::new(TokioExecutor::new());
        // without a timer Hyper ignores its deadlines
        b.http1()
            .timer(TokioTimer::new())
            .header_read_timeout(self.header_timeout)
            .max_buf_size(self.max_header_bytes as usize);
        if self.max_headers != DEFAULT_MAX_HEADERS {
            b.http1().max_headers(self.max_headers);
        }
        b.http2()
            .timer(TokioTimer::new())
            // WebSockets over HTTP/2 (RFC 8441)
            .enable_connect_protocol()
            .max_concurrent_streams(self.h2_max_streams)
            .max_header_list_size(self.max_header_bytes.min(H2_MAX_HEADER_LIST))
            .max_pending_accept_reset_streams(H2_MAX_PENDING_RESETS)
            .max_local_error_reset_streams(H2_MAX_ERROR_RESETS)
            .keep_alive_interval(self.h2_ping_interval)
            .keep_alive_timeout(H2_PING_TIMEOUT);
        b
    }
}

// ----------------------------------------------------------------- metrics ------

/// Why a connection was refused when it was accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// `--max-connections`
    Total,
    /// `--max-connections-per-peer`
    Peer,
}

impl Refused {
    const ALL: [(Refused, &str); 2] = [(Refused::Total, "total"), (Refused::Peer, "peer")];
}

/// Which limit closed an open connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// no complete request head within the header timeout
    Header,
    /// no request in flight for the idle timeout
    Idle,
    /// an HTTP/2 ping without an answer
    Ping,
}

impl Closed {
    const ALL: [(Closed, &str); 3] = [
        (Closed::Header, "header_timeout"),
        (Closed::Idle, "idle"),
        (Closed::Ping, "ping_timeout"),
    ];
}

/// Counts of the main listener's connections (the `sparkles_http_connections*` metrics).
#[derive(Debug, Default)]
pub struct Stats {
    open: AtomicUsize,
    accepted: AtomicU64,
    refused: [AtomicU64; Refused::ALL.len()],
    closed: [AtomicU64; Closed::ALL.len()],
}

impl Stats {
    pub fn open(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }

    pub fn accepted(&self) -> u64 {
        self.accepted.load(Ordering::Relaxed)
    }

    pub fn refused(&self, why: Refused) -> u64 {
        self.refused[why as usize].load(Ordering::Relaxed)
    }

    pub fn closed(&self, why: Closed) -> u64 {
        self.closed[why as usize].load(Ordering::Relaxed)
    }

    fn count_closed(&self, why: Closed) {
        self.closed[why as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// The metric families in the Prometheus text format.
    pub fn render_metrics(&self, o: &mut String) {
        use std::fmt::Write;
        let family = |o: &mut String, name: &str, kind: &str, help: &str| {
            let _ = writeln!(o, "# HELP {name} {help}");
            let _ = writeln!(o, "# TYPE {name} {kind}");
        };
        let name = "sparkles_http_connections";
        family(
            o,
            name,
            "gauge",
            "Open connections, TLS handshakes included.",
        );
        let _ = writeln!(o, "{name} {}", self.open());
        let name = "sparkles_http_connections_accepted_total";
        family(
            o,
            name,
            "counter",
            "Connections accepted within the connection limits.",
        );
        let _ = writeln!(o, "{name} {}", self.accepted());
        let name = "sparkles_http_connections_refused_total";
        family(
            o,
            name,
            "counter",
            "Connections closed on arrival by a connection limit.",
        );
        for (why, label) in Refused::ALL {
            let _ = writeln!(o, "{name}{{limit=\"{label}\"}} {}", self.refused(why));
        }
        let name = "sparkles_http_connections_closed_total";
        family(
            o,
            name,
            "counter",
            "Open connections closed by a transport deadline.",
        );
        for (why, label) in Closed::ALL {
            let _ = writeln!(o, "{name}{{reason=\"{label}\"}} {}", self.closed(why));
        }
    }
}

// --------------------------------------------------------------- admission ------

/// Whether a peer address is a trusted proxy, whose connections carry many clients.
pub type Exempt = Box<dyn Fn(IpAddr) -> bool + Send + Sync>;

/// The connection caps of one listener.
#[derive(Clone)]
pub struct Admission(Arc<Inner>);

struct Inner {
    max: Option<usize>,
    per_peer: Option<usize>,
    count_loopback: bool,
    exempt: Exempt,
    /// connections by peer; an entry goes with its last connection
    peers: Mutex<HashMap<IpAddr, usize>>,
    warned: [AtomicBool; Refused::ALL.len()],
    stats: Arc<Stats>,
}

/// One open connection, counted until this is dropped.
pub struct Permit {
    inner: Arc<Inner>,
    peer: Option<IpAddr>,
}

/// What a peer is counted by: an IPv4 address, or the /64 of an IPv6 address.
fn peer_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

impl Admission {
    pub fn new(limits: &Limits, stats: Arc<Stats>, exempt: Exempt) -> Admission {
        Admission(Arc::new(Inner {
            max: limits.max_connections,
            per_peer: limits.max_per_peer,
            count_loopback: limits.count_loopback,
            exempt,
            peers: Mutex::default(),
            warned: Default::default(),
            stats,
        }))
    }

    /// Count a connection from `ip` (`None`: the Unix socket), or `None` when it is over
    /// a cap and must be closed.
    pub fn admit(&self, ip: Option<IpAddr>) -> Option<Permit> {
        let inner = &self.0;
        // one accept loop admits, so the count cannot pass the cap in between
        if inner.max.is_some_and(|max| inner.stats.open() >= max) {
            self.refuse(Refused::Total, ip);
            return None;
        }
        let peer = match (inner.per_peer, ip.map(|ip| ip.to_canonical())) {
            (Some(max), Some(ip))
                if (inner.count_loopback || !ip.is_loopback()) && !(inner.exempt)(ip) =>
            {
                let key = peer_key(ip);
                let mut peers = inner.peers.lock();
                let n = peers.entry(key).or_insert(0);
                if *n >= max {
                    drop(peers);
                    self.refuse(Refused::Peer, Some(ip));
                    return None;
                }
                *n += 1;
                Some(key)
            }
            _ => None,
        };
        inner.stats.open.fetch_add(1, Ordering::Relaxed);
        inner.stats.accepted.fetch_add(1, Ordering::Relaxed);
        Some(Permit {
            inner: inner.clone(),
            peer,
        })
    }

    fn refuse(&self, why: Refused, ip: Option<IpAddr>) {
        self.0.stats.refused[why as usize].fetch_add(1, Ordering::Relaxed);
        if self.0.warned[why as usize].swap(true, Ordering::Relaxed) {
            return;
        }
        let from = ip.map_or_else(|| "the Unix socket".to_string(), |ip| ip.to_string());
        let hint = match why {
            Refused::Total => "--max-connections is reached",
            Refused::Peer => {
                "it holds --max-connections-per-peer connections; list a reverse proxy with \
                 --rate-limit-trusted-proxy, which lifts the limit for it"
            }
        };
        tracing::warn!(
            target: "sparkles::transport",
            "refused a connection from {from}: {hint} (warned once; \
             sparkles_http_connections_refused_total counts them)"
        );
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.inner.stats.open.fetch_sub(1, Ordering::Relaxed);
        if let Some(key) = self.peer {
            let mut peers = self.inner.peers.lock();
            if let Some(n) = peers.get_mut(&key) {
                *n -= 1;
                if *n == 0 {
                    peers.remove(&key);
                }
            }
        }
    }
}

/// A listener whose connections were admitted.
pub trait Accept: Send + 'static {
    type Io: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// The next admitted connection.
    fn accept(&mut self) -> impl Future<Output = (Self::Io, Peer, Permit)> + Send;
}

/// A plain listener behind an [`Admission`].
pub struct Plain<L> {
    listener: L,
    admission: Admission,
}

impl<L> Plain<L> {
    pub fn new(listener: L, admission: Admission) -> Plain<L> {
        Plain {
            listener,
            admission,
        }
    }
}

impl Accept for Plain<TcpListener> {
    type Io = TcpStream;

    async fn accept(&mut self) -> (TcpStream, Peer, Permit) {
        loop {
            // axum's accept: connection errors are skipped, others wait a second
            let (io, addr) = Listener::accept(&mut self.listener).await;
            if let Some(permit) = self.admission.admit(Some(addr.ip())) {
                return (io, Peer::Tcp(addr), permit);
            }
        }
    }
}

#[cfg(unix)]
impl Accept for Plain<tokio::net::UnixListener> {
    type Io = tokio::net::UnixStream;

    async fn accept(&mut self) -> (Self::Io, Peer, Permit) {
        loop {
            let (io, _) = Listener::accept(&mut self.listener).await;
            if let Some(permit) = self.admission.admit(None) {
                return (io, Peer::Unix, permit);
            }
        }
    }
}

// ---------------------------------------------------------------- activity ------

/// What a connection is doing, shared by its socket, its requests and its deadline.
struct Activity {
    opened: Instant,
    /// requests whose response body has not ended
    inflight: AtomicUsize,
    /// milliseconds after `opened` of the last end of a request or progress of a response
    quiet_since: AtomicU64,
    /// a request arrived
    seen: AtomicBool,
    h2: AtomicBool,
    /// an HTTP/2 stream became a tunnel (a WebSocket), whose end Hyper does not report
    tunnel: AtomicBool,
    /// bytes arrived since the last request ended
    reading: AtomicBool,
}

/// What the deadline of a connection finds when it fires.
#[derive(Debug, PartialEq, Eq)]
enum Check {
    Wait(Instant),
    Expired(Closed),
    /// no limit applies any more
    Off,
}

/// The limit of a connection that has not sent a complete request, which is both unfinished
/// and idle: the shorter of the two timeouts, or the header timeout when they are equal.
fn first_deadline(limits: &Limits) -> (Option<Duration>, Closed) {
    match (limits.header_timeout, limits.idle_timeout) {
        (Some(header), Some(idle)) if idle < header => (Some(idle), Closed::Idle),
        (Some(header), _) => (Some(header), Closed::Header),
        (None, idle) => (idle, Closed::Idle),
    }
}

impl Activity {
    fn new() -> Activity {
        Activity {
            opened: Instant::now(),
            inflight: AtomicUsize::new(0),
            quiet_since: AtomicU64::new(0),
            seen: AtomicBool::new(false),
            h2: AtomicBool::new(false),
            tunnel: AtomicBool::new(false),
            reading: AtomicBool::new(false),
        }
    }

    fn touch(&self) {
        let at = self.opened.elapsed().as_millis() as u64;
        self.quiet_since.store(at, Ordering::Release);
    }

    fn begin(self: &Arc<Self>, version: hyper::Version) -> InFlight {
        self.inflight.fetch_add(1, Ordering::AcqRel);
        self.h2
            .store(version == hyper::Version::HTTP_2, Ordering::Relaxed);
        self.seen.store(true, Ordering::Release);
        InFlight(self.clone())
    }

    fn check(&self, limits: &Limits, now: Instant) -> Check {
        let idle = limits.idle_timeout;
        if self.tunnel.load(Ordering::Acquire) {
            // the pings still find a dead peer
            return Check::Off;
        }
        if self.inflight.load(Ordering::Acquire) > 0 {
            return idle.map_or(Check::Off, |d| Check::Wait(now + d));
        }
        let (since, limit, why) = if self.seen.load(Ordering::Acquire) {
            let quiet = Duration::from_millis(self.quiet_since.load(Ordering::Acquire));
            (self.opened + quiet, idle, Closed::Idle)
        } else {
            let (limit, why) = first_deadline(limits);
            (self.opened, limit, why)
        };
        match limit {
            None => Check::Off,
            Some(d) if since + d <= now => Check::Expired(why),
            Some(d) => Check::Wait(since + d),
        }
    }

    /// Which deadline of Hyper ended the connection.
    fn timed_out(&self) -> Closed {
        if self.h2.load(Ordering::Relaxed) {
            Closed::Ping
        } else if self.seen.load(Ordering::Relaxed) && !self.reading.load(Ordering::Relaxed) {
            // Hyper waits for the next head as soon as a response ended
            Closed::Idle
        } else {
            Closed::Header
        }
    }
}

/// A request from its head to the end of its response body.
struct InFlight(Arc<Activity>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.touch();
        self.0.reading.store(false, Ordering::Relaxed);
        self.0.inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A response body that keeps its request in flight.
struct Tracked {
    body: Body,
    _request: InFlight,
}

impl hyper::body::Body for Tracked {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// A connection's socket. It holds the permit, so an upgraded connection (a WebSocket)
/// counts until its socket closes. Hyper takes the last chunk of a response long before a
/// slow client has read it, so writes that make progress keep the connection from being
/// idle.
struct Conn<Io> {
    io: Io,
    activity: Arc<Activity>,
    _permit: Permit,
}

impl<Io> Conn<Io> {
    fn wrote(&self, r: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        if matches!(&r, Poll::Ready(Ok(n)) if *n > CONTROL_WRITE) {
            self.activity.touch();
        }
        r
    }
}

impl<Io: AsyncRead + Unpin> AsyncRead for Conn<Io> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.io).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.activity.reading.store(true, Ordering::Relaxed);
        }
        r
    }
}

impl<Io: AsyncWrite + Unpin> AsyncWrite for Conn<Io> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.io).poll_write(cx, buf);
        self.wrote(r)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.wrote(r)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
}

// ------------------------------------------------------------------- serve ------

/// Serve `app` on `listener` until `shutdown` ends, then let the requests in flight
/// finish. Each request carries its [`Peer`] as [`ConnectInfo`].
pub async fn serve<A: Accept>(
    mut listener: A,
    app: Router,
    limits: Limits,
    stats: Arc<Stats>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    // builds the routes once instead of per request
    let app: Router = app.with_state(());
    let shared = Arc::new(Shared {
        http: limits.builder(),
        limits,
        stats,
    });
    let (stop, stopping) = watch::channel(());
    let (closed, open) = watch::channel(());
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let (io, peer, permit) = tokio::select! {
            c = listener.accept() => c,
            () = &mut shutdown => break,
        };
        let activity = Arc::new(Activity::new());
        let io = Conn {
            io,
            activity: activity.clone(),
            _permit: permit,
        };
        let (app, shared) = (app.clone(), shared.clone());
        let (stopping, open) = (stopping.clone(), open.clone());
        tokio::spawn(async move {
            connection(io, peer, app, activity, shared, stopping).await;
            drop(open);
        });
    }
    drop(listener);
    stop.send_replace(());
    drop(open);
    closed.closed().await;
    Ok(())
}

struct Shared {
    http: Builder<TokioExecutor>,
    limits: Limits,
    stats: Arc<Stats>,
}

async fn connection<Io>(
    io: Conn<Io>,
    peer: Peer,
    app: Router,
    activity: Arc<Activity>,
    shared: Arc<Shared>,
    mut stopping: watch::Receiver<()>,
) where
    Io: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = {
        let activity = activity.clone();
        hyper::service::service_fn(move |mut req: hyper::Request<Incoming>| {
            let request = activity.begin(req.version());
            // over HTTP/1 a tunnel leaves Hyper's connection, which ends then
            let connect =
                req.version() == hyper::Version::HTTP_2 && req.method() == hyper::Method::CONNECT;
            req.extensions_mut().insert(ConnectInfo(peer.clone()));
            // a router is always ready
            let response = app.clone().call(req);
            async move {
                let Ok(response) = response.await;
                if connect && response.status().is_success() {
                    request.0.tunnel.store(true, Ordering::Release);
                }
                Ok::<_, Infallible>(response.map(|body| Tracked {
                    body,
                    _request: request,
                }))
            }
        })
    };
    let Shared {
        http,
        limits,
        stats,
    } = &*shared;
    let mut conn = std::pin::pin!(http.serve_connection_with_upgrades(TokioIo::new(io), service));
    let (first, _) = first_deadline(limits);
    let mut timed = first.is_some();
    let mut timer = std::pin::pin!(tokio::time::sleep(first.unwrap_or_default()));
    let (mut stopped, mut closing) = (false, false);
    loop {
        tokio::select! {
            r = conn.as_mut() => {
                // a connection that was asked to close is counted already
                if !closing
                    && let Err(e) = r
                    && e.downcast_ref::<hyper::Error>()
                        .is_some_and(hyper::Error::is_timeout)
                {
                    stats.count_closed(activity.timed_out());
                }
                break;
            }
            // an error: the server is gone, which stops the connection too
            _ = stopping.changed(), if !stopped => {
                stopped = true;
                conn.as_mut().graceful_shutdown();
            }
            () = timer.as_mut(), if timed => match activity.check(limits, Instant::now()) {
                Check::Wait(at) => timer.as_mut().reset(at),
                Check::Off => timed = false,
                // it was asked to close and has nothing in flight
                Check::Expired(_) if closing => break,
                Check::Expired(why) => {
                    stats.count_closed(why);
                    // no request was answered on it, so there is nothing to finish
                    if !activity.seen.load(Ordering::Acquire) {
                        break;
                    }
                    closing = true;
                    conn.as_mut().graceful_shutdown();
                    timer.as_mut().reset(Instant::now() + CLOSE_GRACE);
                }
            },
        }
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
