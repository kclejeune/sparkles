//! The requests of a client and the responses to them (spec F29 §2.4 and §4).

use crate::frame::chunked;
use crate::handshake::Version;
use crate::packstream::{self, Structure, Value};
use crate::status::{Failure, Filter, Minimum, Severity, Status};
use std::sync::Arc;

/// The most bookmarks of one request, and the most bytes of one.
pub const MAX_BOOKMARKS: usize = 100;
pub const MAX_BOOKMARK: usize = 512;

/// The most bytes of an address that a client names.
pub const MAX_ADDRESS: usize = 261;

/// The most bytes of `tx_metadata` that are kept.
pub const MAX_METADATA: usize = 2048;

/// The most bytes of an agent string that are kept.
const MAX_AGENT: usize = 256;

/// The body of a `RESET` and of a `GOODBYE`, which have no fields.
pub const RESET: [u8; 2] = [0xB0, 0x0F];
pub const GOODBYE: [u8; 2] = [0xB0, 0x02];

/// The type of a request, which its tag names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Hello,
    Logon,
    Logoff,
    Telemetry,
    Goodbye,
    Reset,
    Run,
    Discard,
    Pull,
    Begin,
    Commit,
    Rollback,
    Route,
}

impl Kind {
    pub const ALL: [Kind; 13] = [
        Kind::Hello,
        Kind::Logon,
        Kind::Logoff,
        Kind::Telemetry,
        Kind::Goodbye,
        Kind::Reset,
        Kind::Run,
        Kind::Discard,
        Kind::Pull,
        Kind::Begin,
        Kind::Commit,
        Kind::Rollback,
        Kind::Route,
    ];

    pub fn of(tag: u8) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.tag() == tag)
    }

    pub fn tag(self) -> u8 {
        match self {
            Kind::Hello => 0x01,
            Kind::Goodbye => 0x02,
            Kind::Reset => 0x0F,
            Kind::Run => 0x10,
            Kind::Begin => 0x11,
            Kind::Commit => 0x12,
            Kind::Rollback => 0x13,
            Kind::Discard => 0x2F,
            Kind::Pull => 0x3F,
            Kind::Telemetry => 0x54,
            Kind::Route => 0x66,
            Kind::Logon => 0x6A,
            Kind::Logoff => 0x6B,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Hello => "HELLO",
            Kind::Logon => "LOGON",
            Kind::Logoff => "LOGOFF",
            Kind::Telemetry => "TELEMETRY",
            Kind::Goodbye => "GOODBYE",
            Kind::Reset => "RESET",
            Kind::Run => "RUN",
            Kind::Discard => "DISCARD",
            Kind::Pull => "PULL",
            Kind::Begin => "BEGIN",
            Kind::Commit => "COMMIT",
            Kind::Rollback => "ROLLBACK",
            Kind::Route => "ROUTE",
        }
    }

    fn fields(self) -> usize {
        match self {
            Kind::Logoff | Kind::Goodbye | Kind::Reset | Kind::Commit | Kind::Rollback => 0,
            Kind::Hello
            | Kind::Logon
            | Kind::Telemetry
            | Kind::Discard
            | Kind::Pull
            | Kind::Begin => 1,
            Kind::Run | Kind::Route => 3,
        }
    }
}

/// What a client says about itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Hello {
    pub user_agent: String,
    pub bolt_agent: String,
    /// the address in the routing context, which the client connected to
    pub address: Option<String>,
    pub filter: Filter,
}

/// The credentials of a `LOGON`. No formatting shows them.
#[derive(Clone, PartialEq)]
pub enum Credentials {
    None,
    Basic {
        principal: Arc<str>,
        password: Arc<str>,
    },
    Bearer {
        token: Arc<str>,
    },
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Credentials::None => "None",
            Credentials::Basic { .. } => "Basic",
            Credentials::Bearer { .. } => "Bearer",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Read,
    #[default]
    Write,
}

/// The options of a transaction, or of a query that is a transaction of its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extra {
    /// the database that the client named
    pub database: Option<Arc<str>>,
    pub bookmarks: Vec<Arc<str>>,
    /// in milliseconds
    pub timeout: Option<u64>,
    pub metadata: Option<String>,
    pub mode: Mode,
    pub impersonate: bool,
    /// the changes to the filter of the connection
    pub minimum: Option<Minimum>,
    pub disabled: Option<std::collections::BTreeSet<String>>,
}

