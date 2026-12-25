use std::io;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    /// A database or catalog lock is held by another opener, or its directory changed.
    #[error("{}", locked_message(path, *pid))]
    Locked {
        path: std::path::PathBuf,
        pid: Option<u32>,
    },
    #[error("SPARQL syntax error: {0}")]
    SparqlSyntax(#[from] spargebra::SparqlSyntaxError),
    #[error("RDF parse error: {0}")]
    RdfParse(String),
    #[error("query timed out")]
    Timeout,
    #[error("query cancelled")]
    Cancelled,
    /// A per-request budget (intermediate rows, estimated memory, response size) was
    /// exceeded.
    #[error("{0}")]
    BudgetExceeded(Budget),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Invalid(String),
    #[error("corrupt index: {0}")]
    Corrupt(String),
    #[error("SERVICE error: {0}")]
    Service(String),
    /// A write-ahead log or generation write failed after a commit started; later writes
    /// are refused until the store is reopened (reads continue).
    #[error("write-ahead log failed; restart the server to recover")]
    Poisoned,
    /// The dataset's full-text index is not at the queried snapshot (stale or rebuilding).
    #[error("{0}")]
    TextUnavailable(String),
    /// A commit, snapshot or other named thing that does not exist.
    #[error("{0}")]
    NotFound(String),
    /// A commit that existed but whose data is no longer kept.
    #[error("{0}")]
    HistoryGone(Box<crate::history::HistoryGone>),
    /// A past-state read that this dataset or feature cannot serve (e.g. in memory).
    #[error("{0}")]
    HistoryUnsupported(String),
    /// A request that conflicts with the current state (e.g. a name already in use).
    #[error("{0}")]
    Conflict(String),
    /// A write guard (write-time validation) rejected the commit; nothing was written.
    #[error("{0}")]
    Rejected(Box<crate::guard::Rejection>),
    /// The dataset requires a write guard that this process has not installed.
    #[error("{0}")]
    GuardMissing(String),
    /// The caller lacks a permission the operation needs (outbound SERVICE or LOAD,
    /// `LOAD <file:…>`); raised before any connection or file is opened.
    #[error("{0}")]
    NotPermitted(String),
    /// A commit refused before anything was written: it would leave less free disk space
    /// than the store keeps, or grow an in-memory store past its size limit.
    #[error("{0}")]
    StorageFull(String),
    /// A write's precondition ([`WriteOptions::precondition`](crate::guard::WriteOptions))
    /// did not hold; nothing was written.
    #[error("{0}")]
    PreconditionFailed(String),
    /// A write that asked not to wait ([`WriteOptions::no_wait`](crate::guard::WriteOptions))
    /// would have had to wait. Another write held the writer lock, or with group commit a
    /// fence was running, commits were queued, or the write's own commit would have
    /// waited for a fence. Nothing was written, and the write can be retried.
    #[error("another write is in progress")]
    WriterBusy,
    /// A dry run ([`WriteOptions::dry_run`](crate::guard::WriteOptions)) stopped where
    /// the write would have committed, with what the commit would be; nothing was
    /// written. [`preview::catch`](crate::preview::catch) turns it into an `Ok`.
    #[error("dry run: nothing was committed")]
    DryRun(Box<crate::preview::Preview>),
    /// An RDF Patch that cannot be read or applied: a syntax error, a term the store
    /// cannot hold, or a `prev` header that names a commit other than the head. Nothing
    /// was written.
    #[error("{0}")]
    Patch(Box<crate::patch::PatchError>),
    /// A branch or merge request that failed (see [`crate::branch::BranchError`] for
    /// its code and status); nothing was written.
    #[error("{0}")]
    Branch(Box<crate::branch::BranchError>),
    /// A merge gate refused the merge: a required gate suite did not pass and no
    /// authorized override was recorded. Nothing was written.
    #[error("merge gate failed: {0}")]
    GateFailed(Box<crate::guard::GateVerdict>),
    /// The branch requires gate suites but no merge gate is installed in this process.
    #[error("gate suites required but not installed: {0}")]
    GateMissing(String),
    /// A write refused by the managed-graph boundary (see [`crate::managed`]): it would
    /// change a graph a profile manages, or the registry cannot be enforced. Its code is
    /// `profile-managed-graph`, `managed-unavailable` or `unsupported-profile`; nothing
    /// was written.
    #[error("{0}")]
    Managed(Box<crate::managed::ManagedError>),
    /// A write refused because the dataset is a read replica (spec F10 §2.4).
    #[error("{}", read_replica_message(primary.as_deref()))]
    ReadReplica { primary: Option<String> },
    /// A write refused because the dataset was demoted from primary (spec F10 §2.1, §2.7).
    #[error("dataset is demoted and refuses writes")]
    Demoted,
    /// Replication stopped because the replica's state or record hash chain diverged from
    /// its primary (spec F10 §4.2, §13.2).
    #[error("replica diverged: {0}")]
    Diverged(String),
    /// An error of a component outside the engine (a backup repository, the reasoner,
    /// the GraphQL adapter), with the component's own stable code. Its `source` is the
    /// component's error, which a program can downcast for the details.
    #[error("{0}")]
    Component(Box<ComponentError>),
}

