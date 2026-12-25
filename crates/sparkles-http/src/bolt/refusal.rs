//! Errors and notifications as Bolt reports them (spec F29 §9).

use axum::http::StatusCode;
use sparkles::{BudgetKind, Error};
use sparkles_bolt::backend::Deadline;
use sparkles_bolt::message::Mode;
use sparkles_bolt::status::{Failure, Note, Notice, Position, Status};
use sparkles_cypher::{Code, CypherError, Diagnostic, Notification, Role};
use sparkles_runtime::http::ApiError;
use sparkles_runtime::obs::{Outcome, RequestReport};
use sparkles_runtime::ratelimit::Class;

/// A failure with what the access log and the metrics record of it.
#[derive(Debug)]
pub(super) struct Refusal {
    pub failure: Failure,
    pub outcome: Option<Outcome>,
    pub budget: Option<BudgetKind>,
}

impl From<Failure> for Refusal {
    fn from(failure: Failure) -> Refusal {
        Refusal {
            failure,
            outcome: None,
            budget: None,
        }
    }
}

impl Refusal {
    /// The status that the same end has over HTTP.
    pub fn http(&self) -> StatusCode {
        match self.failure.status {
            Status::Unauthorized | Status::TokenExpired | Status::AuthorizationExpired => {
                StatusCode::UNAUTHORIZED
            }
            Status::Forbidden => StatusCode::FORBIDDEN,
            Status::DatabaseNotFound => StatusCode::NOT_FOUND,
            Status::TimedOut | Status::TimedOutByClient => StatusCode::REQUEST_TIMEOUT,
            Status::ValueType => StatusCode::UNPROCESSABLE_ENTITY,
            Status::RateLimit | Status::AuthenticationRateLimit => StatusCode::TOO_MANY_REQUESTS,
            Status::InvalidBookmark => StatusCode::CONFLICT,
            Status::OutOfMemory => StatusCode::INSUFFICIENT_STORAGE,
            Status::Terminated if self.budget.is_some() => StatusCode::INSUFFICIENT_STORAGE,
            Status::Terminated
            | Status::MemoryPool
            | Status::DatabaseUnavailable
            | Status::AuthProviderFailed
            | Status::BookmarkTimeout => StatusCode::SERVICE_UNAVAILABLE,
            Status::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        }
    }

    pub fn report(&self) -> RequestReport {
        RequestReport {
            outcome: self.outcome,
            budget: self.budget,
            limit_class: (self.failure.status == Status::RateLimit).then_some(Class::Query),
            ..Default::default()
        }
    }
}

/// What the messages of a request's errors need.
#[derive(Clone, Copy)]
pub(super) struct Request<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub mode: Mode,
    pub deadline: Deadline,
}

/// The message of an error: its Sparkles code, the text and the request.
fn message(code: &str, text: &str, id: &str) -> String {
    format!("{code}: {text} (request {id})")
}

impl Request<'_> {
    pub fn refuse(&self, status: Status, code: &str, text: &str) -> Refusal {
        Failure::new(status, message(code, text, self.id)).into()
    }

    pub fn cypher(&self, e: CypherError) -> Refusal {
        match e {
            CypherError::Engine(e) => self.engine(e),
            CypherError::Query(d) => {
                let text = CypherError::Query(d.clone()).to_string();
                let mut refusal = self.refuse(self.status(&d), d.code.as_str(), &text);
                refusal.failure.position =
                    d.pos.map(|p| Position::new(self.text, p.line, p.column));
                refusal
            }
        }
    }

    fn status(&self, d: &Diagnostic) -> Status {
        const WRITES: [&str; 9] = [
            "CREATE",
            "MERGE",
            "SET",
            "REMOVE",
            "DELETE",
            "DETACH DELETE",
            "FOREACH",
            "DROP",
            "INSERT",
        ];
        let feature = d.members.get("feature").and_then(|f| f.as_str());
        match d.code {
            Code::Syntax => Status::Syntax,
            Code::Semantic | Code::AmbiguousName | Code::UnknownPrefix => Status::Semantic,
            Code::Unsupported if feature == Some("CALL") => Status::ProcedureNotFound,
            Code::Unsupported
                if self.mode == Mode::Read && feature.is_some_and(|f| WRITES.contains(&f)) =>
            {
                Status::AccessMode
            }
            Code::Unsupported | Code::UnboundedPath | Code::PathTooLong => Status::Unsupported,
            Code::Parameter if d.detail == "MissingParameter" => Status::ParameterMissing,
            Code::Parameter => Status::ParameterType,
            Code::MultiValued => Status::ValueType,
        }
    }

    pub fn engine(&self, e: Error) -> Refusal {
        let own = e.code().to_string();
        let (status, outcome, budget) = match &e {
            Error::Timeout => (Some(self.deadline.status()), Some(Outcome::Timeout), None),
            Error::Cancelled => (Some(Status::Terminated), Some(Outcome::Cancelled), None),
            Error::BudgetExceeded(b) => {
                let status = match b.kind {
                    BudgetKind::Memory => Status::OutOfMemory,
                    // more than the whole pool, which no retry gets
                    BudgetKind::ServerMemory if b.requested > b.limit => Status::OutOfMemory,
                    BudgetKind::ServerMemory => Status::MemoryPool,
                    _ => Status::Terminated,
                };
                (Some(status), Some(Outcome::Budget), Some(b.kind))
            }
            e if e.is_internal() => (Some(Status::Internal), None, None),
            _ => (None, None, None),
        };
        // an internal error goes to the server's log here
        let mut refusal = self.api(e.into(), &own);
        if let Some(status) = status {
            refusal.failure.status = status;
        }
        if refusal.failure.status == Status::Internal {
            refusal.failure.message = format!("internal error (request {})", self.id);
        }
        refusal.outcome = outcome;
        refusal.budget = budget;
        refusal
    }

    /// An error of the HTTP layer. `fallback` is its code when its body has none.
    pub fn api(&self, e: ApiError, fallback: &str) -> Refusal {
        let ApiError(status, body) = e;
        let member = |name: &str| body.get(name).and_then(|v| v.as_str());
        let code = member("code").or(member("budget")).unwrap_or(fallback);
        let bolt = match status {
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Status::Semantic,
            StatusCode::NOT_IMPLEMENTED => Status::Unsupported,
            StatusCode::FORBIDDEN => Status::Forbidden,
            StatusCode::REQUEST_TIMEOUT => self.deadline.status(),
            StatusCode::INSUFFICIENT_STORAGE => Status::Terminated,
            StatusCode::NOT_FOUND
            | StatusCode::CONFLICT
            | StatusCode::GONE
            | StatusCode::SERVICE_UNAVAILABLE => Status::DatabaseUnavailable,
            _ => Status::Internal,
        };
        if bolt == Status::Internal {
            return Failure::new(bolt, format!("internal error (request {})", self.id)).into();
        }
        self.refuse(bolt, code, member("error").unwrap_or("the request failed"))
    }

    pub fn note(&self, n: &Notification) -> Note {
        Note {
            notice: match (n.code, n.role) {
                ("unknown-name", Some(Role::Label)) => Notice::UnknownLabel,
                ("unknown-name", Some(Role::Type)) => Notice::UnknownRelationshipType,
                ("unknown-name", _) => Notice::UnknownPropertyKey,
                ("path-multiplicity", _) => Notice::PathMultiplicity,
                ("hint-ignored", _) => Notice::HintIgnored,
                _ => Notice::MultiValuedProperty,
            },
            message: n.message.clone(),
            position: n
                .position
                .map(|p| Position::new(self.text, p.line, p.column)),
        }
    }
}
