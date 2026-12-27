//! Whole connections against a backend that a test controls.

use super::*;
use crate::discovery::Database;
use crate::listener::Transport;
use crate::message::Mode;
use crate::message::{Credentials, GOODBYE, RECORD, RESET, message};
use crate::packstream::{Structure, decode_message, integer};
use crate::status::{Note, Notice};
use std::sync::atomic::{AtomicBool, AtomicI64};
use tokio::io::DuplexStream;
use tokio::sync::{Notify, Semaphore};
use tungstenite::http::{HeaderMap, StatusCode};

/// A server whose queries are single words.
#[derive(Default)]
struct Fake {
    /// signals that a blocking query runs
    running: Notify,
    /// the cursors and the transactions that are open
    cursors: Arc<AtomicI64>,
    transactions: AtomicI64,
    /// the grants of the user have changed
    changed: AtomicBool,
    produced: Arc<AtomicU64>,
    /// the bytes that all accounts hold
    input: Arc<AtomicU64>,
    /// the most that they can hold, or 0 for much
    most: Arc<AtomicU64>,
}

struct Held(Arc<AtomicI64>);

impl Held {
    fn new(n: &Arc<AtomicI64>) -> Held {
        n.fetch_add(1, Ordering::SeqCst);
        Held(n.clone())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Cursor {
    left: u64,
    /// block instead of the first row
    block: bool,
    wide: bool,
    plan: bool,
    cancel: Cancel,
    _held: Held,
}

struct Metered {
    held: u64,
    total: Arc<AtomicU64>,
    most: Arc<AtomicU64>,
}

impl Account for Metered {
    fn resize(&mut self, bytes: u64) -> bool {
        let others = self.total.load(Ordering::SeqCst) - self.held;
        if bytes > self.held && others + bytes > self.limit() {
            return false;
        }
        self.total.fetch_add(bytes, Ordering::SeqCst);
        self.total.fetch_sub(self.held, Ordering::SeqCst);
        self.held = bytes;
        true
    }

    fn held(&self) -> u64 {
        self.held
    }

    fn limit(&self) -> u64 {
        match self.most.load(Ordering::SeqCst) {
            0 => 1 << 30,
            most => most,
        }
    }
}

impl Drop for Metered {
    fn drop(&mut self) {
        self.resize(0);
    }
}

impl Backend for Fake {
    type Certificate = ();
    type Login = bool;
    type Transaction = Arc<str>;
    type Cursor = Cursor;
    type Account = Metered;

    fn account(&self) -> Metered {
        Metered {
            held: 0,
            total: self.input.clone(),
            most: self.most.clone(),
        }
    }

    fn upgrade(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        if headers.contains_key("origin") {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }

    async fn logon(&self, _: &Peer<()>, credentials: Credentials) -> Result<bool, Failure> {
        match credentials {
            Credentials::None => Ok(false),
            Credentials::Basic { password, .. } if &*password == "right" => Ok(true),
            Credentials::Basic { password, .. } if &*password == "never" => {
                std::future::pending().await
            }
            _ => Err(Failure::new(Status::Unauthorized, "wrong")),
        }
    }

    async fn check(&self, _: &Peer<()>, _: &mut bool, open: bool) -> Result<(), Failure> {
        if open && self.changed.load(Ordering::SeqCst) {
            return Err(Failure::new(Status::AuthorizationExpired, "changed"));
        }
        Ok(())
    }

    async fn admit(&self, _: &Peer<()>, _: &bool) -> Result<(), Failure> {
        Ok(())
    }

    async fn begin(&self, _: Call<'_, Fake>, extra: &Extra) -> Result<Begun<Arc<str>>, Failure> {
        let mut name = extra.database.as_deref();
        if name == Some("slow") {
            // a backend that does not look at the deadline
            tokio::time::sleep(Duration::from_millis(300)).await;
            name = None;
        }
        let database = self.route(&false, name, &[])?;
        self.transactions.fetch_add(1, Ordering::SeqCst);
        Ok(Begun {
            transaction: database.clone(),
            database,
        })
    }

    fn commit(&self, t: &Arc<str>) -> Option<String> {
        Some(format!("mark:{t}"))
    }

    async fn run(
        &self,
        call: Call<'_, Fake>,
        q: Query<'_, Arc<str>>,
    ) -> Result<Opened<Cursor>, Failure> {
        let (word, n) = q.text.split_once(' ').unwrap_or((&*q.text, "0"));
        if word == "wait" {
            self.running.notify_one();
            call.cancel.cancelled().await;
            return Err(Failure::new(Status::Terminated, "cancelled"));
        }
        if word == "write" {
            let status = if q.mode() == Mode::Read {
                Status::AccessMode
            } else {
                Status::Unsupported
            };
            return Err(Failure::new(status, "no writes"));
        }
        if !["rows", "wide", "block", "plan"].contains(&word) {
            return Err(Failure::new(Status::Syntax, "not a query"));
        }
        Ok(Opened {
            cursor: Cursor {
                left: n.parse().unwrap(),
                block: word == "block",
                wide: word == "wide",
                plan: word == "plan",
                cancel: call.cancel.clone(),
                _held: Held::new(&self.cursors),
            },
            fields: vec!["n".into()],
            database: match q.transaction {
                Some(t) => t.clone(),
                None => self.route(&false, q.extra.database.as_deref(), &[])?,
            },
            bookmark: Some("mark:auto".into()),
        })
    }

    async fn fetch(
        &self,
        mut c: Cursor,
        mut f: Fetch,
    ) -> Result<(Option<Cursor>, Fetched), Failure> {
        if c.block {
            self.running.notify_one();
            c.cancel.cancelled().await;
        }
        let produced = self.produced.clone();
        let work = tokio::task::spawn_blocking(move || {
            let mut rows = 0;
            if f.rows_out.is_none() && f.rows.is_none() {
                let end = End {
                    notes: vec![],
                    plan: None,
                    complete: c.left == 0,
                };
                return Ok((
                    None,
                    Fetched {
                        rows,
                        end: Some(end),
                    },
                ));
            }
            while c.left > 0 && f.rows.is_none_or(|n| rows < n) {
                if c.cancel.is_cancelled() {
                    return Err(Failure::new(Status::Terminated, "cancelled"));
                }
                if let Some(out) = &mut f.rows_out {
                    let n = c.left as i64;
                    let sent = out.row(1, u64::MAX, |to| {
                        if c.wide {
                            for part in 0..64 {
                                if part == 0 {
                                    crate::packstream::list(to, 64);
                                }
                                crate::packstream::string(to, &"x".repeat(8 << 10));
                            }
                        } else {
                            integer(to, n);
                        }
                    });
                    if sent.is_err() || out.flush().is_err() {
                        return Err(Failure::new(Status::Terminated, "gone"));
                    }
                }
                produced.fetch_add(1, Ordering::SeqCst);
                c.left -= 1;
                rows += 1;
            }
            if c.cancel.is_cancelled() {
                return Err(Failure::new(Status::Terminated, "cancelled"));
            }
            if c.left > 0 {
                return Ok((Some(c), Fetched { rows, end: None }));
            }
            // the server's registry of queries does the same
            c.cancel.flag().store(true, Ordering::SeqCst);
            let end = End {
                notes: vec![Note {
                    notice: Notice::UnknownLabel,
                    message: "Nope".into(),
                    position: None,
                }],
                plan: c.plan.then(|| ("plan", entries([]))),
                complete: !c.plan,
            };
            Ok((
                None,
                Fetched {
                    rows,
                    end: Some(end),
                },
            ))
        });
        work.await.unwrap()
    }

    async fn release(&self, cursors: Vec<Cursor>, t: Option<Arc<str>>) {
        drop(cursors);
        if t.is_some() {
            self.transactions.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn route(&self, _: &bool, db: Option<&str>, _: &[Arc<str>]) -> Result<Arc<str>, Failure> {
        match db {
            None | Some("t") => Ok("t".into()),
            Some(d) => Err(Failure::new(Status::DatabaseNotFound, d)),
        }
    }

    fn databases(&self, _: &bool) -> Vec<Database> {
        vec![Database {
            name: "t".into(),
            online: true,
            message: String::new(),
            default: true,
            replica: false,
        }]
    }
}

fn config() -> Config {
    Config {
        max_connections: 8,
        idle_timeout: Duration::from_secs(3600),
        transaction_idle_timeout: Duration::from_secs(60),
        timeout: None,
        max_timeout: None,
        write_timeout: Some(Duration::from_secs(20)),
        max_message: 1 << 20,
        shutdown_grace: Duration::from_secs(5),
        advertised_address: None,
        version: "1.2.3".into(),
    }
}

struct Client {
    io: DuplexStream,
    fake: Arc<Fake>,
    stats: Arc<Stats>,
    phase: watch::Sender<Phase>,
    version: Version,
}

fn text(s: &str) -> Value {
    Value::string(s)
}

fn map(list: &[(&str, Value)]) -> Value {
    Value::Dictionary(
        list.iter()
            .map(|(k, v)| (Arc::from(*k), v.clone()))
            .collect(),
    )
}

fn request(kind: Kind, fields: Vec<Value>) -> Vec<u8> {
    message(&Structure {
        tag: kind.tag(),
        fields,
    })
}

fn run(query: &str) -> Vec<u8> {
    run_with(query, &[])
}

fn run_with(query: &str, extra: &[(&str, Value)]) -> Vec<u8> {
    request(Kind::Run, vec![text(query), map(&[]), map(extra)])
}

fn pull(n: i64) -> Vec<u8> {
    request(Kind::Pull, vec![map(&[("n", Value::Integer(n))])])
}

fn discard(n: i64) -> Vec<u8> {
    request(Kind::Discard, vec![map(&[("n", Value::Integer(n))])])
}

fn begin(extra: &[(&str, Value)]) -> Vec<u8> {
    request(Kind::Begin, vec![map(extra)])
}

fn simple(kind: Kind) -> Vec<u8> {
    request(kind, vec![])
}

fn hello() -> Vec<u8> {
    request(
        Kind::Hello,
        vec![map(&[
            ("user_agent", text("test/1")),
            ("bolt_agent", map(&[("product", text("test/1"))])),
        ])],
    )
}

fn logon(password: &str) -> Vec<u8> {
    request(
        Kind::Logon,
        vec![map(&[
            ("scheme", text("basic")),
            ("principal", text("u")),
            ("credentials", text(password)),
        ])],
    )
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Dictionary(d) => d.iter().find(|(k, _)| **k == *key).map(|(_, v)| v),
        _ => None,
    }
}

/// An answer, shortened to what the tests compare.
#[derive(Clone, Debug, PartialEq)]
enum Answer {
    Success(Value),
    Record(Value),
    Failure(String),
    Ignored,
}

impl Answer {
    fn entry(&self, key: &str) -> Option<&Value> {
        match self {
            Answer::Success(v) => get(v, key),
            a => panic!("{a:?}"),
        }
    }
}

const EMPTY: Answer = Answer::Success(Value::Dictionary(vec![]));

fn failure(s: Status) -> Answer {
    Answer::Failure(s.code().to_string())
}

impl Client {
    fn raw(config: Config) -> Client {
        Client::with(config, 1 << 16)
    }

    fn with(config: Config, buffer: usize) -> Client {
        let (io, server) = tokio::io::duplex(buffer);
        let fake = Arc::new(Fake::default());
        let stats = Arc::new(Stats::default());
        let (phase, at) = watch::channel(Phase::Open);
        let slots = Arc::new(Semaphore::new(1));
        let address: SocketAddr = "127.0.0.1:7687".parse().unwrap();
        let peer = Peer {
            remote: address,
            local: address,
            certificate: None,
        };
        let admitted = Admitted {
            accepted: Instant::now(),
            anonymous: slots.try_acquire_owned().unwrap(),
            phase: at,
        };
        tokio::spawn(serve(
            server,
            peer,
            fake.clone(),
            Arc::new(config),
            stats.clone(),
            admitted,
        ));
        Client {
            io,
            fake,
            stats,
            phase,
            version: Version::V5_8,
        }
    }

    async fn negotiated(config: Config, version: Version) -> Client {
        let mut c = Client::raw(config);
        c.negotiate(version).await;
        c
    }

    async fn negotiate(&mut self, version: Version) {
        self.send(&handshake::MAGIC).await;
        let mut proposals = version.bytes().to_vec();
        proposals.resize(16, 0);
        self.send(&proposals).await;
        assert_eq!(self.bytes(4).await, version.bytes());
        self.version = version;
    }

    async fn ready(config: Config, version: Version) -> Client {
        let mut c = Client::negotiated(config, version).await;
        c.send(&[hello(), logon("right")].concat()).await;
        c.success().await;
        c.success().await;
        c
    }

    async fn send(&mut self, bytes: &[u8]) {
        self.io.write_all(bytes).await.unwrap();
    }

    async fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut out = vec![0; n];
        self.io.read_exact(&mut out).await.unwrap();
        out
    }

    /// The next message, or `None` at the end of the connection.
    async fn next(&mut self) -> Option<Answer> {
        let mut body = Vec::new();
        loop {
            let mut size = [0; 2];
            if self.io.read_exact(&mut size).await.is_err() {
                assert!(body.is_empty(), "the stream ended within a message");
                return None;
            }
            let size = u16::from_be_bytes(size);
            if size == 0 {
                if body.is_empty() {
                    continue;
                }
                break;
            }
            body.extend(self.bytes(size.into()).await);
        }
        let s = decode_message(&body, &mut |_| true).unwrap();
        let first = s.fields.into_iter().next();
        Some(match s.tag {
            0x70 => Answer::Success(first.unwrap()),
            0x7E => Answer::Ignored,
            0x7F => {
                let v = first.unwrap();
                let code = get(&v, "code").or(get(&v, "neo4j_code"));
                match code {
                    Some(Value::String(s)) => Answer::Failure(s.to_string()),
                    other => panic!("{other:?}"),
                }
            }
            RECORD => match first.unwrap() {
                Value::List(mut l) => Answer::Record(l.remove(0)),
                v => panic!("{v:?}"),
            },
            tag => panic!("{tag:X}"),
        })
    }

    async fn answer(&mut self) -> Answer {
        self.next().await.expect("the connection ended")
    }

    async fn success(&mut self) -> Answer {
        let a = self.answer().await;
        assert!(matches!(a, Answer::Success(_)), "{a:?}");
        a
    }

    async fn expect(&mut self, want: &[Answer]) {
        for (i, w) in want.iter().enumerate() {
            assert_eq!(self.answer().await, *w, "answer {i}");
        }
    }

    /// Wait until the server has forgotten the connection.
    async fn gone(self) {
        drop(self.io);
        ended(&self.stats).await;
    }

    fn released(&self) -> bool {
        self.fake.cursors.load(Ordering::SeqCst) == 0
            && self.fake.transactions.load(Ordering::SeqCst) == 0
    }
}

/// Wait until no connection is open.
async fn ended(stats: &Stats) {
    timeout(Duration::from_secs(5), async {
        while stats.connections.load(Ordering::Relaxed) > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn reset() -> Vec<u8> {
    let m = simple(Kind::Reset);
    assert_eq!(m[2..4], RESET);
    m
}

fn number(n: i64) -> Answer {
    Answer::Record(Value::Integer(n))
}

fn codes(a: &Answer) -> Vec<String> {
    let Some(Value::List(l)) = a.entry("statuses") else {
        panic!("{a:?}")
    };
    l.iter()
        .map(|s| match get(s, "gql_status") {
            Some(Value::String(s)) => s.to_string(),
            v => panic!("{v:?}"),
        })
        .collect()
}

#[tokio::test]
async fn a_session_of_each_version() {
    for version in Version::ALL {
        let mut c = Client::negotiated(config(), version).await;
        c.send(&hello()).await;
        let h = c.success().await;
        assert_eq!(
            h.entry("server"),
            Some(&text("Neo4j/5.26.0 compatible Sparkles/1.2.3"))
        );
        assert_eq!(h.entry("connection_id"), Some(&text("bolt-1")));
        c.send(&logon("right")).await;
        let l = c.success().await;
        let new = version == Version::V5_8;
        assert_eq!(l.entry("advertised_address").is_some(), new);
        c.send(&[run("rows 3"), pull(2)].concat()).await;
        let r = c.success().await;
        assert_eq!(r.entry("fields"), Some(&Value::List(vec![text("n")])));
        assert_eq!(r.entry("db").is_some(), new);
        assert_eq!(r.entry("qid"), None);
        c.expect(&[number(3), number(2)]).await;
        let more = c.success().await;
        assert_eq!(
            more,
            Answer::Success(map(&[("has_more", Value::Boolean(true))]))
        );
        c.send(&pull(2)).await;
        c.expect(&[number(1)]).await;
        let end = c.success().await;
        assert_eq!(end.entry("has_more"), None);
        assert_eq!(end.entry("db"), Some(&text("t")));
        assert_eq!(end.entry("type"), Some(&text("r")));
        assert_eq!(end.entry("bookmark"), Some(&text("mark:auto")));
        assert_eq!(
            end.entry("notifications").is_some(),
            version == Version::V5_4
        );
        if version > Version::V5_4 {
            assert_eq!(codes(&end), ["01N50", "00000"]);
        }
        assert!(c.released());
        c.send(&simple(Kind::Goodbye)).await;
        assert_eq!(c.next().await, None);
        assert!(c.stats.messages().any(|m| m == ("PULL", 2)));
        c.gone().await;
    }
}

#[tokio::test]
async fn versions_are_negotiated() {
    let of = |first: [u8; 4]| async move {
        let mut c = Client::raw(config());
        c.send(&handshake::MAGIC).await;
        c.send(&first).await;
        c.send(&[0; 12]).await;
        let mut out = Vec::new();
        let end = timeout(Duration::from_millis(50), c.io.read_to_end(&mut out)).await;
        (out, end.is_ok())
    };
    assert_eq!(of([0, 8, 8, 5]).await, (vec![0, 0, 8, 5], false));
    assert_eq!(of([0, 3, 7, 5]).await, (vec![0, 0, 6, 5], false));
    assert_eq!(of([0, 0, 5, 5]).await, (vec![0; 4], true));
    // the manifest
    let mut c = Client::raw(config());
    c.send(&handshake::MAGIC).await;
    c.send(&handshake::MANIFEST).await;
    c.send(&[0; 12]).await;
    let offer = c.bytes(18).await;
    assert_eq!(offer[..5], [0, 0, 1, 0xFF, 3]);
    c.send(&[0, 0, 6, 5, 0x80, 0]).await;
    c.send(&hello()).await;
    c.version = Version::V5_6;
    let h = c.success().await;
    assert_eq!(h.entry("protocol_version"), Some(&text("5.6")));
    // other protocols end at once
    let mut c = Client::raw(config());
    c.send(&[0x16, 3, 1, 0]).await;
    assert_eq!(c.next().await, None);
    assert_eq!(c.stats.handshakes_failed.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn protocol_limits_manifest_selection_and_capabilities() {
    for (version, mask) in [
        ([0, 0, 7, 5], &[0][..]),
        (Version::V5_8.bytes(), &[1]),
        (Version::V5_8.bytes(), &[0x80; 10]),
    ] {
        let mut c = Client::raw(config());
        c.send(&handshake::MAGIC).await;
        c.send(&handshake::MANIFEST).await;
        c.send(&[0; 12]).await;
        let offer = handshake::manifest();
        assert_eq!(c.bytes(offer.len()).await, offer);
        c.send(&[&version[..], mask].concat()).await;
        // The handshake must fail on the last byte, without waiting for another.
        assert_eq!(
            timeout(Duration::from_secs(1), c.next()).await.unwrap(),
            None
        );
        assert_eq!(c.stats.handshakes_failed.load(Ordering::Relaxed), 1);
        assert_eq!(c.stats.handshakes.load(Ordering::Relaxed), 0);
        c.gone().await;
    }
}

#[tokio::test(start_paused = true)]
async fn protocol_limits_eof_in_a_chunk_releases_the_transaction() {
    for partial in [&[0][..], &[0, 2, 0xB0], &[0, 2, 0xB0, 0x0F, 0]] {
        let mut c = Client::ready(config(), Version::V5_8).await;
        c.send(&begin(&[])).await;
        c.success().await;
        assert!(!c.released());
        c.send(partial).await;
        c.io.shutdown().await.unwrap();
        assert_eq!(c.next().await, None);
        ended(&c.stats).await;
        assert!(c.released());
        assert_eq!(c.fake.input.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn a_logon_must_succeed() {
    let mut c = Client::negotiated(config(), Version::V5_8).await;
    c.send(&[hello(), logon("wrong"), run("rows 1")].concat())
        .await;
    c.success().await;
    c.expect(&[failure(Status::Unauthorized)]).await;
    assert_eq!(c.next().await, None);
    assert_eq!(c.stats.logon_failures.load(Ordering::Relaxed), 1);
    // another user on the same connection
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(
        &[
            simple(Kind::Logoff),
            logon("right"),
            run("rows 1"),
            pull(-1),
        ]
        .concat(),
    )
    .await;
    c.expect(&[EMPTY]).await;
    c.success().await;
    c.success().await;
    c.expect(&[number(1)]).await;
    c.success().await;
}

/// B14, before the first row.
#[tokio::test]
async fn a_reset_interrupts_a_query() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&run("block 1")).await;
    c.success().await;
    c.send(&[pull(-1), run("rows 1"), pull(-1)].concat()).await;
    c.fake.running.notified().await;
    c.send(&reset()).await;
    c.expect(&[Answer::Ignored, Answer::Ignored, Answer::Ignored, EMPTY])
        .await;
    assert!(c.released());
    c.send(&[run("rows 1"), pull(-1)].concat()).await;
    c.success().await;
    c.expect(&[number(1)]).await;
    c.success().await;
    // a RUN that does not end by itself
    c.send(&run("wait")).await;
    c.fake.running.notified().await;
    c.send(&reset()).await;
    c.expect(&[Answer::Ignored, EMPTY]).await;
}

/// B14, after some rows.
#[tokio::test]
async fn a_reset_interrupts_a_stream() {
    for query in ["rows 100000000", "wide 100000"] {
        let mut c = Client::ready(config(), Version::V5_8).await;
        c.send(&[run(query), pull(-1)].concat()).await;
        c.success().await;
        for _ in 0..2 {
            assert!(matches!(c.answer().await, Answer::Record(_)));
        }
        c.send(&reset()).await;
        loop {
            match c.answer().await {
                Answer::Record(_) => {}
                a => break assert_eq!(a, Answer::Ignored),
            }
        }
        c.expect(&[EMPTY]).await;
        assert!(c.released());
        // nothing runs, so only the RESET is answered
        c.send(&[run("rows 4"), pull(2)].concat()).await;
        c.success().await;
        c.expect(&[number(4), number(3)]).await;
        c.success().await;
        c.send(&reset()).await;
        c.expect(&[EMPTY]).await;
        assert!(c.released());
    }
}

#[tokio::test]
async fn a_failure_stops_the_batch() {
    let mut c = Client::ready(config(), Version::V5_6).await;
    c.send(
        &[
            run("nonsense"),
            pull(-1),
            run("rows 1"),
            reset(),
            run("rows 0"),
        ]
        .concat(),
    )
    .await;
    // the RESET may come before the RUN fails, which then is interrupted
    let first = c.answer().await;
    assert!(first == failure(Status::Syntax) || first == Answer::Ignored);
    c.expect(&[Answer::Ignored, Answer::Ignored, EMPTY]).await;
    c.success().await;
    // a message that the state does not accept ends the connection
    c.send(&run("rows 1")).await;
    c.expect(&[failure(Status::InvalidState)]).await;
    assert_eq!(c.next().await, None);
    assert!(c.released());
}

#[tokio::test]
async fn a_transaction_has_several_results() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&begin(&[])).await;
    assert_eq!(c.success().await.entry("db"), Some(&text("t")));
    c.send(&[run("rows 2"), run("rows 9")].concat()).await;
    assert_eq!(c.success().await.entry("qid"), Some(&Value::Integer(0)));
    assert_eq!(c.success().await.entry("qid"), Some(&Value::Integer(1)));
    let first = map(&[("n", Value::Integer(-1)), ("qid", Value::Integer(0))]);
    c.send(&request(Kind::Pull, vec![first])).await;
    c.expect(&[number(2), number(1)]).await;
    assert_eq!(c.success().await.entry("bookmark"), None);
    c.send(&discard(-1)).await;
    assert_eq!(codes(&c.success().await), ["00001"]);
    assert_eq!(c.fake.produced.load(Ordering::SeqCst), 2);
    c.send(&simple(Kind::Commit)).await;
    assert_eq!(c.success().await.entry("bookmark"), Some(&text("mark:t")));
    assert!(c.released());
    // a failure ends the transaction without waiting for the RESET
    c.send(&[begin(&[("mode", text("r"))]), run("rows 2"), run("write")].concat())
        .await;
    c.success().await;
    c.success().await;
    c.expect(&[failure(Status::AccessMode)]).await;
    assert!(c.released());
    c.send(&[simple(Kind::Commit), reset(), run("write")].concat())
        .await;
    c.expect(&[Answer::Ignored, EMPTY, failure(Status::Unsupported)])
        .await;
}

#[tokio::test]
async fn outcomes_are_told_apart() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    for (query, take, want) in [
        ("rows 1", pull(-1), &["01N50", "00000"][..]),
        ("rows 0", pull(-1), &["02000", "01N50"]),
        ("plan", pull(-1), &["01N50", "00001"]),
        ("rows 5", discard(-1), &["00001"]),
        ("rows 5", discard(5), &["01N50", "00000"]),
        ("SHOW DATABASES", pull(-1), &["00000"]),
        ("SHOW DATABASE x", pull(-1), &["02000"]),
    ] {
        c.send(&[run(query), take].concat()).await;
        c.success().await;
        let end = loop {
            match c.answer().await {
                Answer::Record(_) => {}
                a => break a,
            }
        };
        assert_eq!(codes(&end), want, "{query}");
        assert_eq!(end.entry("plan").is_some(), query == "plan");
    }
    // a filter does not remove the outcome
    let off = [("notifications_minimum_severity", text("OFF"))];
    c.send(&[run_with("rows 0", &off), pull(-1)].concat()).await;
    c.success().await;
    assert_eq!(codes(&c.success().await), ["02000"]);
}

#[tokio::test]
async fn a_deadline_ends_a_paused_result() {
    let short = [("tx_timeout", Value::Integer(100))];
    let mut c = Client::ready(config(), Version::V5_8).await;
    for (open, next) in [
        (vec![run_with("rows 5", &short), pull(1)], pull(1)),
        (
            vec![begin(&short), run("rows 5"), pull(1)],
            simple(Kind::Commit),
        ),
    ] {
        c.send(&open.concat()).await;
        for _ in 0..open.len() + 1 {
            c.answer().await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(c.released());
        c.send(&[next.clone(), next, reset()].concat()).await;
        let first = c.answer().await;
        // the RESET may be read first
        assert!(first == failure(Status::TimedOutByClient) || first == Answer::Ignored);
        c.expect(&[Answer::Ignored, EMPTY]).await;
        // a RESET alone clears the failure
        c.send(&[run_with("rows 5", &short), pull(1)].concat())
            .await;
        for _ in 0..3 {
            c.answer().await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.send(&reset()).await;
        c.expect(&[EMPTY]).await;
    }
    // the cap gives the code of the server
    let mut c = Client::ready(
        Config {
            max_timeout: Some(Duration::from_millis(100)),
            ..config()
        },
        Version::V5_8,
    )
    .await;
    for ms in [0, 3_600_000] {
        c.send(&begin(&[("tx_timeout", Value::Integer(ms))])).await;
        c.success().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.send(&run("rows 1")).await;
        c.expect(&[failure(Status::TimedOut)]).await;
        c.send(&reset()).await;
        c.expect(&[EMPTY]).await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_idle_transaction_ends_before_the_connection() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&begin(&[])).await;
    c.success().await;
    tokio::time::sleep(Duration::from_secs(62)).await;
    assert!(c.released());
    c.send(&run("rows 1")).await;
    c.expect(&[failure(Status::Terminated)]).await;
    c.send(&reset()).await;
    c.expect(&[EMPTY]).await;
    let since = Instant::now();
    assert_eq!(c.next().await, None);
    assert_eq!(since.elapsed().as_secs(), 3600);
}

#[tokio::test(start_paused = true)]
async fn a_connection_without_a_user_ends() {
    let since = Instant::now();
    let mut silent = Client::raw(config());
    assert_eq!(silent.next().await, None);
    let mut slow = Client::negotiated(config(), Version::V5_8).await;
    let hello = hello();
    for b in &hello[..20] {
        slow.send(&[*b]).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(slow.next().await, None);
    assert_eq!(since.elapsed().as_secs(), 60);
    // the same after a LOGOFF
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&simple(Kind::Logoff)).await;
    c.success().await;
    let since = Instant::now();
    assert_eq!(c.next().await, None);
    assert_eq!(since.elapsed().as_secs(), 30);
}

#[tokio::test(start_paused = true)]
async fn a_quiet_query_keeps_the_connection_alive() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&run("wait")).await;
    let since = Instant::now();
    assert_eq!(c.bytes(4).await, [0; 4]);
    assert!((60..=63).contains(&since.elapsed().as_secs()));
    c.send(&reset()).await;
    c.expect(&[Answer::Ignored, EMPTY]).await;
}

#[tokio::test(start_paused = true)]
async fn hostile_input_ends_the_connection() {
    let chunk = |size: u16| [size.to_be_bytes().to_vec(), vec![0; size.into()]].concat();
    for (bytes, code) in [
        // a list of 2^32 - 1 items
        (
            message_of(&[0xB1, 0x01, 0xD6, 0xFF, 0xFF, 0xFF, 0xFF]),
            Status::InvalidFormat,
        ),
        (
            message_of(&[&[0xB1, 0x01][..], &[0x91; 65], &[0x90]].concat()),
            Status::InvalidFormat,
        ),
        // more than 64 KiB before the LOGON
        (
            [chunk(0x8000), chunk(0x8000), chunk(1)].concat(),
            Status::InvalidFormat,
        ),
        (message_of(b"no structure"), Status::InvalidFormat),
        // a chunk that never ends
        (vec![0, 9, 0xB1], Status::InvalidFormat),
        (vec![0; 200], Status::InvalidRequest),
    ] {
        let mut c = Client::negotiated(config(), Version::V5_8).await;
        c.send(&[hello(), logon("right")].concat()).await;
        let early = bytes.len() > 0xFFFF;
        if early {
            c = Client::negotiated(config(), Version::V5_8).await;
        } else {
            c.success().await;
            c.success().await;
        }
        c.send(&bytes).await;
        assert_eq!(c.answer().await, failure(code), "{:?}", &bytes[..3]);
        assert_eq!(c.next().await, None);
    }
    // too many requests at once
    let mut c = Client::with(config(), 1 << 20);
    c.negotiate(Version::V5_8).await;
    c.send(&[hello(), logon("right")].concat()).await;
    c.success().await;
    c.success().await;
    c.send(&run("wait")).await;
    c.fake.running.notified().await;
    let many = pull(1).repeat(1100);
    c.send(&many).await;
    c.expect(&[failure(Status::Terminated), failure(Status::InvalidRequest)])
        .await;
    assert_eq!(c.next().await, None);
}

fn message_of(body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u16).to_be_bytes().to_vec();
    out.extend(body);
    out.extend([0, 0]);
    out
}

/// A client that reads nothing holds the query back, and then loses the connection.
#[tokio::test]
async fn a_client_that_does_not_read_is_cut_off() {
    let mut c = Client::with(
        Config {
            write_timeout: Some(Duration::from_millis(200)),
            ..config()
        },
        4096,
    );
    c.negotiate(Version::V5_8).await;
    c.send(&[hello(), logon("right")].concat()).await;
    c.success().await;
    c.success().await;
    c.send(&[run("wide 1000"), pull(-1)].concat()).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(c.released());
    assert_eq!(c.stats.connections.load(Ordering::Relaxed), 0);
    assert!(c.fake.produced.load(Ordering::SeqCst) < 3);
}

/// The end of the grace closes a connection whose write waits for the client, although no
/// limit is on the write.
#[tokio::test]
async fn a_forced_stop_ends_a_blocked_write() {
    let unlimited = Config {
        write_timeout: None,
        ..config()
    };
    let mut c = Client::with(unlimited, 4096);
    c.negotiate(Version::V5_8).await;
    c.send(&[hello(), logon("right")].concat()).await;
    c.success().await;
    c.success().await;
    c.send(&[begin(&[]), run("wide 1000"), pull(-1)].concat())
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.phase.send_replace(Phase::Draining);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!c.released());
    c.phase.send_replace(Phase::Stopped);
    ended(&c.stats).await;
    assert!(c.released());
    assert!(c.fake.produced.load(Ordering::SeqCst) < 4);
}

/// The same holds for a logon that waits for an identity provider.
#[tokio::test]
async fn a_forced_stop_ends_a_logon() {
    let mut c = Client::negotiated(config(), Version::V5_8).await;
    c.send(&[hello(), logon("never")].concat()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(c.stats.connections.load(Ordering::Relaxed), 1);
    c.phase.send_replace(Phase::Stopped);
    ended(&c.stats).await;
}

/// What a request leaves behind stays charged as long as it exists.
#[tokio::test]
async fn open_work_keeps_its_input_charged() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    let input = c.fake.input.clone();
    let now = || input.load(Ordering::SeqCst);
    // the credentials
    let login = now();
    assert!(login > 0);
    let long = map(&[("text", text(&"x".repeat(10_000)))]);
    let query = request(Kind::Run, vec![text("rows 2"), long, map(&[])]);
    c.send(&[begin(&[]), query.clone(), query].concat()).await;
    for _ in 0..3 {
        c.success().await;
    }
    assert!(now() >= login + 20_000);
    c.send(&pull(-1)).await;
    c.expect(&[number(2), number(1)]).await;
    c.success().await;
    assert!((login + 10_000..login + 20_000).contains(&now()));
    c.send(&reset()).await;
    c.expect(&[EMPTY]).await;
    assert_eq!(now(), login);
    c.send(&simple(Kind::Logoff)).await;
    c.expect(&[EMPTY]).await;
    assert_eq!(now(), 0);
}

/// A client can send a message again when others held the memory for it, and not when the
/// message needs more than there is.
#[tokio::test]
async fn a_message_that_never_fits_is_not_transient() {
    let long = map(&[("text", text(&"x".repeat(40_000)))]);
    let query = request(Kind::Run, vec![text("rows 1"), long, map(&[])]);
    // the message and its values take a little more than 80,000 bytes
    for (most, others, want) in [
        (30_000, 0, Some(Status::InvalidFormat)),
        (60_000, 0, Some(Status::OutOfMemory)),
        (100_000, 30_000, Some(Status::MemoryPool)),
        (100_000, 0, None),
    ] {
        let mut c = Client::negotiated(config(), Version::V5_8).await;
        c.fake.most.store(most, Ordering::SeqCst);
        c.send(&[hello(), logon("right")].concat()).await;
        c.success().await;
        c.success().await;
        c.fake.input.fetch_add(others, Ordering::SeqCst);
        c.send(&query).await;
        match want {
            None => {
                c.success().await;
            }
            Some(status) => {
                assert_eq!(c.answer().await, failure(status), "{most} {others}");
                assert_eq!(c.next().await, None);
            }
        }
    }
}

/// A transaction that opens too late is released and not reported as open.
#[tokio::test]
async fn a_deadline_covers_the_start_of_a_transaction() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    let slow = |ms| begin(&[("db", text("slow")), ("tx_timeout", Value::Integer(ms))]);
    c.send(&slow(100)).await;
    c.expect(&[failure(Status::TimedOutByClient)]).await;
    assert!(c.released());
    c.send(&[reset(), slow(60_000), simple(Kind::Rollback)].concat())
        .await;
    c.expect(&[EMPTY]).await;
    c.success().await;
    c.expect(&[EMPTY]).await;
}

#[tokio::test]
async fn a_disconnect_cancels() {
    for goodbye in [true, false] {
        let mut c = Client::ready(config(), Version::V5_8).await;
        c.send(&[begin(&[]), run("block 1"), pull(-1)].concat())
            .await;
        c.success().await;
        c.success().await;
        c.fake.running.notified().await;
        if goodbye {
            assert_eq!(simple(Kind::Goodbye)[2..4], GOODBYE);
            c.send(&simple(Kind::Goodbye)).await;
        } else {
            c.io.shutdown().await.unwrap();
        }
        while c.next().await.is_some() {}
        assert!(c.released());
    }
}

#[tokio::test]
async fn changed_grants_end_what_is_open() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&[run("rows 5"), pull(1)].concat()).await;
    for _ in 0..3 {
        c.answer().await;
    }
    c.fake.changed.store(true, Ordering::SeqCst);
    c.send(&pull(1)).await;
    c.expect(&[failure(Status::AuthorizationExpired)]).await;
    assert!(c.released());
    c.send(&[reset(), run("rows 1")].concat()).await;
    c.expect(&[EMPTY]).await;
    c.success().await;
    // a COMMIT after the last row is checked too
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&[begin(&[]), run("rows 1"), pull(-1)].concat())
        .await;
    c.success().await;
    c.success().await;
    c.expect(&[number(1)]).await;
    c.success().await;
    c.fake.changed.store(true, Ordering::SeqCst);
    c.send(&simple(Kind::Commit)).await;
    c.expect(&[failure(Status::AuthorizationExpired)]).await;
    assert!(c.released());
}

