//! What the protocol needs from the server (spec F29 §10).

use crate::connection::Peer;
use crate::discovery::Database;
use crate::frame::{Chunks, framed};
use crate::message::{Credentials, Extra, Mode, RECORD};
use crate::packstream::{self, Sink, Value};
use crate::status::{Failure, Note, Status};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::sync::{Notify, mpsc};
use tungstenite::http::{HeaderMap, StatusCode};

/// Memory that a connection holds for its input. Dropping an account releases it.
pub trait Account: Send + Sync {
    /// Hold `bytes` in place of what was held. `false` leaves the account as it was.
    fn resize(&mut self, bytes: u64) -> bool;

    /// The bytes held now.
    fn held(&self) -> u64;

    /// The most bytes that all accounts can hold together. What needs more can never be
    /// held, however little the others take.
    fn limit(&self) -> u64;
}

/// Ends a request. The flag is for the engine's checks, and [`Cancel::cancelled`] for
/// code that waits.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<Flag>);

#[derive(Debug, Default)]
struct Flag {
    set: Arc<AtomicBool>,
    /// whether the connection asked, and not an administrator or the server
    client: AtomicBool,
    wake: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.client.store(true, Ordering::Release);
        self.0.set.store(true, Ordering::Release);
        self.0.wake.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.set.load(Ordering::Acquire)
    }

    /// Whether the client gave the request up, so that its rows go nowhere. A backend can
    /// set the flag of a query that has ended, whose last rows are still on their way.
    pub(crate) fn abandoned(&self) -> bool {
        self.0.client.load(Ordering::Acquire)
    }

    /// The flag that the engine reads. Setting it does not wake [`Cancel::cancelled`].
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.0.set.clone()
    }

    pub async fn cancelled(&self) {
        loop {
            let woken = self.0.wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            woken.await;
        }
    }
}

/// When a query or a transaction ends at the latest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Deadline {
    pub at: Option<Instant>,
    /// whether the time is the client's own `tx_timeout`
    pub client: bool,
}

impl Deadline {
    pub fn passed(&self) -> bool {
        self.at.is_some_and(|at| Instant::now() >= at)
    }

    /// The earlier of two deadlines.
    pub fn min(self, other: Deadline) -> Deadline {
        match (self.at, other.at) {
            (Some(a), Some(b)) if a <= b => self,
            (Some(_), None) => self,
            _ => other,
        }
    }

    pub fn status(&self) -> Status {
        if self.client {
            Status::TimedOutByClient
        } else {
            Status::TimedOut
        }
    }
}

/// What a request runs under.
pub struct Call<'a, B: Backend> {
    pub peer: &'a Peer<B::Certificate>,
    pub login: &'a B::Login,
    pub cancel: &'a Cancel,
    pub deadline: Deadline,
}

/// An open transaction.
pub struct Begun<T> {
    pub transaction: T,
    /// the name of its database
    pub database: Arc<str>,
}

/// A query to run.
pub struct Query<'a, T> {
    pub text: Arc<str>,
    pub parameters: Vec<(Arc<str>, Value)>,
    /// the options of an auto-commit query, or those of the transaction
    pub extra: &'a Extra,
    pub transaction: Option<&'a T>,
}

impl<T> Query<'_, T> {
    pub fn mode(&self) -> Mode {
        self.extra.mode
    }
}

/// An open result.
pub struct Opened<C> {
    pub cursor: C,
    pub fields: Vec<Arc<str>>,
    pub database: Arc<str>,
    /// the bookmark of the snapshot that the query reads
    pub bookmark: Option<String>,
}

/// What a fetch did.
pub struct Fetched {
    /// the rows sent or skipped
    pub rows: u64,
    /// set when the result is closed
    pub end: Option<End>,
}

/// The end of a result.
pub struct End {
    pub notes: Vec<Note>,
    /// `plan` or `profile` with its value
    pub plan: Option<(&'static str, Value)>,
    /// whether the query ran to its end, and did not only plan or stop early
    pub complete: bool,
}

/// How many rows a fetch takes, and what it does with them.
pub struct Fetch {
    /// `None` for all that are left
    pub rows: Option<u64>,
    /// where the rows go, or `None` to skip them
    pub rows_out: Option<Rows>,
}

/// The consumer of the rows is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

/// Why a row was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsent {
    /// the consumer is gone
    Gone,
    /// the message of the row is longer than the room for it, and no byte of it was sent
    TooLarge,
}

