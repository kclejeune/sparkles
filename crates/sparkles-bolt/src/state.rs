//! The states of a connection (spec F29 §4), without I/O.
//!
//! [`Machine::accept`] decides what a message does in the current state. The driver
//! performs the action and reports its end with [`Machine::done`] or
//! [`Machine::failed`], which moves the connection to its next state.

use crate::handshake::Version;
use crate::message::{Kind, Request};
use crate::packstream::{DecodeError, decode_message, measure_message};
use crate::status::{Failure, Status};
use std::collections::BTreeSet;

/// The most results that a transaction has open at once.
pub const MAX_RESULTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Negotiation,
    Authentication,
    Ready,
    Streaming,
    TxReady,
    TxStreaming,
    Failed,
    /// the connection is over
    Defunct,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Negotiation => "NEGOTIATION",
            State::Authentication => "AUTHENTICATION",
            State::Ready => "READY",
            State::Streaming => "STREAMING",
            State::TxReady => "TX_READY",
            State::TxStreaming => "TX_STREAMING",
            State::Failed => "FAILED",
            State::Defunct => "DEFUNCT",
        }
    }

    fn accepts(self, kind: Kind) -> bool {
        match self {
            State::Negotiation => kind == Kind::Hello,
            State::Authentication => kind == Kind::Logon,
            State::Ready => matches!(
                kind,
                Kind::Run
                    | Kind::Begin
                    | Kind::Route
                    | Kind::Telemetry
                    | Kind::Reset
                    | Kind::Logoff
            ),
            State::Streaming => matches!(kind, Kind::Pull | Kind::Discard | Kind::Reset),
            State::TxReady => matches!(
                kind,
                Kind::Run | Kind::Commit | Kind::Rollback | Kind::Reset
            ),
            State::TxStreaming => {
                matches!(kind, Kind::Run | Kind::Pull | Kind::Discard | Kind::Reset)
            }
            State::Failed => kind == Kind::Reset,
            State::Defunct => false,
        }
    }

    /// Whether a user has logged on.
    pub fn authenticated(self) -> bool {
        !matches!(
            self,
            State::Negotiation | State::Authentication | State::Defunct
        )
    }
}

/// What a message asks the driver to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// answer `IGNORED`
    Ignore,
    /// answer `FAILURE`, and end the connection when it says so. An open transaction and
    /// its results end at once.
    Refuse { failure: Failure, close: bool },
    /// perform the request and report how it ended. A `PULL` or `DISCARD` comes with the
    /// number of its result.
    Perform { request: Request, result: i64 },
    /// close the connection without an answer
    Close,
}

/// How a request that succeeded changes the state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Done {
    /// a request without a result
    Plain,
    /// a `RUN`, whose result is open
    Opened,
    /// a `PULL` or `DISCARD` with rows left
    Paused,
    /// a `PULL` or `DISCARD` that closed its result
    Finished,
}

/// The state of one connection.
#[derive(Debug)]
pub struct Machine {
    version: Version,
    state: State,
    /// the open results of the transaction, or the one of an auto-commit query
    open: BTreeSet<i64>,
    /// the number of the next result
    next: i64,
    /// the request in hand
    current: Option<(Kind, i64)>,
    /// a failure that waits for the next request
    pending: Option<Failure>,
}