#[tokio::test]
async fn routing_and_databases() {
    let mut c = Client::ready(config(), Version::V5_8).await;
    let context = map(&[("address", text("db.example.org:7687"))]);
    let route = |db: &str| {
        request(
            Kind::Route,
            vec![
                context.clone(),
                Value::List(vec![]),
                map(&[("db", text(db))]),
            ],
        )
    };
    c.send(&route("t")).await;
    let a = c.success().await;
    let rt = a.entry("rt").unwrap();
    assert_eq!(get(rt, "ttl"), Some(&Value::Integer(300)));
    let Some(Value::List(servers)) = get(rt, "servers") else {
        panic!()
    };
    let here = Value::List(vec![text("db.example.org:7687")]);
    assert_eq!(servers.len(), 3);
    assert!(servers.iter().all(|s| get(s, "addresses") == Some(&here)));
    c.send(&[route("nope"), reset()].concat()).await;
    let first = c.answer().await;
    assert!(first == failure(Status::DatabaseNotFound) || first == Answer::Ignored);
    c.expect(&[EMPTY]).await;
    c.send(&run_with("rows 1", &[("imp_user", text("root"))]))
        .await;
    c.expect(&[failure(Status::Forbidden)]).await;
}

#[tokio::test]
async fn a_shutdown_waits_for_open_work() {
    let mut idle = Client::ready(config(), Version::V5_8).await;
    idle.phase.send_replace(Phase::Draining);
    assert_eq!(idle.next().await, None);
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&[run("rows 2"), pull(1)].concat()).await;
    for _ in 0..3 {
        c.answer().await;
    }
    c.phase.send_replace(Phase::Draining);
    tokio::time::sleep(Duration::from_millis(50)).await;
    c.send(&pull(1)).await;
    c.expect(&[number(1)]).await;
    c.success().await;
    assert_eq!(c.next().await, None);
    let mut c = Client::ready(config(), Version::V5_8).await;
    c.send(&run("wait")).await;
    c.fake.running.notified().await;
    c.phase.send_replace(Phase::Stopped);
    while c.next().await.is_some() {}
    c.gone().await;
}