/// The error of a component outside the engine (see [`Error::Component`]).
#[derive(Debug)]
pub struct ComponentError {
    /// `backup`, `reasoner`, `graphql`, …
    pub component: &'static str,
    /// the component's stable kebab-case code, such as `repository-locked`
    pub code: String,
    pub message: String,
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl ComponentError {
    pub fn new(
        component: &'static str,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> ComponentError {
        ComponentError {
            component,
            code: code.into(),
            message: message.into(),
            source: None,
        }
    }

    /// The same error with the component's original error as its source.
    pub fn with_source(mut self, e: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(e));
        self
    }
}

impl std::fmt::Display for ComponentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ComponentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}

/// Which budget a request exceeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BudgetKind {
    /// rows of one intermediate result
    Rows,
    /// estimated bytes of the intermediate results alive at once
    Memory,
    /// bytes of the serialized response
    ResultBytes,
    /// bytes of a decompressed input (a compressed request body or upload)
    DecompressedBytes,
    /// bytes received by the outbound calls (SERVICE, `LOAD <http…>`) of one SPARQL
    /// request, summed over its calls
    OutboundBytes,
    /// the work of one validation: the partitions tried to match a node's neighbourhood
    /// to a shape, or the (node, shape) pairs of a ShEx typing
    ValidationWork,
    /// rows produced by all the operators of one query (or of one update's WHERE
    /// clauses), summed
    RowsProduced,
    /// on-disk bytes of a persistent dataset (its storage quota)
    DatasetBytes,
    /// quads a caller's triple-level access rules hide at one commit
    HiddenQuads,
    /// the server-wide query memory pool could not admit a request or grow a query's
    /// grant; a retry can succeed when the server is less busy
    ServerMemory,
    /// bytes of the temporary files a query's operators spilled to disk
    Spill,
}

impl BudgetKind {
    pub const ALL: [BudgetKind; 11] = [
        BudgetKind::Rows,
        BudgetKind::Memory,
        BudgetKind::ResultBytes,
        BudgetKind::DecompressedBytes,
        BudgetKind::OutboundBytes,
        BudgetKind::ValidationWork,
        BudgetKind::RowsProduced,
        BudgetKind::DatasetBytes,
        BudgetKind::HiddenQuads,
        BudgetKind::ServerMemory,
        BudgetKind::Spill,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            BudgetKind::Rows => "rows",
            BudgetKind::Memory => "memory",
            BudgetKind::ResultBytes => "result-bytes",
            BudgetKind::DecompressedBytes => "decompressed-bytes",
            BudgetKind::OutboundBytes => "outbound-bytes",
            BudgetKind::ValidationWork => "validation-work",
            BudgetKind::RowsProduced => "rows-produced",
            BudgetKind::DatasetBytes => "dataset-bytes",
            BudgetKind::HiddenQuads => "hidden-quads",
            BudgetKind::ServerMemory => "server-memory",
            BudgetKind::Spill => "spill",
        }
    }
}

