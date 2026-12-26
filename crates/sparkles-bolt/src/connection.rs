//! One connection: its handshake, its reader and its executor (spec F29 §2 to §8 and §11).

use crate::backend::{
    Account, Backend, Begun, Call, Cancel, Deadline, End, Fetch, Fetched, Opened, Piece, Query,
    Rows,
};
use crate::discovery;
use crate::frame::{Dechunker, Event};
use crate::handshake::{self, Choice, Version};
use crate::message::{Extra, Kind, Request, Response, Route, Run};
use crate::packstream::Value;
use crate::queue::{Next, Queue};
use crate::state::{Done, Machine, Step};
use crate::status::{Failure, Filter, Outcome, Status, entries, report};
use crate::wire::{self, Broken, Frames, Inbound};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

/// The time from the accept, or from a `LOGOFF`, to a `LOGON` that succeeds.
const LOGON_TIMEOUT: Duration = Duration::from_secs(30);

/// The most bytes of a message before the first `LOGON` succeeds.
const FIRST_MESSAGES: usize = 64 * 1024;

/// How long a message or a frame that has begun may wait for its next byte.
const STALLED: Duration = Duration::from_secs(30);

/// The keep-alives that may come at once. One a second is the rate over time.
const KEEP_ALIVES: f64 = 60.0;

/// How long a request runs without output before the connection sends a keep-alive.
const QUIET: Duration = Duration::from_secs(30);

/// How often an open result is checked for the cancellation of an administrator.
const TICK: Duration = Duration::from_secs(1);

/// How long a finished request may hold back the summaries before it.
const GATHER: Duration = Duration::from_millis(5);

/// How long a closing connection takes further input, so that the peer can read the last
/// failure before the socket resets.
const LINGER: Duration = Duration::from_secs(1);

/// The bytes of one read.
const READ: usize = 8 * 1024;

/// A message of this size is decoded away from the threads that serve sockets.
const LARGE_MESSAGE: usize = 128 * 1024;

/// The pieces of rows that wait for the socket.
const PIECES: usize = 2;

/// The settings of a listener.
#[derive(Clone, Debug)]
pub struct Config {
    pub max_connections: usize,
    /// for a connection without an open result or transaction
    pub idle_timeout: Duration,
    /// for a connection with one
    pub transaction_idle_timeout: Duration,
    /// the time of a query, `None` for no limit
    pub timeout: Option<Duration>,
    /// the most time that a client can ask for, `None` for no limit
    pub max_timeout: Option<Duration>,
    /// how long a write may block
    pub write_timeout: Option<Duration>,
    /// the most bytes of a message of a user
    pub max_message: usize,
    pub shutdown_grace: Duration,
    /// the address that routing tables name
    pub advertised_address: Option<String>,
    /// the version of the server
    pub version: String,
}

/// The two ends of a connection.
#[derive(Debug)]
pub struct Peer<C> {
    pub remote: SocketAddr,
    pub local: SocketAddr,
    pub certificate: Option<C>,
}

/// Counters for the server's metrics.
#[derive(Debug, Default)]
pub struct Stats {
    /// the connections that are open
    pub connections: AtomicU64,
    /// the explicit transactions that are open
    pub transactions: AtomicU64,
    /// connections closed at accept for a limit
    pub refused: AtomicU64,
    /// handshakes that agreed on a version
    pub handshakes: AtomicU64,
    /// connections that ended before they agreed on one
    pub handshakes_failed: AtomicU64,
    pub logon_failures: AtomicU64,
    messages: [AtomicU64; Kind::ALL.len()],
    next: AtomicU64,
}

impl Stats {
    /// The number of messages of each type.
    pub fn messages(&self) -> impl Iterator<Item = (&'static str, u64)> {
        Kind::ALL
            .iter()
            .zip(&self.messages)
            .map(|(k, n)| (k.name(), n.load(Ordering::Relaxed)))
    }