fn frame(payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() < 126);
    let mut out = vec![0x82, 0x80 | payload.len() as u8, 0, 0, 0, 0];
    out.extend(payload);
    out
}

#[tokio::test]
async fn a_websocket_carries_the_same_bytes() {
    let upgrade = |more: &str| {
        format!(
            "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{more}\r\n"
        )
    };
    let head = |c: Client| async move {
        let mut c = c;
        let mut out = Vec::new();
        while !out.ends_with(b"\r\n\r\n") {
            out.extend(c.bytes(1).await);
        }
        (c, String::from_utf8(out).unwrap())
    };
    let mut c = Client::raw(config());
    c.send(upgrade("Origin: http://evil\r\n").as_bytes()).await;
    let (mut c, answer) = head(c).await;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    assert_eq!(c.next().await, None);
    let mut c = Client::raw(config());
    c.send(&b"GET ".repeat(2500)).await;
    assert_eq!(c.next().await, None);

    let mut c = Client::raw(config());
    c.send(upgrade("").as_bytes()).await;
    let (mut c, answer) = head(c).await;
    assert!(answer.starts_with("HTTP/1.1 101"), "{answer}");
    let mut start = handshake::MAGIC.to_vec();
    start.extend([0, 0, 8, 5]);
    start.extend([0; 12]);
    // a frame boundary means nothing
    for part in start.chunks(7) {
        c.send(&frame(part)).await;
    }
    assert_eq!(c.bytes(6).await, [0x82, 4, 0, 0, 8, 5]);
    for part in [hello(), logon("right")].concat().chunks(50) {
        c.send(&frame(part)).await;
    }
    let size = c.bytes(2).await;
    assert_eq!(size[0], 0x82);
    // a ping is answered, and a text frame ends the connection
    let mut all = Vec::new();
    c.send(&[0x89, 0x81, 0, 0, 0, 0, b'p']).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    c.send(&[0x81, 0x81, 0, 0, 0, 0, b'x']).await;
    c.io.read_to_end(&mut all).await.unwrap();
    assert!(all.windows(3).any(|w| w == [0x8A, 1, b'p']));
    assert!(all.ends_with(&[0x88, 0]));
}