/// An exceeded budget: its limit and what the request needed (rows or bytes, by kind).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub kind: BudgetKind,
    pub limit: u64,
    pub requested: u64,
}

impl std::fmt::Display for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            BudgetKind::Rows => write!(
                f,
                "intermediate result of {} rows exceeds the limit of {}",
                self.requested, self.limit
            ),
            BudgetKind::Memory => write!(
                f,
                "query exceeds its memory budget: needs about {}, limit {}",
                human_bytes(self.requested),
                human_bytes(self.limit)
            ),
            BudgetKind::ResultBytes => write!(
                f,
                "response exceeds the result size budget of {}",
                human_bytes(self.limit)
            ),
            BudgetKind::DecompressedBytes => write!(
                f,
                "decompressed input exceeds the limit of {}",
                human_bytes(self.limit)
            ),
            BudgetKind::OutboundBytes => write!(
                f,
                "the outbound requests (SERVICE, LOAD) of this request exceed their total of {}",
                human_bytes(self.limit)
            ),
            BudgetKind::ValidationWork => write!(
                f,
                "validation exceeds its work budget of {} (partitions of one match, or typing pairs)",
                self.limit
            ),
            BudgetKind::RowsProduced => write!(
                f,
                "query exceeds its work budget: its operators produced {} rows, limit {}",
                self.requested, self.limit
            ),
            BudgetKind::DatasetBytes => write!(
                f,
                "the write would grow the dataset to about {} on disk, over its quota of {}",
                human_bytes(self.requested),
                human_bytes(self.limit)
            ),
            BudgetKind::HiddenQuads => write!(
                f,
                "the access rules of this request hide more than {} quads at this commit",
                self.limit
            ),
            // a request larger than the whole pool cannot succeed on retry
            BudgetKind::ServerMemory if self.requested > self.limit => write!(
                f,
                "the request needs about {}, more than the server's whole query memory pool of {}",
                human_bytes(self.requested),
                human_bytes(self.limit)
            ),
            BudgetKind::ServerMemory => write!(
                f,
                "the server's query memory is in use (pool of {}, request needs about {}); retry shortly",
                human_bytes(self.limit),
                human_bytes(self.requested)
            ),
            BudgetKind::Spill => write!(
                f,
                "query exceeds its disk spill reservation: needs about {}, limit {}",
                human_bytes(self.requested),
                human_bytes(self.limit)
            ),
        }
    }
}

/// `512 B`, `3.8 KiB`, `1.6 GiB`.
pub fn human_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if b < 1024 {
        return format!("{b} B");
    }
    let mut v = b as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The code of every error whose cause only the operator may see.
pub const INTERNAL_CODE: &str = "internal";

/// The message of every error whose cause only the operator may see. It is the same for
/// every caller and role, so it says nothing about the server's files or dependencies.
pub const INTERNAL_MESSAGE: &str = "an internal error occurred; the server's log holds the details";

/// Record an unexpected failure in the operator's log. The event is emitted inside the
/// caller's span, whose `request_id` links it to the `requestId` of the public answer.
#[cold]
#[track_caller]
pub fn report_internal(context: impl std::fmt::Display) {
    let at = std::panic::Location::caller();
    tracing::error!(target: "sparkles::error", at = %at, "internal error: {context}");
}

