//! Failures, notifications and the status objects of a result (spec F29 §9).

use crate::handshake::Version;
use crate::packstream::Value;

/// A condition that ends a request, with its Neo4j code and its GQLSTATUS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    InvalidState,
    InvalidRequest,
    InvalidFormat,
    Unauthorized,
    AuthenticationRateLimit,
    TokenExpired,
    AuthorizationExpired,
    AuthProviderFailed,
    Forbidden,
    DatabaseNotFound,
    DatabaseUnavailable,
    Syntax,
    Semantic,
    Unsupported,
    AccessMode,
    ProcedureNotFound,
    ParameterMissing,
    /// a parameter of a type that is refused
    ParameterType,
    /// a value of a type that an operation cannot use
    ValueType,
    InvalidBookmark,
    BookmarkTimeout,
    TimedOut,
    TimedOutByClient,
    OutOfMemory,
    Terminated,
    MemoryPool,
    RateLimit,
    TooManyResults,
    Internal,
}

impl Status {
    pub fn code(self) -> &'static str {
        match self {
            Status::InvalidState | Status::InvalidRequest | Status::TooManyResults => {
                "Neo.ClientError.Request.Invalid"
            }
            Status::InvalidFormat => "Neo.ClientError.Request.InvalidFormat",
            Status::Unauthorized => "Neo.ClientError.Security.Unauthorized",
            Status::AuthenticationRateLimit => "Neo.ClientError.Security.AuthenticationRateLimit",
            Status::TokenExpired => "Neo.ClientError.Security.TokenExpired",
            Status::AuthorizationExpired => "Neo.ClientError.Security.AuthorizationExpired",
            Status::AuthProviderFailed => "Neo.TransientError.Security.AuthProviderFailed",
            Status::Forbidden => "Neo.ClientError.Security.Forbidden",
            Status::DatabaseNotFound => "Neo.ClientError.Database.DatabaseNotFound",
            Status::DatabaseUnavailable => "Neo.TransientError.General.DatabaseUnavailable",
            Status::Syntax => "Neo.ClientError.Statement.SyntaxError",
            Status::Semantic => "Neo.ClientError.Statement.SemanticError",
            Status::Unsupported => "Neo.ClientError.Statement.UnsupportedOperationError",
            Status::AccessMode => "Neo.ClientError.Statement.AccessMode",
            Status::ProcedureNotFound => "Neo.ClientError.Procedure.ProcedureNotFound",
            Status::ParameterMissing => "Neo.ClientError.Statement.ParameterMissing",
            Status::ParameterType | Status::ValueType => "Neo.ClientError.Statement.TypeError",
            Status::InvalidBookmark => "Neo.ClientError.Transaction.InvalidBookmark",
            Status::BookmarkTimeout => "Neo.TransientError.Transaction.BookmarkTimeout",
            Status::TimedOut => "Neo.ClientError.Transaction.TransactionTimedOut",
            Status::TimedOutByClient => {
                "Neo.ClientError.Transaction.TransactionTimedOutClientConfiguration"
            }
            Status::OutOfMemory => "Neo.ClientError.General.TransactionOutOfMemoryError",
            Status::Terminated => "Neo.ClientError.Transaction.Terminated",
            Status::MemoryPool => "Neo.TransientError.General.MemoryPoolOutOfMemoryError",
            Status::RateLimit => "Neo.TransientError.Request.NoThreadsAvailable",
            Status::Internal => "Neo.DatabaseError.General.UnknownError",
        }
    }

    pub fn gql(self) -> &'static str {
        match self {
            Status::InvalidState | Status::InvalidRequest | Status::InvalidFormat => "08N06",
            Status::Unauthorized | Status::AuthenticationRateLimit | Status::Forbidden => "42NFF",
            Status::TokenExpired | Status::AuthorizationExpired => "42NFE",
            Status::AuthProviderFailed | Status::RateLimit | Status::TooManyResults => "51N66",
            Status::DatabaseNotFound => "22N51",
            Status::DatabaseUnavailable => "08N09",
            Status::Syntax => "42001",
            Status::Semantic => "42000",
            Status::Unsupported => "51N26",
            Status::AccessMode => "42N02",
            Status::ProcedureNotFound => "42N08",
            Status::ParameterMissing => "42N51",
            Status::ParameterType => "22N01",
            Status::ValueType => "22G03",
            Status::InvalidBookmark => "08N12",
            Status::BookmarkTimeout => "08N13",
            Status::TimedOut | Status::TimedOutByClient | Status::Terminated => "25N14",
            Status::OutOfMemory => "51N73",
            Status::MemoryPool => "51N72",
            Status::Internal => "50N42",
        }
    }

    pub fn classification(self) -> &'static str {
        match self.code().split('.').nth(1) {
            Some("TransientError") => "TRANSIENT_ERROR",
            Some("DatabaseError") => "DATABASE_ERROR",
            _ => "CLIENT_ERROR",
        }
    }
}