impl Extra {
    /// The filter of the connection with the changes of this request.
    pub fn filter(&self, base: &Filter) -> Filter {
        Filter {
            minimum: self.minimum.or(base.minimum),
            disabled: self
                .disabled
                .clone()
                .unwrap_or_else(|| base.disabled.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub query: Arc<str>,
    pub parameters: Vec<(Arc<str>, Value)>,
    pub extra: Extra,
}

/// The rows that a `PULL` or `DISCARD` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fetch {
    /// `None` for all that are left
    pub rows: Option<u64>,
    /// `None` for the most recent result
    pub result: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub address: Option<String>,
    pub bookmarks: Vec<Arc<str>>,
    pub database: Option<Arc<str>>,
    pub impersonate: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Hello(Hello),
    Logon(Credentials),
    Logoff,
    Telemetry,
    Goodbye,
    Reset,
    Run(Run),
    Discard(Fetch),
    Pull(Fetch),
    Begin(Extra),
    Commit,
    Rollback,
    Route(Route),
}

/// A request whose content is refused.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub failure: Failure,
    /// whether it is a protocol error, which ends the connection
    pub close: bool,
}

fn protocol(message: impl Into<String>) -> Refused {
    Refused {
        failure: Failure::new(Status::InvalidRequest, message),
        close: true,
    }
}

fn refused(status: Status, message: impl Into<String>) -> Refused {
    Refused {
        failure: Failure::new(status, message),
        close: false,
    }
}

/// The entries of a dictionary of options, taken by name. Entries that nobody takes are
/// ignored, since a newer client may send more.
struct Options {
    of: Kind,
    entries: Vec<(Arc<str>, Value)>,
}

impl Options {
    fn new(of: Kind, v: Value) -> Result<Options, Refused> {
        match v {
            Value::Dictionary(entries) => Ok(Options { of, entries }),
            v => Err(protocol(format!(
                "{} needs a Dictionary, not {}",
                of.name(),
                v.kind()
            ))),
        }
    }

    /// The value of an entry, `None` for null too.
    fn take(&mut self, key: &str) -> Option<Value> {
        let at = self.entries.iter().position(|(k, _)| **k == *key)?;
        Some(self.entries.swap_remove(at).1).filter(|v| *v != Value::Null)
    }

    fn wrong(&self, key: &str, wanted: &str, v: &Value) -> Refused {
        protocol(format!(
            "'{key}' of {} must be {wanted}, not {}",
            self.of.name(),
            v.kind()
        ))
    }

    fn text(&mut self, key: &str) -> Result<Option<Arc<str>>, Refused> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(v) => Err(self.wrong(key, "a String", &v)),
        }
    }

    fn integer(&mut self, key: &str) -> Result<Option<i64>, Refused> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::Integer(n)) => Ok(Some(n)),
            Some(v) => Err(self.wrong(key, "an Integer", &v)),
        }
    }

    fn texts(&mut self, key: &str) -> Result<Option<Vec<Arc<str>>>, Refused> {
        match self.take(key) {
            None => Ok(None),
            Some(v) => texts(v)
                .map(Some)
                .ok_or_else(|| protocol(format!("'{key}' must be a List of Strings"))),
        }
    }

    fn minimum(&mut self) -> Result<Option<Minimum>, Refused> {
        Ok(
            match self.text("notifications_minimum_severity")?.as_deref() {
                None => None,
                Some("OFF") => Some(Minimum::Off),
                Some("WARNING") => Some(Minimum::Severity(Severity::Warning)),
                Some("INFORMATION") => Some(Minimum::Severity(Severity::Information)),
                Some(_) => {
                    return Err(protocol(
                        "'notifications_minimum_severity' must be OFF, WARNING or INFORMATION",
                    ));
                }
            },
        )
    }

    fn disabled(
        &mut self,
        version: Version,
    ) -> Result<Option<std::collections::BTreeSet<String>>, Refused> {
        let key = if version < Version::V5_6 {
            "notifications_disabled_categories"
        } else {
            "notifications_disabled_classifications"
        };
        Ok(self
            .texts(key)?
            .map(|l| l.into_iter().map(|s| s.to_string()).collect()))
    }
}

