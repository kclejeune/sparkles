//! Errors and notifications (spec F01 §5.6 and §7.4).

use serde_json::{Map, Value as J, json};
use sparkles_core::Error;
use std::fmt;

/// A place in the query text: one-based line and column, in characters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Pos {
    pub line: u32,
    pub column: u32,
}

/// The stable code of a query that is refused before or while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Syntax,
    Semantic,
    Unsupported,
    AmbiguousName,
    UnknownPrefix,
    UnboundedPath,
    PathTooLong,
    Parameter,
    MultiValued,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Syntax => "cypher-syntax",
            Code::Semantic => "cypher-semantic",
            Code::Unsupported => "cypher-unsupported",
            Code::AmbiguousName => "cypher-ambiguous-name",
            Code::UnknownPrefix => "cypher-unknown-prefix",
            Code::UnboundedPath => "cypher-unbounded-path",
            Code::PathTooLong => "cypher-path-too-long",
            Code::Parameter => "cypher-parameter",
            Code::MultiValued => "cypher-multi-valued-property",
        }
    }

    /// The HTTP status of the code.
    pub fn status(self) -> u16 {
        match self {
            Code::MultiValued => 422,
            _ => 400,
        }
    }
}

/// A refused query: the code, the place and openCypher's name for the error.
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub code: Code,
    pub message: String,
    pub pos: Option<Pos>,
    /// openCypher's error type and detail, as the TCK names them
    pub kind: &'static str,
    pub detail: &'static str,
    /// further members of the error body, such as `feature` and `candidates`
    pub members: Map<String, J>,
}

impl Diagnostic {
    pub fn new(code: Code, detail: &'static str, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            code,
            message: message.into(),
            pos: None,
            kind: match code {
                Code::Parameter => "ParameterMissing",
                Code::MultiValued => "TypeError",
                _ => "SyntaxError",
            },
            detail,
            members: Map::new(),
        }
    }

    pub fn at(mut self, pos: Pos) -> Diagnostic {
        self.pos.get_or_insert(pos);
        self
    }

    pub fn kind(mut self, kind: &'static str) -> Diagnostic {
        self.kind = kind;
        self
    }

    pub fn with(mut self, member: &str, value: impl Into<J>) -> Diagnostic {
        self.members.insert(member.into(), value.into());
        self
    }

    /// The JSON body of the error: `error`, `code`, `openCypher`, the place and the
    /// members of its code.
    pub fn to_json(&self) -> J {
        let mut o = Map::new();
        o.insert("error".into(), self.message.clone().into());
        o.insert("code".into(), self.code.as_str().into());
        o.insert(
            "openCypher".into(),
            json!({"type": self.kind, "detail": self.detail}),
        );
        if let Some(p) = self.pos {
            o.insert("line".into(), p.line.into());
            o.insert("column".into(), p.column.into());
        }
        for (k, v) in &self.members {
            o.insert(k.clone(), v.clone());
        }
        J::Object(o)
    }
}

/// Why a request has no answer.
#[derive(Debug)]
pub enum CypherError {
    /// the query, its parameters or the data it met are refused
    Query(Box<Diagnostic>),
    /// the engine stopped: a budget, a timeout, a cancellation or an I/O failure
    Engine(Error),
}

pub type Result<T> = std::result::Result<T, CypherError>;

impl From<Diagnostic> for CypherError {
    fn from(d: Diagnostic) -> CypherError {
        CypherError::Query(Box::new(d))
    }
}

impl From<Error> for CypherError {
    fn from(e: Error) -> CypherError {
        CypherError::Engine(e)
    }
}

impl fmt::Display for CypherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CypherError::Query(d) => match d.pos {
                Some(p) => write!(f, "{} (line {}, column {})", d.message, p.line, p.column),
                None => f.write_str(&d.message),
            },
            CypherError::Engine(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for CypherError {}

pub(crate) fn syntax(pos: Pos, detail: &'static str, message: impl Into<String>) -> CypherError {
    Diagnostic::new(Code::Syntax, detail, message)
        .at(pos)
        .into()
}

pub(crate) fn semantic(pos: Pos, detail: &'static str, message: impl Into<String>) -> CypherError {
    Diagnostic::new(Code::Semantic, detail, message)
        .at(pos)
        .into()
}

/// A construct of openCypher or Neo4j that is recognized and not supported.
pub(crate) fn unsupported(
    pos: Pos,
    feature: impl Into<String>,
    message: impl Into<String>,
) -> CypherError {
    Diagnostic::new(Code::Unsupported, "UnsupportedFeature", message)
        .at(pos)
        .with("feature", feature.into())
        .into()
}

/// A feature that a later phase of the design adds.
pub(crate) fn later(pos: Pos, feature: &str) -> CypherError {
    unsupported(
        pos,
        feature,
        format!("{feature} is not supported in this release"),
    )
}

/// A warning that does not fail the query.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Notification {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<Pos>,
    /// what the name of an `unknown-name` stands for
    #[serde(skip)]
    pub role: Option<crate::names::Role>,
}