/// The codes of a view's errors that describe its definition, its state or the caller's
/// access. Every other code of a view reports a failure of the server.
const PUBLIC_VIEW_CODES: [&str; 17] = [
    "invalid-view",
    "unsupported-option",
    "not-incremental",
    "commit-maintenance",
    "view-maintenance",
    "view-access",
    "forbidden",
    "declassify-required",
    "view-graph",
    "view-not-found",
    "view-behind",
    "view-ahead",
    "view-suspended",
    "views-unavailable",
    "pass-timeout",
    "too-many-live-queries",
    "over-budget",
];

impl ComponentError {
    /// Whether the message may hold server paths or a dependency's own text. A component
    /// that is not listed here is internal, so a new one is redacted until it is reviewed.
    fn is_internal(&self) -> bool {
        // a derived index that needs a rebuild is reported whatever its component
        if self.code == "index-degraded" {
            return false;
        }
        match self.component {
            "reasoner" | "classifier" | "owl" | "preview" | "path:search" | "schema"
            | "graphql" | "metric" => false,
            "backup" | "memory" => self.code == INTERNAL_CODE,
            "views" => !PUBLIC_VIEW_CODES.contains(&self.code.as_str()),
            _ => true,
        }
    }
}

impl Error {
    /// Whether the error is an unexpected failure of the server, whose message can hold
    /// paths, process ids or a dependency's own text, and not something the caller can
    /// act on.
    pub fn is_internal(&self) -> bool {
        match self {
            // the result format cannot hold a value, which another format may
            Error::Io(e) if sparkles_io::Unrepresentable::is(e) => false,
            Error::Io(_) | Error::Corrupt(_) | Error::Locked { .. } | Error::DryRun(_) => true,
            Error::Component(c) => c.is_internal(),
            _ => false,
        }
    }

    /// The message for a remote caller. An internal error is logged for the operator and
    /// answered with [`INTERNAL_MESSAGE`], and every other error keeps its own message.
    #[track_caller]
    pub fn public_message(&self) -> String {
        if self.is_internal() {
            report_internal(self);
            INTERNAL_MESSAGE.to_string()
        } else {
            self.to_string()
        }
    }

    /// A stable kebab-case name of the error, the same in every binding: `cancelled`,
    /// `not-found`, `conflict`, `guard-missing` and so on, and a component error's own
    /// code. The server maps codes to HTTP statuses and the bindings to their exception
    /// classes.
    pub fn code(&self) -> &str {
        match self {
            Error::Io(_) => "io",
            Error::Locked { .. } => "locked",
            Error::SparqlSyntax(_) => "sparql-syntax",
            Error::RdfParse(_) => "rdf-parse",
            Error::Timeout => "timeout",
            Error::Cancelled => "cancelled",
            Error::BudgetExceeded(_) => "budget-exceeded",
            Error::Unsupported(_) => "unsupported",
            Error::Invalid(_) => "invalid",
            Error::Corrupt(_) => "corrupt",
            Error::Service(_) => "service",
            Error::Poisoned => "poisoned",
            Error::TextUnavailable(_) => "text-unavailable",
            Error::NotFound(_) => "not-found",
            Error::HistoryGone(_) => "history-gone",
            Error::HistoryUnsupported(_) => "history-unsupported",
            Error::Conflict(_) => "conflict",
            Error::Rejected(_) => "rejected",
            Error::GuardMissing(_) => "guard-missing",
            Error::NotPermitted(_) => "not-permitted",
            Error::StorageFull(_) => "storage-full",
            Error::PreconditionFailed(_) => "precondition-failed",
            Error::WriterBusy => "writer-busy",
            Error::DryRun(_) => "dry-run",
            Error::Patch(_) => "patch",
            Error::Component(c) => &c.code,
            Error::Branch(b) => b.code,
            Error::Managed(m) => m.code,
            Error::ReadReplica { .. } => "read-replica",
            Error::Demoted => "demoted",
            Error::Diverged(_) => "diverged",
            Error::GateFailed(_) => "gate-failed",
            Error::GateMissing(_) => "gate-missing",
        }
    }