    fn message(&self, body: &[u8]) {
        let kind = body.get(1).and_then(|t| Kind::of(*t));
        if let Some(i) = kind.and_then(|k| Kind::ALL.iter().position(|a| *a == k)) {
            self.messages[i].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Counts something while it is open.
struct Counted<'a>(&'a AtomicU64);

impl<'a> Counted<'a> {
    fn new(n: &'a AtomicU64) -> Counted<'a> {
        n.fetch_add(1, Ordering::Relaxed);
        Counted(n)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Whether the listener is shutting down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Open,
    /// connections without open work close
    Draining,
    /// all connections close
    Stopped,
}

/// Wait until all connections close.
async fn stopped(phase: &mut watch::Receiver<Phase>) {
    let _ = phase.wait_for(|p| *p == Phase::Stopped).await;
}

/// Wait for a step that has no cancellation of its own, unless the server stops first.
async fn until_stopped<T>(
    phase: &watch::Receiver<Phase>,
    step: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    let mut phase = phase.clone();
    tokio::select! {
        biased;
        done = step => done,
        () = stopped(&mut phase) => Err(Failure::new(
            Status::DatabaseUnavailable,
            "the server is shutting down",
        )),
    }
}

/// What the listener hands to a connection.
pub(crate) struct Admitted {
    pub accepted: Instant,
    /// the share of a connection without a user
    pub anonymous: OwnedSemaphorePermit,
    pub phase: watch::Receiver<Phase>,
}

/// Serve a connection to its end.
pub(crate) async fn serve<S, B>(
    stream: S,
    peer: Peer<B::Certificate>,
    backend: Arc<B>,
    config: Arc<Config>,
    stats: Arc<Stats>,
    admitted: Admitted,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin,
    B: Backend,
{
    let _open = Counted::new(&stats.connections);
    let Admitted {
        accepted,
        anonymous,
        mut phase,
    } = admitted;
    let logon_by = accepted + LOGON_TIMEOUT;
    let (read, write) = tokio::io::split(stream);
    let mut source = Source::new(read);
    let mut out = Out::new(write, config.write_timeout, phase.clone());
    let agreed = tokio::select! {
        a = timeout_at(logon_by, shake(&mut source, &mut out, &*backend)) => a,
        _ = phase.wait_for(|p| *p != Phase::Open) => return,
    };
    let (version, manifest) = match agreed {
        Ok(Ok(Some(a))) => a,
        other => {
            tracing::debug!(
                target: "sparkles::bolt",
                remote = %peer.remote,
                "no Bolt handshake: {:?}",
                other.map(|r| r.err())
            );
            stats.handshakes_failed.fetch_add(1, Ordering::Relaxed);
            out.finish(&mut source).await;
            return;
        }
    };
    stats.handshakes.fetch_add(1, Ordering::Relaxed);
    let queue = Queue::new(FIRST_MESSAGES);
    {
        let id = format!("bolt-{}", stats.next.fetch_add(1, Ordering::Relaxed) + 1);
        let mut stop = phase.clone();
        let executor = Executor {
            decoded: Some(backend.account()),
            backend: &*backend,
            config: &config,
            stats: &stats,
            queue: &queue,
            out: &mut out,
            peer: &peer,
            id,
            manifest,
            phase,
            machine: Machine::new(version),
            version,
            anonymous: Some(anonymous),
            logon_by: Some(logon_by),
            last: Instant::now(),
            login: None,
            login_input: None,
            filter: Filter::default(),
            address: None,
            transaction: None,
            results: BTreeMap::new(),
        };
        let mut executor = pin!(executor.run());
        let mut reader = pin!(read_messages(&mut source, &queue));
        let mut stopped = pin!(stopped(&mut stop));
        let (mut reading, mut serving) = (true, true);
        loop {
            tokio::select! {
                () = &mut executor => break,
                () = &mut reader, if reading => reading = false,
                () = &mut stopped, if serving => {
                    serving = false;
                    queue.close();
                }
            }
        }
    }
    out.finish(&mut source).await;
}

// --------------------------------------------------------------------- input ------

/// The Bolt bytes of a connection.
struct Source<R> {
    read: R,
    wire: Inbound,
    /// what has arrived and nobody has taken
    bytes: Vec<u8>,
    raw: Vec<u8>,
    pong: Option<Vec<u8>>,
}

impl<R: AsyncRead + Unpin> Source<R> {
    fn new(read: R) -> Source<R> {
        Source {
            read,
            wire: Inbound::Raw,
            bytes: Vec::new(),
            raw: Vec::with_capacity(READ),
            pong: None,
        }
    }

    /// Read once from the socket. `false` at the end of the input.
    async fn fill(&mut self) -> io::Result<bool> {
        self.raw.clear();
        if self.read.read_buf(&mut self.raw).await? == 0 {
            return Ok(false);
        }
        match self.wire.push(&self.raw, &mut self.bytes, &mut self.pong) {
            Ok(()) => Ok(true),
            Err(Broken::Closed) => Ok(false),
            Err(Broken::Frame) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a WebSocket frame that Bolt does not use",
            )),
        }
    }

    async fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        while self.bytes.len() < N {
            if !self.fill().await? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        let mut out = [0; N];
        out.copy_from_slice(&self.bytes[..N]);
        self.bytes.drain(..N);
        Ok(out)
    }
}

/// Agree on a version, and tell whether the client used the manifest.
async fn shake<R, W, B>(
    source: &mut Source<R>,
    out: &mut Out<W>,
    backend: &B,
) -> io::Result<Option<(Version, bool)>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    B: Backend,
{
    let mut start = source.take::<4>().await?;
    if start == *b"GET " {
        let mut request = start.to_vec();
        loop {
            request.append(&mut source.bytes);
            if let Some(end) = wire::headers_end(&request) {
                let rest = request.split_off(end);
                let answer = wire::upgrade(&request, |h| backend.upgrade(h));
                out.raw(&answer.bytes).await?;
                if !answer.upgraded {
                    return Ok(None);
                }
                source.wire = Inbound::WebSocket(Frames::default());
                out.websocket = true;
                // a client waits for the answer, but nothing makes it
                if source
                    .wire
                    .push(&rest, &mut source.bytes, &mut source.pong)
                    .is_err()
                {
                    return Ok(None);
                }
                break;
            }
            if request.len() > wire::MAX_HEADERS || !source.fill().await? {
                return Ok(None);
            }
        }
        start = source.take::<4>().await?;
    }
    if start != handshake::MAGIC {
        return Ok(None);
    }
    let proposals = source.take::<16>().await?;
    match handshake::negotiate(&proposals) {
        Choice::None => {
            out.send(&handshake::NONE).await?;
            Ok(None)
        }
        Choice::Version(v) => {
            out.send(&v.bytes()).await?;
            Ok(Some((v, false)))
        }
        Choice::Manifest => {
            out.send(&handshake::manifest()).await?;
            let Some(v) = handshake::chosen(source.take::<4>().await?) else {
                return Ok(None);
            };
            // the capabilities, of which there are none
            for at in 0.. {
                let [byte] = source.take::<1>().await?;
                match handshake::zero(byte, at) {
                    None => {}
                    Some(true) => break,
                    Some(false) => return Ok(None),
                }
            }
            Ok(Some((v, true)))
        }
    }
}

/// Allows one keep-alive a second on average.
struct KeepAlives {
    left: f64,
    since: Instant,
}

impl KeepAlives {
    fn admit(&mut self) -> bool {
        let now = Instant::now();
        let more = now.duration_since(self.since).as_secs_f64();
        self.since = now;
        self.left = (self.left + more).min(KEEP_ALIVES) - 1.0;
        self.left >= 0.0
    }
}

/// Put the messages of a connection into its queue until the input ends.
async fn read_messages<R, A>(source: &mut Source<R>, queue: &Queue<A>)
where
    R: AsyncRead + Unpin,
    A: Account,
{
    let refuse = |status, text: &str| queue.fault(Failure::new(status, text));
    let mut chunks = Dechunker::default();
    let mut keep = KeepAlives {
        left: KEEP_ALIVES,
        since: Instant::now(),
    };
    loop {
        let mut input = &source.bytes[..];
        loop {
            match chunks.next(&mut input, queue.ceiling()) {
                Ok(None) => break,
                Ok(Some(Event::Message(m))) => {
                    if !queue.push(m) {
                        return;
                    }
                }
                Ok(Some(Event::KeepAlive)) => {
                    if !keep.admit() {
                        return refuse(Status::InvalidRequest, "too many keep-alives");
                    }
                }
                Err(_) => {
                    return refuse(
                        Status::InvalidFormat,
                        "a message is longer than the server accepts",
                    );
                }
            }
        }
        source.bytes.clear();
        if source.bytes.capacity() > 4 * READ {
            source.bytes = Vec::new();
        }
        if let Some(p) = source.pong.take() {
            if !keep.admit() {
                return refuse(Status::InvalidRequest, "too many pings");
            }
            queue.pong(p);
        }
        if !queue.arriving(chunks.held()) {
            return;
        }
        let filled = if chunks.partial() || source.wire.partial() {
            match timeout(STALLED, source.fill()).await {
                Ok(f) => f,
                Err(_) => {
                    return refuse(
                        Status::InvalidFormat,
                        "the rest of a message did not arrive in time",
                    );
                }
            }
        } else {
            source.fill().await
        };
        match filled {
            Ok(true) => {}
            Ok(false) => return queue.close(),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                return refuse(Status::InvalidFormat, &e.to_string());
            }
            Err(_) => return queue.close(),
        }
    }
}

// -------------------------------------------------------------------- output ------

/// The socket's write side. It gathers summaries, so that those of a pipelined batch
/// share a write.
struct Out<W> {
    write: W,
    websocket: bool,
    stall: Option<Duration>,
    buffer: Vec<u8>,
    /// a write failed or blocked for too long
    broken: bool,
    /// whether the bytes so far end with a message
    whole: bool,
    /// the last write
    last: Instant,
    /// ends a write that waits for the peer
    phase: watch::Receiver<Phase>,
}

impl<W: AsyncWrite + Unpin> Out<W> {
    fn new(write: W, stall: Option<Duration>, phase: watch::Receiver<Phase>) -> Out<W> {
        Out {
            write,
            websocket: false,
            stall,
            buffer: Vec::new(),
            broken: false,
            whole: true,
            last: Instant::now(),
            phase,
        }
    }

    /// Write bytes as they are. The stall limit is on each step of the write. A write that
    /// cannot go on when the server stops fails.
    async fn raw(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        if self.broken {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let Out {
            write,
            phase,
            stall,
            ..
        } = self;
        let stall = *stall;
        let step = async {
            while !bytes.is_empty() {
                let n = limited(stall, write.write(bytes)).await?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                bytes = &bytes[n..];
            }
            limited(stall, write.flush()).await
        };
        let wrote = tokio::select! {
            biased;
            w = step => w,
            () = stopped(phase) => Err(io::ErrorKind::ConnectionAborted.into()),
        };
        self.last = Instant::now();
        self.broken = wrote.is_err();
        wrote
    }

    /// Write Bolt bytes after those that are gathered.
    async fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.buffer.extend_from_slice(bytes);
        self.flush().await
    }

    async fn flush(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.buffer);
        if self.websocket {
            self.raw(&wire::binary(&bytes)).await
        } else {
            self.raw(&bytes).await
        }
    }

    async fn piece(&mut self, piece: Piece) -> io::Result<()> {
        self.whole = piece.whole;
        if !piece.whole && *self.phase.borrow() == Phase::Stopped {
            // a long row to a fast client does not hold the server either
            self.broken = true;
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if self.buffer.is_empty() {
            self.buffer = piece.bytes;
            self.flush().await
        } else {
            self.send(&piece.bytes).await
        }
    }

    /// Answer a ping and send a keep-alive when they are due.
    async fn attend<A: Account>(&mut self, queue: &Queue<A>) -> io::Result<()> {
        if let Some(p) = queue.take_pong() {
            self.raw(&wire::pong(&p)).await?;
        }
        if self.whole && self.last.elapsed() >= QUIET {
            self.buffer.extend_from_slice(&[0, 0]);
        }
        self.flush().await
    }

    /// Close the connection after the peer had time to read what was written.
    async fn finish<R: AsyncRead + Unpin>(&mut self, source: &mut Source<R>) {
        let _ = timeout(LINGER, async {
            if !self.broken {
                self.flush().await?;
                if self.websocket {
                    self.raw(&wire::close()).await?;
                }
                self.write.shutdown().await?;
                // without this, input that nobody read makes the socket reset
                loop {
                    source.raw.clear();
                    if source.read.read_buf(&mut source.raw).await? == 0 {
                        break;
                    }
                }
            }
            io::Result::Ok(())
        })
        .await;
    }
}

async fn limited<T>(
    stall: Option<Duration>,
    step: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    match stall {
        None => step.await,
        Some(t) => timeout(t, step)
            .await
            .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())),
    }
}

