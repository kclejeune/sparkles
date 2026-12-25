//! The client's error type.

use std::fmt;
use std::time::Duration;

/// Everything a call can fail with.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server answered with a status other than 2xx (or 304 where that is expected).
    #[error("{0}")]
    Status(Box<StatusError>),
    /// The request could not be sent or the response could not be read.
    #[error("cannot reach {url}: {source}")]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    /// The transport failed after a streaming response had started.
    #[error("response stream from {url} failed: {source}")]
    Stream {
        url: String,
        request_id: Option<String>,
        #[source]
        source: std::io::Error,
    },
    /// The call's deadline passed.
    #[error("the call did not finish within {0:?}")]
    Deadline(Duration),
    /// The server sent no data while the client was waiting for a body chunk.
    #[error("no response data arrived within {0:?}")]
    TransferIdle(Duration),
    /// The client held the request back for a rate limit the server reported, and the wait
    /// exceeds the call's deadline or its rate limit policy. The request was not sent.
    #[error("rate limit '{policy}' admits the next request in {retry_after:?}")]
    RateLimited {
        /// The limit's name, or the method and path that the server refused without one.
        policy: String,
        retry_after: Duration,
    },
    /// The call's cancellation token was cancelled.
    #[error("the call was cancelled")]
    Cancelled,
    /// A successful write was acknowledged but its receipt could not be verified.
    #[error("receipt unknown for {target} ({reason}). Check the server before retrying")]
    UnknownReceipt {
        target: String,
        reason: String,
        request_id: Option<String>,
        #[source]
        source: Option<Box<Error>>,
    },
    /// The response body is not valid in the format it claims.
    #[error("malformed {format} response: {message}")]
    Parse {
        format: String,
        message: String,
        request_id: Option<String>,
    },
    /// The response has a media type the client cannot read.
    #[error("unsupported response media type '{0}'")]
    MediaType(String),
    /// A query returned another form of result than the method expects, such as a
    /// boolean for `select`.
    #[error("expected {expected} but the server returned {got}")]
    UnexpectedResults {
        expected: &'static str,
        got: &'static str,
    },
    /// The client was set up or called in a way that cannot work, such as a Sparkles-only
    /// option on a plain SPARQL endpoint.
    #[error("{0}")]
    Config(String),
    /// A local file could not be read.
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    /// The HTTP status of a [`Error::Status`].
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Status(s) => Some(s.status),
            _ => None,
        }
    }

    /// The server's machine-readable `code` (such as `precondition-failed`), if any.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Status(s) => s.code.as_deref(),
            _ => None,
        }
    }

    /// The request identifier, if a response supplied one.
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::Status(s) => s.request_id.as_deref(),
            Self::Parse { request_id, .. }
            | Self::UnknownReceipt { request_id, .. }
            | Self::Stream { request_id, .. } => request_id.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn config(msg: impl Into<String>) -> Error {
        Error::Config(msg.into())
    }

    pub(crate) fn parse(format: impl fmt::Display, e: impl fmt::Display) -> Error {
        Error::Parse {
            format: format.to_string(),
            message: e.to_string(),
            request_id: None,
        }
    }
}

/// Structured reasons for a refused request. Unrecognized codes remain in the status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusCause {
    Busy,
    Timeout,
    Cancelled,
    Budget {
        kind: String,
        limit: u64,
        requested: u64,
    },
    Other,
}

/// A non-2xx response, with the members of the server's error body
/// (`{"error", "code", "detail", "line", "column", "requestId"}`).
#[derive(Debug, Clone)]
pub struct StatusError {
    pub status: u16,
    pub cause: StatusCause,
    /// Whether the refusal permits replay of this request under the HTTP policy.
    pub retryable: bool,
    /// The write outcome, when the server supplied one.
    pub write_outcome: Option<String>,
    /// The diagnostic exceeded the byte limit or ended prematurely.
    pub truncated: bool,
    /// The method and URL of the request.
    pub method: String,
    pub url: String,
    /// The server's message: `error` of a JSON body, else the start of the body.
    pub message: String,
    pub code: Option<String>,
    pub detail: Option<String>,
    pub line: Option<u64>,
    pub column: Option<u64>,
    /// `requestId` of the body, else the `X-Request-Id` header.
    pub request_id: Option<String>,
    /// The parsed JSON body, `Null` when the body was not JSON.
    pub body: serde_json::Value,
    /// The server's `Retry-After`, when it sent one.
    pub retry_after: Option<Duration>,
    /// The outcome a refused preview named in its headers, when the request asked for a
    /// dry run and the response is marked as one. `body` is then the whole report.
    pub preview_outcome: Option<String>,
}

impl fmt::Display for StatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.status, self.url, self.message)?;
        if let Some(c) = &self.code {
            write!(f, " ({c})")?;
        }
        if let (Some(l), Some(c)) = (self.line, self.column) {
            write!(f, " at line {l}, column {c}")?;
        }
        Ok(())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