pub(crate) struct Piece {
    pub bytes: Vec<u8>,
    /// whether the piece ends with a message
    pub whole: bool,
}

type Send_ = Box<dyn FnMut(Vec<u8>, bool) + Send>;

/// The bytes of a row that are kept while its size is not known. A longer row is encoded
/// once to measure it and once to send it.
const STAGE: u64 = 64 * 1024;

/// Measures a message, and keeps it when it is short.
struct Stage<'a> {
    kept: &'a mut Vec<u8>,
    size: u64,
    /// the size that is not exceeded by a message that is sent
    room: u64,
}

impl Sink for Stage<'_> {
    fn put(&mut self, bytes: &[u8]) {
        self.size += bytes.len() as u64;
        if self.size <= STAGE {
            self.kept.extend_from_slice(bytes);
        }
    }

    fn full(&self) -> bool {
        self.size > self.room
    }
}

/// Encodes rows as `RECORD` messages and hands them to the connection. A slow client
/// holds the producer back, and a row takes no more memory than one piece of its message.
pub struct Rows {
    chunks: Chunks<Send_>,
    gone: Arc<AtomicBool>,
    sent: Arc<std::sync::atomic::AtomicU64>,
    /// the room of a [`Stage`]
    stage: Vec<u8>,
}

impl Rows {
    pub(crate) fn new(to: mpsc::Sender<Piece>) -> Rows {
        let gone = Arc::new(AtomicBool::new(false));
        let sent = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (stopped, count) = (gone.clone(), sent.clone());
        let send: Send_ = Box::new(move |bytes, whole| {
            count.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            if !stopped.load(Ordering::Relaxed) && to.blocking_send(Piece { bytes, whole }).is_err()
            {
                stopped.store(true, Ordering::Relaxed);
            }
        });
        Rows {
            chunks: Chunks::new(send),
            gone,
            sent,
            stage: Vec::new(),
        }
    }

    /// Send a row of `columns` values, which `write` encodes one after the other. The
    /// message takes at most `room` bytes with its framing, or none of it is sent. A long
    /// row calls `write` twice, and it must write the same values each time. It can stop
    /// early when the sink is full. Call this from a thread that may block.
    pub fn row(
        &mut self,
        columns: usize,
        room: u64,
        mut write: impl FnMut(&mut dyn Sink),
    ) -> Result<(), Unsent> {
        let mut body = |to: &mut dyn Sink| {
            packstream::structure(to, RECORD, 1);
            packstream::list(to, columns);
            write(to);
        };
        self.stage.clear();
        let mut stage = Stage {
            kept: &mut self.stage,
            size: 0,
            room,
        };
        body(&mut stage);
        let size = stage.size;
        if framed(size) > room {
            return Err(Unsent::TooLarge);
        }
        if size <= STAGE {
            self.chunks.put(&self.stage);
        } else {
            body(&mut self.chunks);
        }
        self.chunks.end();
        self.alive().map_err(|Gone| Unsent::Gone)
    }

    /// Send the rows so far without waiting for more.
    pub fn flush(&mut self) -> Result<(), Gone> {
        self.chunks.flush();
        self.alive()
    }

    fn alive(&self) -> Result<(), Gone> {
        if self.gone.load(Ordering::Relaxed) {
            Err(Gone)
        } else {
            Ok(())
        }
    }

    /// The bytes handed on so far.
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// The bytes of the rows so far, handed on or not.
    pub fn encoded(&self) -> u64 {
        self.sent() + self.chunks.held() as u64
    }
}