impl Machine {
    pub fn new(version: Version) -> Machine {
        Machine {
            version,
            state: State::Negotiation,
            open: BTreeSet::new(),
            next: 0,
            current: None,
            pending: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn version(&self) -> Version {
        self.version
    }

    /// The number of results that are open.
    pub fn results(&self) -> usize {
        self.open.len()
    }

    /// Decide what a message does. `charge` admits the memory of its decoded values, of
    /// which the server can never hold more than `most` bytes.
    pub fn accept(
        &mut self,
        message: &[u8],
        most: u64,
        charge: &mut dyn FnMut(usize) -> bool,
    ) -> Step {
        let mut needed = 0u64;
        let decoded = decode_message(message, &mut |n| {
            needed = needed.saturating_add(n as u64);
            needed <= most && charge(n)
        });
        let decoded = match decoded {
            Ok(s) => s,
            Err(DecodeError::Memory) => {
                // the refused value may not be the last one, so the whole message decides
                // whether a client can send it again
                let mut needed = 0u64;
                let alone = measure_message(message, &mut |n| {
                    needed = needed.saturating_add(n as u64);
                    needed <= most
                });
                let failure = match alone {
                    Ok(()) => Failure::new(
                        Status::MemoryPool,
                        "the server has no memory for this message now",
                    ),
                    Err(DecodeError::Memory) => Failure::new(
                        Status::OutOfMemory,
                        "the message needs more memory than the server has for the input of clients",
                    ),
                    Err(e) => Failure::new(Status::InvalidFormat, e.to_string()),
                };
                return self.refuse(failure, true);
            }
            Err(e) => {
                return self.refuse(Failure::new(Status::InvalidFormat, e.to_string()), true);
            }
        };
        let Some(kind) = Kind::of(decoded.tag) else {
            return self.refuse(
                Failure::new(
                    Status::InvalidFormat,
                    format!("{:02X} is not the tag of a request", decoded.tag),
                ),
                true,
            );
        };
        if self.state == State::Defunct || kind == Kind::Goodbye {
            self.end();
            return Step::Close;
        }
        if kind == Kind::Reset {
            self.pending = None;
        } else if let Some(failure) = self.pending.take() {
            return self.refuse(failure, false);
        }
        if self.state == State::Failed && kind != Kind::Reset {
            return Step::Ignore;
        }
        if !self.state.accepts(kind) {
            return self.refuse(
                Failure::new(
                    Status::InvalidState,
                    format!(
                        "{} cannot be handled in the {} state",
                        kind.name(),
                        self.state.name()
                    ),
                ),
                true,
            );
        }
        let request = match Request::parse(kind, decoded.fields, self.version) {
            Ok(r) => r,
            Err(r) => {
                // a connection that cannot log on ends
                let close = r.close || matches!(kind, Kind::Hello | Kind::Logon);
                return self.refuse(r.failure, close);
            }
        };
        let mut result = -1;
        match &request {
            Request::Run(_) => {
                if self.open.len() >= MAX_RESULTS {
                    return self.refuse(
                        Failure::new(
                            Status::TooManyResults,
                            format!("a transaction can have at most {MAX_RESULTS} open results"),
                        ),
                        false,
                    );
                }
                result = self.next;
            }
            Request::Pull(f) | Request::Discard(f) => {
                // without a number, the most recent result is meant
                let wanted = f.result.unwrap_or(self.next - 1);
                if !self.open.contains(&wanted) {
                    return self.refuse(
                        Failure::new(
                            Status::InvalidRequest,
                            format!("there is no open result with the qid {wanted}"),
                        ),
                        false,
                    );
                }
                result = wanted;
            }
            _ => {}
        }
        self.current = Some((kind, result));
        Step::Perform { request, result }
    }

    fn refuse(&mut self, failure: Failure, close: bool) -> Step {
        if close {
            self.end();
        } else {
            self.fail();
        }
        Step::Refuse { failure, close }
    }

    fn end(&mut self) {
        self.fail();
        self.state = State::Defunct;
    }

    fn fail(&mut self) {
        self.state = State::Failed;
        self.open.clear();
        self.current = None;
        self.pending = None;
    }

    /// The request in hand succeeded.
    pub fn done(&mut self, done: Done) {
        let Some((kind, result)) = self.current.take() else {
            return;
        };
        let explicit = matches!(self.state, State::TxReady | State::TxStreaming);
        self.state = match kind {
            Kind::Hello | Kind::Logoff => State::Authentication,
            Kind::Logon | Kind::Reset | Kind::Commit | Kind::Rollback => {
                self.open.clear();
                self.next = 0;
                State::Ready
            }
            Kind::Begin => {
                self.next = 0;
                State::TxReady
            }
            Kind::Run => {
                self.open.insert(result);
                self.next = result + 1;
                if explicit {
                    State::TxStreaming
                } else {
                    State::Streaming
                }
            }
            Kind::Pull | Kind::Discard => {
                if done == Done::Finished {
                    self.open.remove(&result);
                }
                match (self.open.is_empty(), explicit) {
                    (false, _) => self.state,
                    (true, true) => State::TxReady,
                    (true, false) => {
                        self.next = 0;
                        State::Ready
                    }
                }
            }
            Kind::Route | Kind::Telemetry | Kind::Goodbye => self.state,
        };
    }

    /// The request in hand failed or was interrupted. Whether the connection is over,
    /// which it is after a failed `HELLO` or `LOGON`.
    pub fn failed(&mut self) -> bool {
        let over = matches!(self.current, Some((Kind::Hello | Kind::Logon, _)));
        if over {
            self.end();
        } else {
            self.fail();
        }
        over
    }

    /// End the open transaction or result between two requests. The next request that is
    /// not a `RESET` or a `GOODBYE` gets the failure.
    pub fn expire(&mut self, failure: Failure) {
        self.open.clear();
        self.pending = Some(failure);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packstream::{Structure, Value};
    use crate::status::entries;

    /// A valid message of each type.
    fn message(kind: Kind) -> Vec<u8> {
        let text = |s: &str| Value::string(s);
        let fields = match kind {
            Kind::Hello => vec![entries([
                ("user_agent", text("test/1")),
                ("bolt_agent", entries([("product", text("test/1"))])),
            ])],
            Kind::Logon => vec![entries([("scheme", text("none"))])],
            Kind::Telemetry => vec![Value::Integer(1)],
            Kind::Run => vec![text("RETURN 1"), entries([]), entries([])],
            Kind::Pull | Kind::Discard => vec![entries([("n", Value::Integer(-1))])],
            Kind::Begin => vec![entries([])],
            Kind::Route => vec![entries([]), Value::List(vec![]), Value::Null],
            _ => vec![],
        };
        raw(kind.tag(), fields)
    }

    fn raw(tag: u8, fields: Vec<Value>) -> Vec<u8> {
        let mut out = Vec::new();
        Value::Structure(Structure { tag, fields }).encode(&mut out);
        out
    }

    fn accept(m: &mut Machine, message: &[u8]) -> Step {
        m.accept(message, u64::MAX, &mut |_| true)
    }

    /// Perform a request that must be accepted.
    fn perform(m: &mut Machine, kind: Kind, done: Done) -> i64 {
        match accept(m, &message(kind)) {
            Step::Perform { request, result } => {
                assert_eq!(request.kind(), kind);
                m.done(done);
                result
            }
            step => panic!("{kind:?}: {step:?}"),
        }
    }

    fn natural(kind: Kind) -> Done {
        match kind {
            Kind::Run => Done::Opened,
            Kind::Pull | Kind::Discard => Done::Finished,
            _ => Done::Plain,
        }
    }

    /// A machine in a state.
    fn at(state: State) -> Machine {
        let mut m = Machine::new(Version::V5_8);
        let path: &[Kind] = match state {
            State::Negotiation => &[],
            State::Authentication => &[Kind::Hello],
            State::Ready | State::Failed | State::Defunct => &[Kind::Hello, Kind::Logon],
            State::Streaming => &[Kind::Hello, Kind::Logon, Kind::Run],
            State::TxReady => &[Kind::Hello, Kind::Logon, Kind::Begin],
            State::TxStreaming => &[Kind::Hello, Kind::Logon, Kind::Begin, Kind::Run],
        };
        for k in path {
            perform(&mut m, *k, natural(*k));
        }
        match state {
            State::Failed => {
                accept(&mut m, &message(Kind::Run));
                assert!(!m.failed());
            }
            State::Defunct => assert_eq!(accept(&mut m, &message(Kind::Goodbye)), Step::Close),
            _ => {}
        }
        assert_eq!(m.state(), state);
        m
    }

    const STATES: [State; 8] = [
        State::Negotiation,
        State::Authentication,
        State::Ready,
        State::Streaming,
        State::TxReady,
        State::TxStreaming,
        State::Failed,
        State::Defunct,
    ];

    /// The table of spec F29 §4.1: the next state of each request that a state accepts.
    fn next(state: State, kind: Kind) -> Option<State> {
        use Kind as K;
        use State as S;
        Some(match (state, kind) {
            (S::Negotiation, K::Hello) => S::Authentication,
            (S::Authentication, K::Logon) => S::Ready,
            (S::Ready, K::Run) => S::Streaming,
            (S::Ready, K::Begin) => S::TxReady,
            (S::Ready, K::Route | K::Telemetry) => S::Ready,
            (S::Ready, K::Logoff) => S::Authentication,
            (S::Streaming, K::Pull | K::Discard) => S::Ready,
            (S::TxReady | S::TxStreaming, K::Run) => S::TxStreaming,
            (S::TxReady, K::Commit | K::Rollback) => S::Ready,
            (S::TxStreaming, K::Pull | K::Discard) => S::TxReady,
            (S::Ready | S::Streaming | S::TxReady | S::TxStreaming | S::Failed, K::Reset) => {
                S::Ready
            }
            _ => return None,
        })
    }

    #[test]
    fn every_request_in_every_state() {
        for state in STATES {
            for kind in Kind::ALL {
                let mut m = at(state);
                let step = accept(&mut m, &message(kind));
                let place = format!("{kind:?} in {state:?}");
                if kind == Kind::Goodbye || state == State::Defunct {
                    assert_eq!(step, Step::Close, "{place}");
                    assert_eq!(m.state(), State::Defunct, "{place}");
                } else if let Some(want) = next(state, kind) {
                    assert!(matches!(step, Step::Perform { .. }), "{place}: {step:?}");
                    m.done(natural(kind));
                    assert_eq!(m.state(), want, "{place}");
                } else if state == State::Failed {
                    assert_eq!(step, Step::Ignore, "{place}");
                    assert_eq!(m.state(), State::Failed, "{place}");
                } else {
                    let Step::Refuse { failure, close } = step else {
                        panic!("{place}: {step:?}")
                    };
                    assert_eq!(failure.status, Status::InvalidState, "{place}");
                    assert!(close, "{place}");
                    assert_eq!(m.state(), State::Defunct, "{place}");
                }
            }
        }
    }

    /// A request that fails moves an authenticated connection to `FAILED` and ends one
    /// that is not.
    #[test]
    fn every_accepted_request_can_fail() {
        for state in STATES {
            for kind in Kind::ALL {
                if next(state, kind).is_none() || kind == Kind::Reset {
                    continue;
                }
                let mut m = at(state);
                accept(&mut m, &message(kind));
                let over = m.failed();
                assert_eq!(over, matches!(kind, Kind::Hello | Kind::Logon));
                let want = if over { State::Defunct } else { State::Failed };
                assert_eq!(m.state(), want, "{kind:?} in {state:?}");
                assert_eq!(m.results(), 0);
                if !over {
                    for k in [Kind::Pull, Kind::Commit, Kind::Hello, Kind::Run] {
                        assert_eq!(accept(&mut m, &message(k)), Step::Ignore);
                    }
                    perform(&mut m, Kind::Reset, Done::Plain);
                    assert_eq!(m.state(), State::Ready);
                }
            }
        }
    }

    #[test]
    fn a_transaction_has_several_results() {
        let mut m = at(State::TxReady);
        for want in 0..MAX_RESULTS as i64 {
            assert_eq!(perform(&mut m, Kind::Run, Done::Opened), want);
        }
        let pull = |qid: i64| {
            raw(
                Kind::Pull.tag(),
                vec![entries([
                    ("n", Value::Integer(1)),
                    ("qid", Value::Integer(qid)),
                ])],
            )
        };
        // a result with rows left stays open, and the last one is the default
        assert!(matches!(
            accept(&mut m, &pull(3)),
            Step::Perform { result: 3, .. }
        ));
        m.done(Done::Paused);
        assert_eq!(perform(&mut m, Kind::Pull, Done::Finished), 15);
        assert_eq!(m.state(), State::TxStreaming);
        perform(&mut m, Kind::Run, Done::Opened);
        assert_eq!(m.results(), MAX_RESULTS);
        // one more than the limit fails the transaction without ending the connection
        let Step::Refuse { failure, close } = accept(&mut m, &message(Kind::Run)) else {
            panic!()
        };
        assert_eq!((failure.status, close), (Status::TooManyResults, false));
        assert_eq!((m.state(), m.results()), (State::Failed, 0));
        // a result that is closed or never was
        let mut m = at(State::TxStreaming);
        perform(&mut m, Kind::Run, Done::Opened);
        accept(&mut m, &pull(0));
        m.done(Done::Finished);
        let Step::Refuse { close: false, .. } = accept(&mut m, &pull(0)) else {
            panic!()
        };
        assert_eq!(m.state(), State::Failed);
    }

    /// The acceptance example B20: a failure that happened between two requests.
    #[test]
    fn an_expired_result_fails_the_next_request() {
        let timeout = || Failure::new(Status::TimedOutByClient, "late");
        for (state, kind) in [
            (State::Streaming, Kind::Pull),
            (State::TxStreaming, Kind::Discard),
            (State::TxReady, Kind::Commit),
            (State::TxReady, Kind::Run),
        ] {
            let mut m = at(state);
            m.expire(timeout());
            assert_eq!(
                accept(&mut m, &message(kind)),
                Step::Refuse {
                    failure: timeout(),
                    close: false
                }
            );
            assert_eq!(accept(&mut m, &message(kind)), Step::Ignore);
            perform(&mut m, Kind::Reset, Done::Plain);
            perform(&mut m, Kind::Run, Done::Opened);
        }
        // a RESET clears it
        let mut m = at(State::TxStreaming);
        m.expire(timeout());
        perform(&mut m, Kind::Reset, Done::Plain);
        perform(&mut m, Kind::Run, Done::Opened);
        assert_eq!(m.state(), State::Streaming);
    }

    #[test]
    fn a_malformed_message_ends_the_connection() {
        for bytes in [
            &[][..],
            &[0xC0],
            &[0xB0, 0x0E],
            &[0xB1, 0x3F, 0xC4],
            &[0xB0, 0x3F],
            &[0xB1, 0x3F, 0xA0],
            &[0xB0, 0x0F, 0x00],
        ] {
            let mut m = at(State::Streaming);
            let Step::Refuse { close: true, .. } = accept(&mut m, bytes) else {
                panic!("{bytes:?}")
            };
            assert_eq!(accept(&mut m, &message(Kind::Reset)), Step::Close);
        }
        // also when the connection has failed
        let mut m = at(State::Failed);
        assert!(matches!(
            accept(&mut m, &[0xB1, 0x10, 0xDF]),
            Step::Refuse { close: true, .. }
        ));
    }

    /// Memory that others hold now can come back, and more than there is cannot.
    #[test]
    fn a_message_that_never_fits_is_told_apart() {
        let run = message(Kind::Run);
        let mut size = 0;
        let step = at(State::Ready).accept(&run, u64::MAX, &mut |n| {
            size += n as u64;
            true
        });
        assert!(matches!(step, Step::Perform { .. }) && size > 0);
        let step = at(State::Ready).accept(&run, size, &mut |_| true);
        assert!(matches!(step, Step::Perform { .. }), "{step:?}");
        for (most, free, status) in [
            (size, false, Status::MemoryPool),
            (size - 1, true, Status::OutOfMemory),
            (size - 1, false, Status::OutOfMemory),
            (0, false, Status::OutOfMemory),
        ] {
            let mut m = at(State::Ready);
            let step = m.accept(&run, most, &mut |_| free);
            let Step::Refuse { failure, close } = step else {
                panic!("{step:?}")
            };
            assert_eq!((failure.status, close), (status, true));
            assert_eq!(m.state(), State::Defunct);
        }
        // a malformed message fails again as well
        let cut = &run[..run.len() - 1];
        let step = at(State::Ready).accept(cut, size, &mut |_| false);
        let Step::Refuse { failure, .. } = step else {
            panic!("{step:?}")
        };
        assert_eq!(failure.status, Status::InvalidFormat);
        assert_eq!(Status::OutOfMemory.classification(), "CLIENT_ERROR");
        assert_eq!(Status::MemoryPool.classification(), "TRANSIENT_ERROR");
    }

    proptest::proptest! {
        /// Any order of any messages leaves a machine that still answers.
        #[test]
        fn no_sequence_panics(
            steps in proptest::collection::vec((0usize..13, 0u8..5), 0..60)
        ) {
            let mut m = Machine::new(Version::V5_6);
            for (kind, end) in steps {
                if let Step::Perform { .. } = accept(&mut m, &message(Kind::ALL[kind])) {
                    match end {
                        0 => { m.failed(); }
                        1 => m.done(Done::Paused),
                        2 => m.done(Done::Finished),
                        3 => {
                            m.done(natural(Kind::ALL[kind]));
                            if m.results() > 0 {
                                m.expire(Failure::new(Status::TimedOut, ""));
                            }
                        }
                        _ => m.done(natural(Kind::ALL[kind])),
                    }
                }
                proptest::prop_assert!(m.results() <= MAX_RESULTS);
            }
        }
    }
}