/// The condition and subcondition of a GQLSTATUS, as its documentation words them.
fn condition(gql: &str) -> &'static str {
    match gql {
        "08N06" => "error: connection exception - protocol error",
        "08N09" => "error: connection exception - database unavailable",
        "08N10" => "error: connection exception - invalid server state",
        "08N12" => "error: connection exception - failed to parse bookmark",
        "08N13" => "error: connection exception - database not up to requested bookmark",
        "22G03" => "error: data exception - invalid value type",
        "22N01" => "error: data exception - invalid type",
        "22N51" => "error: data exception - graph reference not found",
        "25N14" => "error: invalid transaction state - transaction termination client error",
        "42000" => "error: syntax error or access rule violation",
        "42001" => "error: syntax error or access rule violation - invalid syntax",
        "42N02" => "error: syntax error or access rule violation - writing in read access mode",
        "42N08" => "error: syntax error or access rule violation - no such procedure",
        "42N51" => "error: syntax error or access rule violation - invalid parameter",
        "42NFE" => "error: syntax error or access rule violation - auth info expired",
        "42NFF" => "error: syntax error or access rule violation - permission/access denied",
        "51N26" => {
            "error: system configuration or operation exception - not supported in this version"
        }
        "51N66" => "error: system configuration or operation exception - resource exhaustion",
        "51N72" => "error: system configuration or operation exception - memory pool out of memory",
        "51N73" => {
            "error: system configuration or operation exception - transaction memory limit reached"
        }
        _ => "error: general processing exception - unexpected error",
    }
}

/// A place in the query text: a zero-based offset and a one-based line and column, in
/// characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub offset: u32,
    pub line: u32,
    pub column: u32,
}

impl Position {
    /// The place of a line and a column in `text`.
    pub fn new(text: &str, line: u32, column: u32) -> Position {
        let before: usize = text
            .split_inclusive('\n')
            .take(line.saturating_sub(1) as usize)
            .map(|l| l.chars().count())
            .sum();
        Position {
            offset: u32::try_from(before)
                .unwrap_or(u32::MAX)
                .saturating_add(column.saturating_sub(1)),
            line,
            column,
        }
    }

    fn value(self) -> Value {
        entries([
            ("offset", Value::Integer(self.offset.into())),
            ("line", Value::Integer(self.line.into())),
            ("column", Value::Integer(self.column.into())),
        ])
    }
}

/// A dictionary of these entries.
pub fn entries<const N: usize>(list: [(&str, Value); N]) -> Value {
    Value::Dictionary(list.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

/// Why a request failed.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub status: Status,
    pub message: String,
    pub position: Option<Position>,
}

impl Failure {
    pub fn new(status: Status, message: impl Into<String>) -> Failure {
        Failure {
            status,
            message: message.into(),
            position: None,
        }
    }

    /// The metadata of the `FAILURE` message.
    pub fn metadata(&self, version: Version) -> Value {
        let text = |s: &str| Value::string(s);
        if version < Version::V5_8 {
            return entries([
                ("code", text(self.status.code())),
                ("message", text(&self.message)),
            ]);
        }
        let record = |position: Option<Position>| {
            let mut out = vec![("_classification".into(), text(self.status.classification()))];
            if let Some(p) = position {
                out.push(("_position".into(), p.value()));
            }
            Value::Dictionary(out)
        };
        let gql = self.status.gql();
        let mut out = vec![
            ("neo4j_code".into(), text(self.status.code())),
            ("message".into(), text(&self.message)),
            ("gql_status".into(), text(gql)),
            (
                "description".into(),
                Value::string(format!("{}. {}", condition(gql), self.message)),
            ),
            ("diagnostic_record".into(), record(self.position)),
        ];
        if self.status == Status::InvalidState {
            out.push((
                "cause".into(),
                entries([
                    ("message", text(&self.message)),
                    ("gql_status", text("08N10")),
                    (
                        "description",
                        Value::string(format!("{}. {}", condition("08N10"), self.message)),
                    ),
                    ("diagnostic_record", record(None)),
                ]),
            ));
        }
        Value::Dictionary(out)
    }
}

// --------------------------------------------------------------- notifications ------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Information,
    Warning,
}