struct Plain;

impl Transport for Plain {
    type Certificate = ();
    type Stream = tokio::net::TcpStream;

    async fn open(
        &self,
        socket: tokio::net::TcpStream,
        _: SocketAddr,
    ) -> io::Result<(tokio::net::TcpStream, Option<()>)> {
        Ok((socket, None))
    }
}

/// A quarter of the connections may be without a user.
#[tokio::test]
async fn the_listener_has_slots() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stats = Arc::new(Stats::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(crate::listener::serve(
        listener,
        Plain,
        Arc::new(Fake::default()),
        config(),
        stats.clone(),
        async move {
            let _ = stopped.await;
        },
    ));
    let mut open = Vec::new();
    for _ in 0..2 {
        let mut s = tokio::net::TcpStream::connect(address).await.unwrap();
        s.write_all(&[&handshake::MAGIC[..], &[0, 0, 8, 5], &[0; 12]].concat())
            .await
            .unwrap();
        let mut v = [0; 4];
        s.read_exact(&mut v).await.unwrap();
        open.push(s);
    }
    let mut third = tokio::net::TcpStream::connect(address).await.unwrap();
    assert!(matches!(third.read(&mut [0; 4]).await, Ok(0) | Err(_)));
    assert_eq!(stats.refused.load(Ordering::Relaxed), 1);
    // a user frees the share
    let s = &mut open[0];
    s.write_all(&[hello(), logon("right")].concat())
        .await
        .unwrap();
    let mut some = vec![0; 1024];
    while !some.ends_with(b"127.0.0.1:") {
        let n = s.read(&mut some).await.unwrap();
        if some[..n].windows(18).any(|w| w == b"advertised_address") {
            break;
        }
    }
    let mut fourth = tokio::net::TcpStream::connect(address).await.unwrap();
    fourth
        .write_all(&[&handshake::MAGIC[..], &[0, 0, 8, 5], &[0; 12]].concat())
        .await
        .unwrap();
    fourth.read_exact(&mut [0; 4]).await.unwrap();
    stop.send(()).unwrap();
    timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}