fn texts(v: Value) -> Option<Vec<Arc<str>>> {
    match v {
        Value::List(items) => items
            .into_iter()
            .map(|v| match v {
                Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// The start of a text of a client, without control characters, for a log line.
pub fn shortened(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if out.len() + c.len_utf8() > limit {
            break;
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

fn bookmarks(list: Vec<Arc<str>>) -> Result<Vec<Arc<str>>, Refused> {
    if list.len() > MAX_BOOKMARKS {
        return Err(refused(
            Status::InvalidBookmark,
            format!("a request can have at most {MAX_BOOKMARKS} bookmarks"),
        ));
    }
    if list.iter().any(|b| b.len() > MAX_BOOKMARK) {
        return Err(refused(
            Status::InvalidBookmark,
            format!("a bookmark can have at most {MAX_BOOKMARK} bytes"),
        ));
    }
    Ok(list)
}

/// A host and a port, which a routing table can repeat.
pub fn valid_address(text: &str) -> bool {
    let Some((host, port)) = text.rsplit_once(':') else {
        return false;
    };
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
        }
    };
    text.len() <= MAX_ADDRESS
        && host_ok
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn address(routing: Option<Value>, of: Kind) -> Result<Option<String>, Refused> {
    let Some(v) = routing else { return Ok(None) };
    let found = Options::new(of, v)?.text("address")?;
    Ok(found.filter(|a| valid_address(a)).map(|a| a.to_string()))
}

fn extra(mut o: Options, version: Version) -> Result<Extra, Refused> {
    let mode = match o.text("mode")?.as_deref() {
        None | Some("w") => Mode::Write,
        Some("r") => Mode::Read,
        Some(_) => return Err(protocol("'mode' must be \"r\" or \"w\"")),
    };
    let timeout =
        match o.integer("tx_timeout")? {
            None => None,
            Some(n) => Some(u64::try_from(n).map_err(|_| {
                refused(Status::InvalidRequest, "'tx_timeout' must not be negative")
            })?),
        };
    let metadata = match o.take("tx_metadata") {
        None => None,
        Some(Value::Dictionary(d)) if d.is_empty() => None,
        Some(Value::Dictionary(d)) => {
            let mut text = String::new();
            describe(&Value::Dictionary(d), &mut text);
            Some(shortened(&text, MAX_METADATA))
        }
        Some(v) => return Err(o.wrong("tx_metadata", "a Dictionary", &v)),
    };
    Ok(Extra {
        database: o.text("db")?.filter(|d| !d.is_empty()),
        bookmarks: bookmarks(o.texts("bookmarks")?.unwrap_or_default())?,
        timeout,
        metadata,
        mode,
        impersonate: o.text("imp_user")?.is_some_and(|u| !u.is_empty()),
        minimum: o.minimum()?,
        disabled: o.disabled(version)?,
    })
}

/// Write a value as text, up to a little more than the limit of the metadata.
fn describe(v: &Value, out: &mut String) {
    use std::fmt::Write as _;
    if out.len() > MAX_METADATA {
        return;
    }
    match v {
        Value::Null => out.push_str("null"),
        Value::Boolean(b) => {
            let _ = write!(out, "{b}");
        }
        Value::Integer(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Float(x) => {
            let _ = write!(out, "{x}");
        }
        Value::String(s) => {
            let _ = write!(out, "{:?}", shortened(s, MAX_METADATA));
        }
        Value::Bytes(b) => {
            let _ = write!(out, "{} bytes", b.len());
        }
        Value::Structure(_) => out.push_str("a structure"),
        Value::List(l) => {
            out.push('[');
            for (i, v) in l.iter().enumerate() {
                if out.len() > MAX_METADATA {
                    return;
                }
                if i > 0 {
                    out.push_str(", ");
                }
                describe(v, out);
            }
            out.push(']');
        }
        Value::Dictionary(d) => {
            out.push('{');
            for (i, (k, v)) in d.iter().enumerate() {
                if out.len() > MAX_METADATA {
                    return;
                }
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{:?}: ", shortened(k, MAX_METADATA));
                describe(v, out);
            }
            out.push('}');
        }
    }
}

fn fetch(of: Kind, v: Value) -> Result<Fetch, Refused> {
    let mut o = Options::new(of, v)?;
    let rows = match o.integer("n")? {
        Some(-1) => None,
        Some(n) if n > 0 => Some(n as u64),
        _ => {
            return Err(protocol(format!(
                "'n' of {} must be a positive number or -1",
                of.name()
            )));
        }
    };
    Ok(Fetch {
        rows,
        result: o.integer("qid")?.filter(|n| *n != -1),
    })
}

fn hello(v: Value, version: Version) -> Result<Hello, Refused> {
    let mut o = Options::new(Kind::Hello, v)?;
    let missing = |key: &str| protocol(format!("HELLO needs '{key}'"));
    let user_agent = o.text("user_agent")?.ok_or_else(|| missing("user_agent"))?;
    let agent = o.take("bolt_agent").ok_or_else(|| missing("bolt_agent"))?;
    let product = Options::new(Kind::Hello, agent)?
        .text("product")?
        .ok_or_else(|| missing("bolt_agent.product"))?;
    let routing = o.take("routing");
    Ok(Hello {
        user_agent: shortened(&user_agent, MAX_AGENT),
        bolt_agent: shortened(&product, MAX_AGENT),
        address: address(routing, Kind::Hello)?,
        filter: Filter {
            minimum: o.minimum()?,
            disabled: o.disabled(version)?.unwrap_or_default(),
        },
    })
}

fn logon(v: Value) -> Result<Credentials, Refused> {
    let mut o = Options::new(Kind::Logon, v)?;
    let scheme = o
        .text("scheme")?
        .ok_or_else(|| protocol("LOGON needs 'scheme'"))?;
    let mut need = |key: &str| {
        o.text(key)?
            .ok_or_else(|| refused(Status::Unauthorized, format!("the scheme needs '{key}'")))
    };
    Ok(match &*scheme {
        "none" => Credentials::None,
        "basic" => Credentials::Basic {
            principal: need("principal")?,
            password: need("credentials")?,
        },
        "bearer" => Credentials::Bearer {
            token: need("credentials")?,
        },
        _ => {
            return Err(refused(
                Status::Unauthorized,
                "the server supports the authentication schemes basic, bearer and none",
            ));
        }
    })
}

impl Request {
    /// Read the fields of a request.
    pub fn parse(kind: Kind, fields: Vec<Value>, version: Version) -> Result<Request, Refused> {
        if fields.len() != kind.fields() {
            return Err(Refused {
                failure: Failure::new(
                    Status::InvalidFormat,
                    format!(
                        "{} has {} fields, not {}",
                        kind.name(),
                        kind.fields(),
                        fields.len()
                    ),
                ),
                close: true,
            });
        }
        let mut fields = fields.into_iter();
        let mut next = || fields.next().unwrap_or(Value::Null);
        Ok(match kind {
            Kind::Hello => Request::Hello(hello(next(), version)?),
            Kind::Logon => Request::Logon(logon(next())?),
            Kind::Logoff => Request::Logoff,
            Kind::Telemetry => match next() {
                Value::Integer(0..=3) => Request::Telemetry,
                _ => {
                    return Err(refused(
                        Status::InvalidRequest,
                        "TELEMETRY needs a number from 0 to 3",
                    ));
                }
            },
            Kind::Goodbye => Request::Goodbye,
            Kind::Reset => Request::Reset,
            Kind::Run => {
                let query = match next() {
                    Value::String(s) => s,
                    v => {
                        return Err(protocol(format!(
                            "RUN needs its query as a String, not {}",
                            v.kind()
                        )));
                    }
                };
                let parameters = Options::new(kind, next())?.entries;
                Request::Run(Run {
                    query,
                    parameters,
                    extra: extra(Options::new(kind, next())?, version)?,
                })
            }
            Kind::Discard => Request::Discard(fetch(kind, next())?),
            Kind::Pull => Request::Pull(fetch(kind, next())?),
            Kind::Begin => Request::Begin(extra(Options::new(kind, next())?, version)?),
            Kind::Commit => Request::Commit,
            Kind::Rollback => Request::Rollback,
            Kind::Route => {
                let address = address(Some(next()).filter(|v| *v != Value::Null), kind)?;
                let list = match next() {
                    Value::Null => Vec::new(),
                    v => {
                        texts(v).ok_or_else(|| protocol("ROUTE needs its bookmarks as Strings"))?
                    }
                };
                let mut o = match next() {
                    Value::Null => Options {
                        of: kind,
                        entries: Vec::new(),
                    },
                    v => Options::new(kind, v)?,
                };
                Request::Route(Route {
                    address,
                    bookmarks: bookmarks(list)?,
                    database: o.text("db")?.filter(|d| !d.is_empty()),
                    impersonate: o.text("imp_user")?.is_some_and(|u| !u.is_empty()),
                })
            }
        })
    }

    pub fn kind(&self) -> Kind {
        match self {
            Request::Hello(_) => Kind::Hello,
            Request::Logon(_) => Kind::Logon,
            Request::Logoff => Kind::Logoff,
            Request::Telemetry => Kind::Telemetry,
            Request::Goodbye => Kind::Goodbye,
            Request::Reset => Kind::Reset,
            Request::Run(_) => Kind::Run,
            Request::Discard(_) => Kind::Discard,
            Request::Pull(_) => Kind::Pull,
            Request::Begin(_) => Kind::Begin,
            Request::Commit => Kind::Commit,
            Request::Rollback => Kind::Rollback,
            Request::Route(_) => Kind::Route,
        }
    }
}

// ------------------------------------------------------------------- responses ------

/// The tag of a row.
pub const RECORD: u8 = 0x71;
const SUCCESS: u8 = 0x70;
const IGNORED: u8 = 0x7E;
const FAILURE: u8 = 0x7F;

/// The summary of a request.
#[derive(Clone, Debug, PartialEq)]
pub enum Response {
    Success(Vec<(&'static str, Value)>),
    Failure(Failure),
    Ignored,
}

impl Response {
    pub fn structure(&self, version: Version) -> Structure {
        match self {
            Response::Success(entries) => Structure {
                tag: SUCCESS,
                fields: vec![Value::Dictionary(
                    entries
                        .iter()
                        .map(|(k, v)| (Arc::from(*k), v.clone()))
                        .collect(),
                )],
            },
            Response::Ignored => Structure {
                tag: IGNORED,
                fields: Vec::new(),
            },
            Response::Failure(f) => Structure {
                tag: FAILURE,
                fields: vec![f.metadata(version)],
            },
        }
    }

    /// The message in chunks.
    pub fn bytes(&self, version: Version) -> Vec<u8> {
        message(&self.structure(version))
    }
}

/// A structure as a message in chunks.
pub fn message(s: &Structure) -> Vec<u8> {
    struct Through<'a>(&'a mut dyn FnMut(&[u8]));
    impl packstream::Sink for Through<'_> {
        fn put(&mut self, bytes: &[u8]) {
            (self.0)(bytes);
        }
    }
    chunked(|put| Value::Structure(s.clone()).encode(&mut Through(put)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::entries;

    fn parse(kind: Kind, fields: Vec<Value>) -> Result<Request, Refused> {
        Request::parse(kind, fields, Version::V5_8)
    }

    fn closes(r: Result<Request, Refused>) -> bool {
        r.unwrap_err().close
    }

    fn text(s: &str) -> Value {
        Value::string(s)
    }

    #[test]
    fn a_hello_names_its_agents() {
        let agent = || entries([("product", text("driver/5"))]);
        let good = entries([
            ("user_agent", Value::string("x".repeat(300))),
            ("bolt_agent", agent()),
            (
                "routing",
                entries([("address", text("db.example.org:7687"))]),
            ),
            ("notifications_minimum_severity", text("WARNING")),
            (
                "notifications_disabled_classifications",
                Value::List(vec![text("HINT")]),
            ),
            ("notifications_disabled_categories", Value::Integer(1)),
        ]);
        let Request::Hello(h) = parse(Kind::Hello, vec![good]).unwrap() else {
            panic!()
        };
        assert_eq!(h.user_agent.len(), 256);
        assert_eq!(h.address.as_deref(), Some("db.example.org:7687"));
        assert!(h.filter.disabled.contains("HINT"));
        for bad in [
            entries([("user_agent", text("a"))]),
            entries([("bolt_agent", agent())]),
            entries([("user_agent", text("a")), ("bolt_agent", text("b"))]),
            entries([("user_agent", text("a")), ("bolt_agent", entries([]))]),
            Value::Null,
        ] {
            assert!(closes(parse(Kind::Hello, vec![bad])));
        }
    }

    #[test]
    fn credentials_are_read_and_never_shown() {
        let logon = |list: Value| parse(Kind::Logon, vec![list]);
        let basic = logon(entries([
            ("scheme", text("basic")),
            ("principal", text("ann")),
            ("credentials", text("secret")),
        ]))
        .unwrap();
        assert!(!format!("{basic:?}").contains("secret"));
        assert_eq!(
            logon(entries([("scheme", text("none"))])),
            Ok(Request::Logon(Credentials::None))
        );
        for refused in [
            entries([("scheme", text("kerberos"))]),
            entries([("scheme", text("bearer"))]),
        ] {
            let r = logon(refused).unwrap_err();
            assert_eq!(r.failure.status, Status::Unauthorized);
        }
        assert!(closes(logon(entries([]))));
    }

    #[test]
    fn a_fetch_needs_a_count() {
        let pull = |list: Value| parse(Kind::Pull, vec![list]);
        let n = |n: i64| ("n", Value::Integer(n));
        assert_eq!(
            pull(entries([n(-1), ("qid", Value::Integer(-1))])),
            Ok(Request::Pull(Fetch {
                rows: None,
                result: None
            }))
        );
        assert_eq!(
            pull(entries([n(5), ("qid", Value::Integer(3))])),
            Ok(Request::Pull(Fetch {
                rows: Some(5),
                result: Some(3)
            }))
        );
        for bad in [
            entries([]),
            entries([n(0)]),
            entries([n(-2)]),
            entries([("n", text("1"))]),
        ] {
            assert!(closes(pull(bad)));
        }
    }

    #[test]
    fn the_options_of_a_transaction() {
        let begin = |list: Value| parse(Kind::Begin, vec![list]);
        let Request::Begin(e) = begin(entries([
            ("db", text("")),
            ("mode", text("r")),
            ("tx_timeout", Value::Integer(0)),
            ("tx_metadata", entries([("app", text("x\ny"))])),
            ("imp_user", text("")),
            ("something_new", Value::Integer(1)),
        ]))
        .unwrap() else {
            panic!()
        };
        assert_eq!((e.database, e.mode, e.timeout), (None, Mode::Read, Some(0)));
        assert_eq!(e.metadata.as_deref(), Some(r#"{"app": "x y"}"#));
        assert!(!e.impersonate);
        assert!(closes(begin(entries([("mode", text("rw"))]))));
        assert!(closes(begin(entries([("db", Value::Integer(1))]))));
        let status = |list: Value| {
            let r = begin(list).unwrap_err();
            (r.failure.status, r.close)
        };
        assert_eq!(
            status(entries([("tx_timeout", Value::Integer(-1))])),
            (Status::InvalidRequest, false)
        );
        let many = |n: usize, len: usize| {
            entries([(
                "bookmarks",
                Value::List(vec![Value::string("b".repeat(len)); n]),
            )])
        };
        assert_eq!(status(many(101, 1)), (Status::InvalidBookmark, false));
        assert_eq!(status(many(1, 513)), (Status::InvalidBookmark, false));
        assert!(begin(many(100, 512)).is_ok());
        let long = entries([(
            "tx_metadata",
            Value::Dictionary(
                (0..10_000)
                    .map(|i| (i.to_string().into(), text("value")))
                    .collect(),
            ),
        )]);
        let Request::Begin(e) = begin(long).unwrap() else {
            panic!()
        };
        assert!(e.metadata.is_some_and(|m| m.len() <= MAX_METADATA));
    }

    #[test]
    fn addresses_are_a_host_and_a_port() {
        for good in ["localhost:7687", "10.0.0.1:1", "[::1]:7687", "db-1.x_y:80"] {
            assert!(valid_address(good), "{good}");
        }
        for bad in [
            "localhost",
            "localhost:0",
            "localhost:99999",
            ":7687",
            "a b:1",
            "x\n:1",
            "[zz]:1",
            "::1:7687",
            "a:+1",
        ] {
            assert!(!valid_address(bad), "{bad}");
        }
        assert!(!valid_address(&format!("{}:7687", "a".repeat(260))));
    }

    #[test]
    fn a_message_has_the_fields_of_its_type() {
        for kind in Kind::ALL {
            assert_eq!(Kind::of(kind.tag()), Some(kind));
            let r = parse(kind, vec![Value::Null; 4]).unwrap_err();
            assert_eq!(r.failure.status, Status::InvalidFormat);
        }
        assert_eq!(Kind::of(0x0E), None);
        assert_eq!(
            Response::Ignored.bytes(Version::V5_4),
            [0, 2, 0xB0, 0x7E, 0, 0]
        );
        assert_eq!(
            Response::Success(vec![]).bytes(Version::V5_4),
            [0, 3, 0xB1, 0x70, 0xA0, 0, 0]
        );
    }
}