    // An error is built off the hot path, so its message's allocation and copy are not
    // inlined into the code that checks for it.
    #[cold]
    #[inline(never)]
    pub fn invalid(s: impl Into<String>) -> Error {
        Error::Invalid(s.into())
    }
    pub fn unsupported(s: impl Into<String>) -> Error {
        Error::Unsupported(s.into())
    }
}

/// The message of [`Error::ReadReplica`].
fn read_replica_message(primary: Option<&str>) -> String {
    match primary {
        Some(url) => format!("dataset is a read replica of {url}; send writes to the primary"),
        None => "dataset is a read replica; send writes to the primary".to_string(),
    }
}

impl From<sparkles_text::DictError> for Error {
    fn from(e: sparkles_text::DictError) -> Self {
        match e {
            sparkles_text::DictError::Invalid(m) => Error::Invalid(m),
            sparkles_text::DictError::Io(e) => Error::Io(e),
        }
    }
}

impl From<sparkles_graph::Error> for Error {
    fn from(e: sparkles_graph::Error) -> Self {
        match e {
            sparkles_graph::Error::Invalid(m) => Error::Invalid(m),
            sparkles_graph::Error::Cancelled => Error::Cancelled,
            sparkles_graph::Error::Timeout => Error::Timeout,
            sparkles_graph::Error::BudgetExceeded(b) => Error::BudgetExceeded(Budget {
                kind: if b.server_memory {
                    BudgetKind::ServerMemory
                } else {
                    BudgetKind::Memory
                },
                limit: b.limit,
                requested: b.requested,
            }),
        }
    }
}

impl From<sparkles_io::Error> for Error {
    fn from(e: sparkles_io::Error) -> Self {
        match e {
            // an engine error that a reader returned inside an I/O error, such as the
            // cancellation of a stream, is that error
            sparkles_io::Error::Io(e) => crate::codec::io_error(e),
            sparkles_io::Error::RdfParse(m) => Error::RdfParse(m),
            sparkles_io::Error::DecompressedBytesExceeded { limit, requested } => {
                Error::BudgetExceeded(Budget {
                    kind: BudgetKind::DecompressedBytes,
                    limit,
                    requested,
                })
            }
            sparkles_io::Error::Unsupported(m) => Error::Unsupported(m),
            sparkles_io::Error::Invalid(m) => Error::Invalid(m),
            sparkles_io::Error::Timeout => Error::Timeout,
            sparkles_io::Error::Cancelled => Error::Cancelled,
        }
    }
}

impl From<sparkles_io::trix::TrixError> for Error {
    fn from(e: sparkles_io::trix::TrixError) -> Self {
        Error::RdfParse(e.to_string())
    }
}

impl sparkles_io::FromIoError for Error {
    fn from_io_error(e: io::Error) -> Self {
        crate::codec::io_error(e)
    }
}

impl From<sparkles_evidence::Error> for Error {
    fn from(e: sparkles_evidence::Error) -> Self {
        match e {
            sparkles_evidence::Error::Timeout => Error::Timeout,
            sparkles_evidence::Error::Cancelled => Error::Cancelled,
            sparkles_evidence::Error::BudgetExceeded(b) => Error::BudgetExceeded(Budget {
                kind: match b.kind {
                    sparkles_evidence::BudgetKind::Memory => BudgetKind::Memory,
                    sparkles_evidence::BudgetKind::DecompressedBytes => {
                        BudgetKind::DecompressedBytes
                    }
                },
                limit: b.limit,
                requested: b.requested,
            }),
            sparkles_evidence::Error::Unsupported(m) => Error::Unsupported(m),
            sparkles_evidence::Error::Invalid(m) => Error::Invalid(m),
            sparkles_evidence::Error::UnsupportedProfile(m) => crate::managed::ManagedError::error(
                crate::managed::ManagedErrorKind::UnsupportedProfile,
                m,
            ),
        }
    }
}