/// The server behind a listener. A method that can take long watches the cancellation and
/// the deadline of its call, and does not block the thread it is polled on.
pub trait Backend: Send + Sync + Sized + 'static {
    /// What the TLS layer knows of a client certificate.
    type Certificate: Send + Sync + 'static;
    /// A user who has logged on, with the credentials to check it again.
    type Login: Send + Sync + 'static;
    /// A pinned snapshot with the view of its user.
    type Transaction: Send + Sync + 'static;
    /// An open result, which is paused between two calls of [`Backend::fetch`].
    type Cursor: Send + 'static;
    type Account: Account + 'static;

    /// An account of the memory that a connection takes for its input.
    fn account(&self) -> Self::Account;

    /// Check the host and the origin of a request that opens a WebSocket.
    fn upgrade(&self, headers: &HeaderMap) -> Result<(), StatusCode>;

    fn logon(
        &self,
        peer: &Peer<Self::Certificate>,
        credentials: Credentials,
    ) -> impl Future<Output = Result<Self::Login, Failure>> + Send;

    /// Check a login again before a request. `open` says that a transaction or a result
    /// is open, which does not outlive a change of the user's grants.
    fn check(
        &self,
        peer: &Peer<Self::Certificate>,
        login: &mut Self::Login,
        open: bool,
    ) -> impl Future<Output = Result<(), Failure>> + Send;

    /// Count a `RUN` that the connection answers itself against the rate limit of its
    /// user. [`Backend::run`] counts its own query.
    fn admit(
        &self,
        peer: &Peer<Self::Certificate>,
        login: &Self::Login,
    ) -> impl Future<Output = Result<(), Failure>> + Send;

    fn begin(
        &self,
        call: Call<'_, Self>,
        extra: &Extra,
    ) -> impl Future<Output = Result<Begun<Self::Transaction>, Failure>> + Send;

    /// The bookmark of the commit that a transaction read.
    fn commit(&self, transaction: &Self::Transaction) -> Option<String>;

    fn run(
        &self,
        call: Call<'_, Self>,
        query: Query<'_, Self::Transaction>,
    ) -> impl Future<Output = Result<Opened<Self::Cursor>, Failure>> + Send;

    /// Take rows of a result. The cursor comes back while rows are left.
    fn fetch(
        &self,
        cursor: Self::Cursor,
        fetch: Fetch,
    ) -> impl Future<Output = Result<(Option<Self::Cursor>, Fetched), Failure>> + Send;

    /// Release what results and a transaction hold.
    fn release(
        &self,
        cursors: Vec<Self::Cursor>,
        transaction: Option<Self::Transaction>,
    ) -> impl Future<Output = ()> + Send;

    /// Resolve the database of a `ROUTE` and check the form of its bookmarks.
    fn route(
        &self,
        login: &Self::Login,
        database: Option<&str>,
        bookmarks: &[Arc<str>],
    ) -> Result<Arc<str>, Failure>;

    /// The datasets that the user can read.
    fn databases(&self, login: &Self::Login) -> Vec<Database>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row that fits exactly is sent, and one byte less refuses it before any of it is
    /// sent. The sizes are around the ends of a chunk and of the stage.
    #[test]
    fn a_row_is_measured_with_its_framing() {
        for size in [
            0, 10, 65_526, 65_529, 65_530, 65_531, 65_536, 70_000, 200_000,
        ] {
            let text = "x".repeat(size);
            let write = |to: &mut dyn Sink| packstream::string(to, &text);
            let mut body = Vec::new();
            packstream::structure(&mut body, RECORD, 1);
            packstream::list(&mut body, 1);
            write(&mut body);
            let exact = framed(body.len() as u64);
            let (to, mut pieces) = mpsc::channel(8);
            let mut rows = Rows::new(to);
            assert_eq!(rows.row(1, exact - 1, write), Err(Unsent::TooLarge));
            assert_eq!(rows.encoded(), 0, "{size}");
            assert_eq!(rows.row(1, exact, write), Ok(()));
            assert_eq!(rows.encoded(), exact, "{size}");
            rows.flush().unwrap();
            assert_eq!(rows.sent(), exact);
            drop(rows);
            let mut got = 0;
            while let Some(p) = pieces.blocking_recv() {
                got += p.bytes.len() as u64;
            }
            assert_eq!(got, exact);
        }
    }

    /// A writer that asks the sink stops soon after the room is used up.
    #[test]
    fn a_full_sink_ends_the_measurement() {
        let (to, _pieces) = mpsc::channel(8);
        let mut rows = Rows::new(to);
        let mut written = 0u64;
        let endless = |to: &mut dyn Sink| {
            while !to.full() {
                packstream::integer(to, 1);
                written += 1;
            }
        };
        assert_eq!(rows.row(1, 1 << 20, endless), Err(Unsent::TooLarge));
        assert!(written <= (1 << 20) + 1);
        assert_eq!(rows.encoded(), 0);
    }

    #[test]
    fn a_row_for_nobody_is_gone() {
        let (to, pieces) = mpsc::channel(8);
        drop(pieces);
        let mut rows = Rows::new(to);
        let sent = rows.row(1, u64::MAX, |to| packstream::integer(to, 1));
        assert!(sent.is_ok() && rows.flush() == Err(Gone));
        let sent = rows.row(1, u64::MAX, |to| packstream::integer(to, 1));
        assert_eq!(sent, Err(Unsent::Gone));
    }
}