impl Severity {
    fn name(self) -> &'static str {
        match self {
            Severity::Information => "INFORMATION",
            Severity::Warning => "WARNING",
        }
    }
}

/// What a notification reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    UnknownLabel,
    UnknownRelationshipType,
    UnknownPropertyKey,
    MultiValuedProperty,
    PathMultiplicity,
    HintIgnored,
    ValueAsString,
}

impl Notice {
    fn gql(self) -> &'static str {
        match self {
            Notice::UnknownLabel => "01N50",
            Notice::UnknownRelationshipType => "01N51",
            Notice::UnknownPropertyKey => "01N52",
            _ => "03N42",
        }
    }

    fn severity(self) -> Severity {
        if self.gql().starts_with("01") {
            Severity::Warning
        } else {
            Severity::Information
        }
    }

    /// The classification of the status object and the category of the notification.
    fn classification(self) -> &'static str {
        match self {
            Notice::UnknownLabel | Notice::UnknownRelationshipType | Notice::UnknownPropertyKey => {
                "UNRECOGNIZED"
            }
            Notice::HintIgnored => "HINT",
            _ => "GENERIC",
        }
    }

    /// The code of a notification. Those that no Neo4j server sends have a name of their
    /// own.
    fn code(self) -> &'static str {
        match self {
            Notice::UnknownLabel => "Neo.ClientNotification.Statement.UnknownLabelWarning",
            Notice::UnknownRelationshipType => {
                "Neo.ClientNotification.Statement.UnknownRelationshipTypeWarning"
            }
            Notice::UnknownPropertyKey => {
                "Neo.ClientNotification.Statement.UnknownPropertyKeyWarning"
            }
            Notice::MultiValuedProperty => {
                "Sparkles.ClientNotification.Statement.MultiValuedProperty"
            }
            Notice::PathMultiplicity => "Sparkles.ClientNotification.Statement.PathMultiplicity",
            Notice::HintIgnored => "Sparkles.ClientNotification.Statement.HintIgnored",
            Notice::ValueAsString => "Sparkles.ClientNotification.Statement.ValueAsString",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Notice::UnknownLabel => "The provided label is not in the database.",
            Notice::UnknownRelationshipType => {
                "The provided relationship type is not in the database."
            }
            Notice::UnknownPropertyKey => "The provided property key is not in the database.",
            Notice::MultiValuedProperty => "A property has several values.",
            Notice::PathMultiplicity => "A path is counted once for its nodes.",
            Notice::HintIgnored => "A planner hint is ignored.",
            Notice::ValueAsString => "A value was sent as a string.",
        }
    }

    fn condition(self) -> &'static str {
        match self {
            Notice::UnknownLabel => "warn: unknown label",
            Notice::UnknownRelationshipType => "warn: unknown relationship type",
            Notice::UnknownPropertyKey => "warn: unknown property key",
            _ => "info: unknown notification",
        }
    }
}

/// A notification of a query.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub notice: Notice,
    pub message: String,
    pub position: Option<Position>,
}

impl Note {
    /// The entry of `notifications`, which Bolt 5.4 has.
    fn notification(&self) -> Value {
        let text = |s: &str| Value::string(s);
        let mut out = vec![
            ("code".into(), text(self.notice.code())),
            ("title".into(), text(self.notice.title())),
            ("description".into(), text(&self.message)),
            ("severity".into(), text(self.notice.severity().name())),
            ("category".into(), text(self.notice.classification())),
        ];
        if let Some(p) = self.position {
            out.push(("position".into(), p.value()));
        }
        Value::Dictionary(out)
    }