/// Wait for a request. Meanwhile write its rows, and keep the connection alive when there
/// are none. A failed write cancels the request.
async fn perform<W, A, T>(
    out: &mut Out<W>,
    queue: &Queue<A>,
    cancel: &Cancel,
    mut pieces: Option<mpsc::Receiver<Piece>>,
    work: impl Future<Output = T>,
) -> T
where
    W: AsyncWrite + Unpin,
    A: Account,
{
    let mut work = pin!(work);
    let mut done = None;
    let mut tick = Instant::now() + GATHER;
    loop {
        if pieces.is_none()
            && let Some(t) = done.take()
        {
            return t;
        }
        let next = async {
            match &mut pieces {
                Some(p) => p.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            piece = next => match piece {
                None => pieces = None,
                // a message that has begun is completed, and nothing follows it
                Some(_) if out.broken || (out.whole && cancel.abandoned()) => {}
                Some(p) => {
                    if out.piece(p).await.is_err() {
                        cancel.cancel();
                    }
                }
            },
            t = &mut work, if done.is_none() => done = Some(t),
            () = sleep_until(tick) => {
                tick = Instant::now() + TICK;
                if !out.broken && out.attend(queue).await.is_err() {
                    cancel.cancel();
                }
            }
        }
    }
}

// ------------------------------------------------------------------ executor ------

type Summary = Vec<(&'static str, Value)>;

struct Transaction<'a, T, A> {
    begun: Begun<T>,
    /// charges the options of its BEGIN
    input: Option<A>,
    extra: Extra,
    deadline: Deadline,
    _count: Counted<'a>,
}

/// An open result.
struct Outcomes<C, A> {
    rows: Origin<C>,
    /// charges the text, the parameters and the options of its RUN
    input: Option<A>,
    cancel: Cancel,
    deadline: Deadline,
    database: Arc<str>,
    bookmark: Option<String>,
    filter: Filter,
    /// whether it produced a row
    any: bool,
}

enum Origin<C> {
    Engine(C),
    /// the rows of a discovery statement
    Fixed(VecDeque<Vec<Value>>),
}

struct Executor<'a, B: Backend, W> {
    backend: &'a B,
    config: &'a Config,
    stats: &'a Stats,
    queue: &'a Queue<B::Account>,
    out: &'a mut Out<W>,
    peer: &'a Peer<B::Certificate>,
    id: String,
    manifest: bool,
    phase: watch::Receiver<Phase>,
    machine: Machine,
    version: Version,
    /// charges the values of the message in hand. What keeps them takes the account too.
    decoded: Option<B::Account>,
    anonymous: Option<OwnedSemaphorePermit>,
    /// when the connection ends without a user
    logon_by: Option<Instant>,
    /// when the last request ended
    last: Instant,
    login: Option<B::Login>,
    /// charges the credentials of the user
    login_input: Option<B::Account>,
    filter: Filter,
    /// the address that the client connected to
    address: Option<String>,
    transaction: Option<Transaction<'a, B::Transaction, B::Account>>,
    results: BTreeMap<i64, Outcomes<B::Cursor, B::Account>>,
}