/// The message of [`Error::Locked`], which names the holder when the lock file records it.
fn locked_message(path: &std::path::Path, pid: Option<u32>) -> String {
    let path = path.display();
    match pid {
        Some(pid) if pid == std::process::id() => format!(
            "directory {path} is already open in this process (pid {pid}); reuse the open handle"
        ),
        Some(pid) => format!(
            "directory {path} is in use by another process (pid {pid}); stop it or talk to it over HTTP"
        ),
        None => {
            format!(
                "directory {path} is in use by another opener or its lock changed; retry the open, stop the other opener or talk to it over HTTP"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_names_its_holder() {
        let locked = |pid| {
            Error::Locked {
                path: "/data".into(),
                pid,
            }
            .to_string()
        };
        assert_eq!(
            locked(Some(1)),
            "directory /data is in use by another process (pid 1); stop it or talk to it over HTTP"
        );
        let own = locked(Some(std::process::id()));
        assert!(own.contains("already open in this process"), "{own}");
        assert!(!own.contains("Some("), "{own}");
        let unknown = locked(None);
        assert!(
            unknown.contains("another opener")
                && unknown.contains("retry the open")
                && !unknown.contains("None"),
            "{unknown}"
        );
    }

    #[test]
    fn internal_errors_have_one_public_message() {
        let marker = "/srv/marker-secret/databases/people";
        let component = |component, code: &str| {
            Error::Component(Box::new(ComponentError::new(component, code, marker)))
        };
        for e in [
            Error::Io(io::Error::other(marker)),
            Error::Corrupt(marker.into()),
            Error::Locked {
                path: marker.into(),
                pid: Some(4242),
            },
            component("backup", "internal"),
            component("memory", "internal"),
            component("views", "internal"),
            component("a-new-component", "anything"),
        ] {
            assert!(e.is_internal(), "{e:?}");
            assert_eq!(e.public_message(), INTERNAL_MESSAGE, "{e:?}");
        }
        // a format that has no form for a value is for the caller to change
        let triple = |object: oxrdf::Term| {
            let node = oxrdf::NamedNode::new_unchecked("urn:n");
            oxrdf::Triple::new(node.clone(), node, object)
        };
        let nested = triple(triple(oxrdf::Literal::from("t").into()).into());
        let control = triple(oxrdf::Literal::from("\u{1}").into());
        let rdf_json = sparkles_io::jena_formats::JenaFormat::RdfJson;
        let mut json = sparkles_io::jena_formats::RdfWriter::new(rdf_json, Vec::new());
        let json = json.triple(&nested).and_then(|()| json.finish().map(drop));
        let trix = crate::trix::TrixWriter::new(Vec::new()).triple(&control);
        for (refused, message) in [
            (json, "I/O error: RDF/JSON cannot hold a triple term"),
            (
                trix,
                "I/O error: TriX (XML 1.0) cannot hold the character U+0001",
            ),
        ] {
            let e = crate::codec::io_error(refused.unwrap_err());
            assert!(!e.is_internal(), "{e:?}");
            assert_eq!(e.public_message(), message);
        }
        for e in [
            Error::Invalid("the filter is not boolean".into()),
            Error::NotFound("no commit 7".into()),
            Error::Timeout,
            Error::BudgetExceeded(Budget {
                kind: BudgetKind::Rows,
                limit: 1,
                requested: 2,
            }),
            component("views", "view-behind"),
            component("views", "declassify-required"),
            component("views", "view-graph"),
            component("views", "commit-maintenance"),
            component("views", "view-maintenance"),
            component("reasoner", "inferred-limit"),
            component("metric", "metric-not-approved"),
            component("backup", "repository-locked"),
            component("vector", "index-degraded"),
        ] {
            assert!(!e.is_internal(), "{e:?}");
            assert_eq!(e.public_message(), e.to_string());
        }
    }
}