    /// The entry of `statuses`.
    fn status(&self) -> Value {
        let text = |s: &str| Value::string(s);
        let mut record = vec![
            ("_classification".into(), text(self.notice.classification())),
            ("_severity".into(), text(self.notice.severity().name())),
        ];
        if let Some(p) = self.position {
            record.push(("_position".into(), p.value()));
        }
        entries([
            ("gql_status", text(self.notice.gql())),
            (
                "status_description",
                Value::string(format!("{}. {}", self.notice.condition(), self.message)),
            ),
            ("neo4j_code", text(self.notice.code())),
            ("title", text(self.notice.title())),
            ("description", text(&self.message)),
            ("diagnostic_record", Value::Dictionary(record)),
        ])
    }
}

/// Which notifications a client wants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    /// the least severity, or `None` for all
    pub minimum: Option<Minimum>,
    pub disabled: Classes,
}

/// A set of the classifications that the server gives its notices. Names that it does not
/// know match no notice, so none is kept, and a set takes no memory of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Classes(u8);

impl Classes {
    fn bit(name: &str) -> u8 {
        match name {
            "UNRECOGNIZED" => 1,
            "HINT" => 1 << 1,
            "GENERIC" => 1 << 2,
            _ => 0,
        }
    }

    pub fn contains(self, name: &str) -> bool {
        self.0 & Classes::bit(name) != 0
    }
}