/// What ends the wait for a message.
enum Wake {
    Next(Next),
    /// check what is due
    Time,
    Phase,
}

impl<B: Backend, W: AsyncWrite + Unpin + Send> Executor<'_, B, W> {
    async fn run(mut self) {
        loop {
            if self.queue.is_empty() && self.out.flush().await.is_err() {
                break;
            }
            let wake = self.wait().await;
            if let Some(failure) = self.due() {
                // the client hears of it with its next request
                self.release().await;
                self.machine.expire(failure);
            }
            let open = self.open();
            match wake {
                Wake::Next(Next::Message(m, interrupted)) => {
                    let go = self.handle(m, interrupted).await;
                    if let Some(d) = &mut self.decoded {
                        d.resize(0);
                    }
                    self.last = Instant::now();
                    if !go {
                        break;
                    }
                }
                Wake::Next(Next::Pong) => {
                    if self.out.attend(self.queue).await.is_err() {
                        break;
                    }
                }
                Wake::Next(Next::Fault(f)) => {
                    self.answer(&Response::Failure(f));
                    break;
                }
                Wake::Next(Next::Closed) => break,
                Wake::Time if open => {}
                Wake::Time => {
                    let end = self
                        .logon_by
                        .unwrap_or(self.last + self.config.idle_timeout);
                    if Instant::now() >= end {
                        break;
                    }
                }
                Wake::Phase => {
                    if !open && self.queue.is_empty() {
                        break;
                    }
                }
            }
        }
        self.release().await;
    }

    fn open(&self) -> bool {
        self.transaction.is_some() || !self.results.is_empty()
    }

    async fn wait(&mut self) -> Wake {
        let open = self.open();
        let until = if open {
            // the earliest deadline, and a look at the cancellations
            let next = self
                .results
                .values()
                .map(|r| r.deadline)
                .chain(self.transaction.iter().map(|t| t.deadline))
                .filter_map(|d| d.at)
                .min()
                .map(Instant::from_std);
            let tick = Instant::now() + TICK;
            next.map_or(tick, |n| n.min(tick))
        } else {
            self.logon_by
                .unwrap_or(self.last + self.config.idle_timeout)
        };
        let draining = *self.phase.borrow() != Phase::Open;
        if draining && !open && self.queue.is_empty() {
            return Wake::Phase;
        }
        tokio::select! {
            biased;
            n = self.queue.next() => Wake::Next(n),
            () = sleep_until(until) => Wake::Time,
            _ = self.phase.changed(), if !draining => Wake::Phase,
        }
    }

    /// Why the open transaction or result must end now.
    fn due(&self) -> Option<Failure> {
        if !self.open() {
            return None;
        }
        let passed = self
            .transaction
            .iter()
            .map(|t| t.deadline)
            .chain(self.results.values().map(|r| r.deadline))
            .find(Deadline::passed);
        if let Some(d) = passed {
            return Some(Failure::new(
                d.status(),
                "the time limit passed before the client took the rest of the result",
            ));
        }
        if self.results.values().any(|r| r.cancel.is_cancelled()) {
            return Some(Failure::new(Status::Terminated, "the query was cancelled"));
        }
        (self.last.elapsed() >= self.config.transaction_idle_timeout).then(|| {
            Failure::new(
                Status::Terminated,
                "the client left the transaction or the result idle for too long",
            )
        })
    }

    /// Close the results and the transaction.
    async fn release(&mut self) {
        let (mut cursors, mut inputs) = (Vec::new(), Vec::new());
        for r in std::mem::take(&mut self.results).into_values() {
            inputs.extend(r.input);
            if let Origin::Engine(c) = r.rows {
                cursors.push(c);
            }
        }
        let transaction = self.transaction.take().map(|t| {
            inputs.extend(t.input);
            t.begun.transaction
        });
        if !cursors.is_empty() || transaction.is_some() {
            self.backend.release(cursors, transaction).await;
        }
        // a cursor can hold values of its message until it is gone
        drop(inputs);
    }

    fn answer(&mut self, r: &Response) {
        self.out.buffer.extend(r.bytes(self.version));
    }

    /// Decode a message and decide what it does.
    async fn accept(&mut self, message: Vec<u8>) -> Step {
        fn accept<A: Account>(
            machine: &mut Machine,
            account: &mut Option<A>,
            kept: u64,
            message: &[u8],
        ) -> Step {
            let limit = account.as_ref().map_or(u64::MAX, |a| a.limit());
            let mut total = 0u64;
            machine.accept(message, limit.saturating_sub(kept), &mut |n| {
                total += n as u64;
                account.as_mut().is_none_or(|a| a.resize(total))
            })
        }
        if self.decoded.is_none() {
            self.decoded = Some(self.backend.account());
        }
        // what is held beside the decoded values, even when nobody else sends anything
        let login = self.login_input.as_ref().map_or(0, |a| a.held());
        let kept = login + message.capacity() as u64;
        if message.len() < LARGE_MESSAGE {
            let step = accept(&mut self.machine, &mut self.decoded, kept, &message);
            drop(message);
            self.queue.decoded();
            return step;
        }
        let mut machine = std::mem::replace(&mut self.machine, Machine::new(self.version));
        let mut account = self.decoded.take();
        let done = tokio::task::spawn_blocking(move || {
            let step = accept(&mut machine, &mut account, kept, &message);
            drop(message);
            (step, machine, account)
        });
        let done = done.await;
        self.queue.decoded();
        match done {
            Ok((step, machine, account)) => {
                self.machine = machine;
                self.decoded = account;
                step
            }
            Err(_) => Step::Close,
        }
    }

    /// Handle a message. `false` ends the connection.
    async fn handle(&mut self, message: Vec<u8>, interrupted: bool) -> bool {
        self.stats.message(&message);
        if interrupted && self.machine.state().authenticated() {
            // a RESET that waits behind it drops it
            self.answer(&Response::Ignored);
            return true;
        }
        let (request, result) = match self.accept(message).await {
            Step::Close => return false,
            Step::Ignore => {
                self.answer(&Response::Ignored);
                return true;
            }
            Step::Refuse { failure, close } => {
                self.release().await;
                self.answer(&Response::Failure(failure));
                return !close;
            }
            Step::Perform { request, result } => (request, result),
        };
        let kind = request.kind();
        let done = self.request(request, result).await;
        // a RESET ends every request but those that change the user, and itself
        let settled = matches!(kind, Kind::Hello | Kind::Logon | Kind::Logoff | Kind::Reset)
            || self.queue.settle();
        if !settled {
            self.release().await;
            self.machine.failed();
            self.answer(&Response::Ignored);
            return !self.out.broken;
        }
        match done {
            Ok((done, entries)) => {
                self.machine.done(done);
                self.answer(&Response::Success(entries));
                !self.out.broken
            }
            Err(f) => {
                self.release().await;
                let over = self.machine.failed();
                self.answer(&Response::Failure(f));
                !over && !self.out.broken
            }
        }
    }

    async fn request(&mut self, request: Request, result: i64) -> Result<(Done, Summary), Failure> {
        let plain = |entries| Ok((Done::Plain, entries));
        match request {
            Request::Hello(h) => {
                tracing::debug!(
                    target: "sparkles::bolt",
                    remote = %self.peer.remote,
                    connection = self.id,
                    version = self.version.name(),
                    user_agent = h.user_agent,
                    bolt_agent = h.bolt_agent,
                    "HELLO"
                );
                self.filter = h.filter;
                self.address = h.address;
                let mut out = vec![
                    (
                        "server",
                        Value::string(format!(
                            "Neo4j/{} compatible Sparkles/{}",
                            discovery::COMPATIBLE,
                            self.config.version
                        )),
                    ),
                    ("connection_id", Value::string(&*self.id)),
                    (
                        "hints",
                        entries([
                            ("connection.recv_timeout_seconds", Value::Integer(120)),
                            ("telemetry.enabled", Value::Boolean(false)),
                        ]),
                    ),
                ];
                if self.manifest {
                    out.push(("protocol_version", Value::string(self.version.name())));
                }
                plain(out)
            }
            Request::Logon(credentials) => {
                let by = self.logon_by.unwrap_or(Instant::now() + LOGON_TIMEOUT);
                let logon = self.backend.logon(self.peer, credentials);
                let logon = until_stopped(&self.phase, logon);
                let login = match timeout_at(by, logon).await {
                    Ok(l) => l,
                    Err(_) => Err(Failure::new(
                        Status::AuthProviderFailed,
                        "the logon took too long",
                    )),
                };
                let login = login.inspect_err(|_| {
                    self.stats.logon_failures.fetch_add(1, Ordering::Relaxed);
                })?;
                self.login = Some(login);
                self.login_input = self.decoded.take();
                self.logon_by = None;
                self.anonymous = None;
                // a longer message could not be held even by an idle server
                let account = self.backend.account();
                let login = self.login_input.as_ref().map_or(0, |a| a.held());
                let room = account.limit().saturating_sub(login);
                let room = usize::try_from(room).unwrap_or(usize::MAX);
                self.queue
                    .authenticate(self.config.max_message.min(room), account);
                plain(if self.version >= Version::V5_8 {
                    vec![("advertised_address", Value::string(self.advertised(None)))]
                } else {
                    Vec::new()
                })
            }
            Request::Logoff => {
                self.login = None;
                self.login_input = None;
                self.logon_by = Some(Instant::now() + LOGON_TIMEOUT);
                plain(Vec::new())
            }
            Request::Telemetry | Request::Goodbye => plain(Vec::new()),
            Request::Reset => {
                self.release().await;
                plain(Vec::new())
            }
            Request::Run(r) => {
                let entries = self.query(r, result).await?;
                Ok((Done::Opened, entries))
            }
            Request::Pull(f) => self.fetch(result, f.rows, true).await,
            Request::Discard(f) => self.fetch(result, f.rows, false).await,
            Request::Begin(extra) => plain(self.begin(extra).await?),
            Request::Commit => {
                // a change of the grants ends the transaction here too
                self.checked().await?;
                let bookmark = self
                    .transaction
                    .as_ref()
                    .and_then(|t| self.backend.commit(&t.begun.transaction));
                self.release().await;
                plain(
                    bookmark
                        .map(|b| ("bookmark", Value::string(b)))
                        .into_iter()
                        .collect(),
                )
            }
            Request::Rollback => {
                self.release().await;
                plain(Vec::new())
            }
            Request::Route(r) => plain(self.route(r).await?),
        }
    }

    /// The address that clients reach the server at.
    fn advertised(&self, named: Option<&str>) -> String {
        let configured = self.config.advertised_address.as_deref();
        match configured.or(named).or(self.address.as_deref()) {
            Some(a) => a.to_string(),
            None => self.peer.local.to_string(),
        }
    }

    /// The user, whose credentials and grants still hold.
    async fn checked(&mut self) -> Result<&B::Login, Failure> {
        let open = self.open();
        let Some(login) = &mut self.login else {
            return Err(Failure::new(Status::Unauthorized, "nobody has logged on"));
        };
        let check = self.backend.check(self.peer, login, open);
        until_stopped(&self.phase, check).await?;
        Ok(login)
    }

    /// The deadline for a time that a client asks for.
    fn deadline(&self, asked: Option<u64>, default: Option<Duration>) -> Deadline {
        let max = self.config.max_timeout;
        let (time, client) = match asked {
            None => (default, false),
            Some(0) => (max, false),
            Some(ms) => {
                let time = Duration::from_millis(ms);
                match max {
                    Some(m) if time > m => (Some(m), false),
                    _ => (Some(time), true),
                }
            }
        };
        Deadline {
            // a time beyond the clock is no limit
            at: time.and_then(|t| std::time::Instant::now().checked_add(t)),
            client,
        }
    }

    async fn begin(&mut self, extra: Extra) -> Result<Summary, Failure> {
        impersonation(extra.impersonate)?;
        let deadline = self.deadline(extra.timeout, self.config.max_timeout);
        self.checked().await?;
        let cancel = Cancel::default();
        self.queue.begin(&cancel);
        let Some(login) = &self.login else {
            return Err(Failure::new(Status::Unauthorized, "nobody has logged on"));
        };
        let call = Call {
            peer: self.peer,
            login,
            cancel: &cancel,
            deadline,
        };
        let work = self.backend.begin(call, &extra);
        let begun = perform(self.out, self.queue, &cancel, None, work).await?;
        if deadline.passed() {
            let late = Some(begun.transaction);
            self.backend.release(Vec::new(), late).await;
            return Err(Failure::new(
                deadline.status(),
                "the time limit passed before the transaction was open",
            ));
        }
        let summary = self.resolved(&extra, &begun.database);
        self.transaction = Some(Transaction {
            begun,
            input: self.decoded.take(),
            extra,
            deadline,
            _count: Counted::new(&self.stats.transactions),
        });
        Ok(summary)
    }

    /// The name of the database, for a client that named none.
    fn resolved(&self, extra: &Extra, database: &Arc<str>) -> Summary {
        if self.version >= Version::V5_8 && extra.database.is_none() {
            vec![("db", Value::String(database.clone()))]
        } else {
            Vec::new()
        }
    }

    async fn query(&mut self, run: Run, result: i64) -> Result<Summary, Failure> {
        let started = Instant::now();
        let Run {
            query,
            parameters,
            extra,
        } = run;
        impersonation(extra.impersonate)?;
        let deadline = match &self.transaction {
            Some(t) => t.deadline.min(self.deadline(None, self.config.timeout)),
            None => self.deadline(extra.timeout, self.config.timeout),
        };
        self.checked().await?;
        let cancel = Cancel::default();
        self.queue.begin(&cancel);
        let Some(login) = &self.login else {
            return Err(Failure::new(Status::Unauthorized, "nobody has logged on"));
        };
        let statement = discovery::parse(&query).transpose()?;
        let (rows, fields, database, bookmark) = if let Some(s) = statement {
            until_stopped(&self.phase, self.backend.admit(self.peer, login)).await?;
            let database = match &self.transaction {
                Some(t) => t.begun.database.clone(),
                None => discovery_database(self.backend, login, &extra)?,
            };
            let databases = self.backend.databases(login);
            let rows = s.rows(&self.config.version, &databases, &self.advertised(None));
            let fields = s.columns.iter().map(|c| Arc::from(*c)).collect();
            (Origin::Fixed(rows.into()), fields, database, None)
        } else {
            let transaction = self.transaction.as_ref();
            let call = Call {
                peer: self.peer,
                login,
                cancel: &cancel,
                deadline,
            };
            let query = Query {
                text: query,
                parameters,
                extra: transaction.map_or(&extra, |t| &t.extra),
                transaction: transaction.map(|t| &t.begun.transaction),
            };
            let work = self.backend.run(call, query);
            let Opened {
                cursor,
                fields,
                database,
                bookmark,
            } = perform(self.out, self.queue, &cancel, None, work).await?;
            (Origin::Engine(cursor), fields, database, bookmark)
        };
        let base = match &self.transaction {
            Some(t) => t.extra.filter(&self.filter),
            None => self.filter,
        };
        let mut summary = vec![
            (
                "fields",
                Value::List(fields.into_iter().map(Value::String).collect()),
            ),
            ("t_first", milliseconds(started)),
        ];
        if self.transaction.is_some() {
            summary.push(("qid", Value::Integer(result)));
        } else {
            summary.extend(self.resolved(&extra, &database));
        }
        self.results.insert(
            result,
            Outcomes {
                rows,
                input: self.decoded.take(),
                cancel,
                deadline,
                database,
                bookmark: bookmark.filter(|_| self.transaction.is_none()),
                filter: extra.filter(&base),
                any: false,
            },
        );
        Ok(summary)
    }

    async fn fetch(
        &mut self,
        result: i64,
        rows: Option<u64>,
        send: bool,
    ) -> Result<(Done, Summary), Failure> {
        let started = Instant::now();
        self.checked().await?;
        let Some(mut open) = self.results.remove(&result) else {
            return Err(Failure::new(Status::Internal, "the result is not open"));
        };
        self.queue.begin(&open.cancel);
        let (left, fetched) = match open.rows {
            Origin::Fixed(rest) => self.fixed(rest, rows, send).await,
            Origin::Engine(cursor) => {
                let (to, pieces) = if send {
                    let (to, pieces) = mpsc::channel(PIECES);
                    (Some(Rows::new(to)), Some(pieces))
                } else {
                    (None, None)
                };
                let fetch = Fetch { rows, rows_out: to };
                let work = self.backend.fetch(cursor, fetch);
                let (cursor, fetched) =
                    perform(self.out, self.queue, &open.cancel, pieces, work).await?;
                (cursor.map(Origin::Engine), fetched)
            }
        };
        open.any |= fetched.rows > 0;
        if let Some(rows) = left {
            open.rows = rows;
            self.results.insert(result, open);
            return Ok((Done::Paused, vec![("has_more", Value::Boolean(true))]));
        }
        let end = fetched.end.unwrap_or(End {
            notes: Vec::new(),
            plan: None,
            complete: true,
        });
        let outcome = if open.any {
            Outcome::Rows
        } else if end.complete {
            Outcome::NoRows
        } else {
            Outcome::Omitted
        };
        let mut summary = vec![
            ("type", Value::string("r")),
            ("t_last", milliseconds(started)),
            ("db", Value::String(open.database)),
        ];
        summary.extend(open.bookmark.map(|b| ("bookmark", Value::string(b))));
        summary.extend(report(self.version, outcome, &end.notes, &open.filter));
        summary.extend(end.plan);
        Ok((Done::Finished, summary))
    }

    /// Send the rows of a discovery statement.
    async fn fixed(
        &mut self,
        mut rest: VecDeque<Vec<Value>>,
        rows: Option<u64>,
        send: bool,
    ) -> (Option<Origin<B::Cursor>>, Fetched) {
        let all = rest.len();
        let take = rows.map_or(all, |n| usize::try_from(n).unwrap_or(all).min(all));
        // a DISCARD of everything closes the result as it does for a query
        let closed = !send && rows.is_none() && all > 0;
        for row in rest.drain(..take) {
            if send && !self.out.broken {
                let record = crate::packstream::Structure {
                    tag: crate::message::RECORD,
                    fields: vec![Value::List(row)],
                };
                self.out.buffer.extend(crate::message::message(&record));
                if self.out.buffer.len() >= 64 * 1024 {
                    let _ = self.out.flush().await;
                }
            }
        }
        let left = (!rest.is_empty()).then_some(Origin::Fixed(rest));
        let fetched = Fetched {
            rows: if closed { 0 } else { take as u64 },
            end: left.is_none().then(|| End {
                notes: Vec::new(),
                plan: None,
                complete: !closed,
            }),
        };
        (left, fetched)
    }

    async fn route(&mut self, r: Route) -> Result<Summary, Failure> {
        impersonation(r.impersonate)?;
        let backend = self.backend;
        let login = self.checked().await?;
        let database = backend.route(login, r.database.as_deref(), &r.bookmarks)?;
        let address = self.advertised(r.address.as_deref());
        let servers = ["ROUTE", "READ", "WRITE"].map(|role| {
            entries([
                ("role", Value::string(role)),
                ("addresses", Value::List(vec![Value::string(&*address)])),
            ])
        });
        let table = entries([
            ("ttl", Value::Integer(300)),
            ("db", Value::String(database)),
            ("servers", Value::List(servers.into())),
        ]);
        Ok(vec![("rt", table)])
    }
}

fn impersonation(asked: bool) -> Result<(), Failure> {
    if asked {
        return Err(Failure::new(
            Status::Forbidden,
            "the server does not support impersonation",
        ));
    }
    Ok(())
}

fn milliseconds(since: Instant) -> Value {
    Value::Integer(i64::try_from(since.elapsed().as_millis()).unwrap_or(i64::MAX))
}

/// The database that a discovery statement reports, which can do without one.
fn discovery_database<B: Backend>(
    backend: &B,
    login: &B::Login,
    extra: &Extra,
) -> Result<Arc<str>, Failure> {
    let system = || Arc::from("system");
    match backend.route(login, extra.database.as_deref(), &extra.bookmarks) {
        Err(f)
            if f.status == Status::DatabaseNotFound
                && extra.database.as_deref().is_none_or(|d| d == "neo4j") =>
        {
            Ok(system())
        }
        other => other,
    }
}

#[cfg(test)]
#[path = "connection_tests.rs"]
mod tests;