impl<'a> FromIterator<&'a str> for Classes {
    fn from_iter<I: IntoIterator<Item = &'a str>>(names: I) -> Classes {
        Classes(names.into_iter().fold(0, |set, n| set | Classes::bit(n)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Minimum {
    Severity(Severity),
    Off,
}

impl Filter {
    fn admits(&self, n: Notice) -> bool {
        let loud = match self.minimum {
            None => true,
            Some(Minimum::Off) => false,
            Some(Minimum::Severity(s)) => n.severity() >= s,
        };
        loud && !self.disabled.contains(n.classification())
    }
}

/// How a result ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Rows,
    NoRows,
    /// the client did not ask for the rows
    Omitted,
}

impl Outcome {
    fn status(self) -> Value {
        let (gql, text) = match self {
            Outcome::Rows => ("00000", "note: successful completion"),
            Outcome::NoRows => ("02000", "note: no data"),
            Outcome::Omitted => ("00001", "note: successful completion - omitted result"),
        };
        entries([
            ("gql_status", Value::string(gql)),
            ("status_description", Value::string(text)),
        ])
    }

    /// The place among the status classes: no data, warnings, success, information.
    fn rank(self) -> u8 {
        if self == Outcome::NoRows { 0 } else { 2 }
    }
}

/// The entry of the final `SUCCESS` that reports the outcome and the notifications, if
/// the version has one to send.
pub fn report(
    version: Version,
    outcome: Outcome,
    notes: &[Note],
    filter: &Filter,
) -> Option<(&'static str, Value)> {
    let wanted = notes.iter().filter(|n| filter.admits(n.notice));
    if version < Version::V5_6 {
        let list: Vec<Value> = wanted.map(Note::notification).collect();
        return (!list.is_empty()).then_some(("notifications", Value::List(list)));
    }
    let mut list: Vec<(u8, Value)> = wanted
        .map(|n| {
            let rank = match n.notice.severity() {
                Severity::Warning => 1,
                Severity::Information => 3,
            };
            (rank, n.status())
        })
        .collect();
    list.push((outcome.rank(), outcome.status()));
    // entries of one class keep the order in which the query raised them
    list.sort_by_key(|(rank, _)| *rank);
    Some((
        "statuses",
        Value::List(list.into_iter().map(|(_, v)| v).collect()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        match v {
            Value::Dictionary(d) => d.iter().find(|(k, _)| **k == *key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn text(v: Option<&Value>) -> &str {
        match v {
            Some(Value::String(s)) => s,
            v => panic!("{v:?}"),
        }
    }

    fn codes(outcome: Outcome, notes: &[Note], filter: &Filter) -> Vec<String> {
        match report(Version::V5_8, outcome, notes, filter) {
            Some(("statuses", Value::List(l))) => l
                .iter()
                .map(|s| text(get(s, "gql_status")).to_string())
                .collect(),
            r => panic!("{r:?}"),
        }
    }

    fn note(notice: Notice) -> Note {
        Note {
            notice,
            message: "m".into(),
            position: None,
        }
    }

    /// The order of the acceptance example B21.
    #[test]
    fn statuses_are_sorted_by_class() {
        let all = Filter::default();
        let (label, several) = (
            note(Notice::UnknownLabel),
            note(Notice::MultiValuedProperty),
        );
        assert_eq!(
            codes(Outcome::NoRows, std::slice::from_ref(&label), &all),
            ["02000", "01N50"]
        );
        assert_eq!(
            codes(Outcome::Omitted, std::slice::from_ref(&label), &all),
            ["01N50", "00001"]
        );
        assert_eq!(
            codes(Outcome::Rows, &[several, label], &all),
            ["01N50", "00000", "03N42"]
        );
    }

    #[test]
    fn filters_leave_the_outcome() {
        let notes = [
            note(Notice::UnknownPropertyKey),
            note(Notice::HintIgnored),
            note(Notice::ValueAsString),
        ];
        let with = |minimum, disabled: &[&str]| Filter {
            minimum,
            disabled: disabled.iter().copied().collect(),
        };
        let warning = Some(Minimum::Severity(Severity::Warning));
        for (filter, want) in [
            (with(None, &[]), vec!["01N52", "00000", "03N42", "03N42"]),
            (with(warning, &[]), vec!["01N52", "00000"]),
            (with(Some(Minimum::Off), &[]), vec!["00000"]),
            (
                with(None, &["UNRECOGNIZED", "HINT"]),
                vec!["00000", "03N42"],
            ),
        ] {
            assert_eq!(codes(Outcome::Rows, &notes, &filter), want);
        }
        assert_eq!(
            report(
                Version::V5_4,
                Outcome::Rows,
                &notes,
                &with(Some(Minimum::Off), &[])
            ),
            None
        );
        let (key, list) = report(Version::V5_4, Outcome::Rows, &notes, &Filter::default()).unwrap();
        assert!(key == "notifications" && matches!(list, Value::List(l) if l.len() == 3));
    }

    /// Each notice can be disabled by its classification, and other names take no memory.
    #[test]
    fn a_set_knows_every_classification() {
        for name in [
            Notice::UnknownLabel,
            Notice::UnknownRelationshipType,
            Notice::UnknownPropertyKey,
            Notice::MultiValuedProperty,
            Notice::PathMultiplicity,
            Notice::HintIgnored,
            Notice::ValueAsString,
        ]
        .map(Notice::classification)
        {
            assert!(Classes::from_iter([name]).contains(name), "{name}");
        }
        let other = Classes::from_iter(["PERFORMANCE", "hint", ""]);
        assert_eq!(other, Classes::default());
        assert!(!other.contains("PERFORMANCE"));
    }

    #[test]
    fn failures_have_the_form_of_their_version() {
        let mut f = Failure::new(Status::Syntax, "wrong");
        f.position = Some(Position::new("RETURN\n  1 1", 2, 5));
        let old = f.metadata(Version::V5_6);
        assert_eq!(
            text(get(&old, "code")),
            "Neo.ClientError.Statement.SyntaxError"
        );
        assert!(get(&old, "gql_status").is_none());
        let new = f.metadata(Version::V5_8);
        assert_eq!(text(get(&new, "gql_status")), "42001");
        assert_eq!(
            text(get(&new, "neo4j_code")),
            "Neo.ClientError.Statement.SyntaxError"
        );
        let record = get(&new, "diagnostic_record").unwrap();
        assert_eq!(text(get(record, "_classification")), "CLIENT_ERROR");
        assert_eq!(
            get(get(record, "_position").unwrap(), "offset"),
            Some(&Value::Integer(11))
        );
        assert!(get(&new, "cause").is_none());
        let state = Failure::new(Status::InvalidState, "no").metadata(Version::V5_8);
        assert_eq!(
            text(get(get(&state, "cause").unwrap(), "gql_status")),
            "08N10"
        );
        assert_eq!(Status::RateLimit.classification(), "TRANSIENT_ERROR");
        assert_eq!(Status::Internal.classification(), "DATABASE_ERROR");
    }
}
