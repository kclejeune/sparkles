//! Errors of backup operations: a stable machine-readable code (the `code` of the HTTP
//! error body `{error, code}`), its HTTP status, and a message for people.

use serde_json::Value as J;

/// Every error code of the backup API. [`Code::as_str`] is the wire form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Code {
    /// a repository, backup or policy name outside its grammar (400)
    InvalidName,
    /// a repository or policy configuration that does not validate (400)
    InvalidConfig,
    /// a malformed request body or parameter (400)
    InvalidRequest,
    /// a policy schedule or time zone that does not parse (400)
    InvalidSchedule,
    /// the server is `--read-only` (403)
    ServerReadOnly,
    /// The dataset's licence policy refused redistribution (403).
    LicensePolicyRefused,
    NoSuchRepository,
    NoSuchBackup,
    NoSuchPolicy,
    /// a second name for one repository id, or a name taken by the API or config (409)
    RepositoryExists,
    PolicyExists,
    /// a non-empty location without a repository marker (409)
    NotARepository,
    /// `PUT /$/repositories/{repo}` changed the type, path, bucket, prefix or endpoint
    LocationImmutable,
    /// `DELETE /$/repositories/{repo}` while a task or policy uses it (409)
    RepositoryInUse,
    /// a change through the API to a repository or policy of the config file (409)
    ReadOnlyConfig,
    BackupExists,
    /// another backup of the same dataset to the same repository runs (409, `task`)
    BackupInProgress,
    /// a restore or verify of this backup runs on this server (409)
    BackupBusy,
    /// a write to a `readonly` repository (409)
    RepositoryReadOnly,
    /// a non-stale conflicting lock outlived `lockWait` (409, `holder`)
    RepositoryLocked,
    /// Storage retention or a legal hold prevents deleting the object (409).
    ObjectRetained,
    /// An archived object must be thawed by the storage operator before it can be read (409).
    ArchiveRestoreRequired,
    DatasetExists,
    /// an in-place restore could not drain requests to the dataset in time (409)
    DatasetBusy,
    /// an in-place restore of a `--loc`-attached dataset (409)
    NotManaged,
    /// `identity: "keep"` with the dataset id in use, or re-issuing commits in place (409)
    DuplicateDatasetId,
    /// a repository marker of a newer format, or with encryption (422)
    IncompatibleRepository,
    /// a backup whose `indexFormat` this build cannot read (422)
    IncompatibleFormat,
    /// a manifest that fails validation (422, names the field)
    InvalidBackup,
    /// not enough free disk space for a restore (507)
    InsufficientStorage,
    /// e.g. a backup of an in-memory dataset (501)
    BackupUnsupported,
    /// an operation this build does not implement yet (501)
    NotImplemented,
    /// a storage backend error after retries (502; the message has no URL query strings)
    RepositoryUnavailable,
    RepositoryKeyRequired,
    WrongRepositoryKey,
    /// Reading the backups of a write-only repository needs a recovery identity (403).
    ReadCapabilityRequired,
    LastKeySlot,
    /// the commit catalog could not be flushed at capture (503, retryable)
    CatalogLagging,
    /// as many backup tasks as the server takes run or wait already (503, retryable)
    TooManyTasks,
    /// the operation was cancelled (a task ends `cancelled`)
    Cancelled,
    /// a restored store whose head or quad count differs from the manifest (500)
    RestoreMismatch,
    /// anything else (500)
    Internal,
}

impl Code {
    pub const ALL: [Code; 42] = [
        Code::InvalidName,
        Code::InvalidConfig,
        Code::InvalidRequest,
        Code::InvalidSchedule,
        Code::ServerReadOnly,
        Code::LicensePolicyRefused,
        Code::NoSuchRepository,
        Code::NoSuchBackup,
        Code::NoSuchPolicy,
        Code::RepositoryExists,
        Code::PolicyExists,
        Code::NotARepository,
        Code::LocationImmutable,
        Code::RepositoryInUse,
        Code::ReadOnlyConfig,
        Code::BackupExists,
        Code::BackupInProgress,
        Code::BackupBusy,
        Code::RepositoryReadOnly,
        Code::RepositoryLocked,
        Code::ObjectRetained,
        Code::ArchiveRestoreRequired,
        Code::DatasetExists,
        Code::DatasetBusy,
        Code::NotManaged,
        Code::DuplicateDatasetId,
        Code::IncompatibleRepository,
        Code::IncompatibleFormat,
        Code::InvalidBackup,
        Code::InsufficientStorage,
        Code::BackupUnsupported,
        Code::NotImplemented,
        Code::RepositoryUnavailable,
        Code::RepositoryKeyRequired,
        Code::WrongRepositoryKey,
        Code::ReadCapabilityRequired,
        Code::LastKeySlot,
        Code::CatalogLagging,
        Code::TooManyTasks,
        Code::Cancelled,
        Code::RestoreMismatch,
        Code::Internal,
    ];

    /// Whether a failure to decode a stored blob comes from this build, handle or host
    /// instead of from the blob: a format it cannot read, no identity for the blob, or no
    /// protected memory for its key (`invalid-config`). Such a blob is not corrupt, and
    /// fetching it again does not help.
    pub(crate) fn leaves_blob_unjudged(self) -> bool {
        matches!(
            self,
            Code::IncompatibleFormat | Code::ReadCapabilityRequired | Code::InvalidConfig
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Code::InvalidName => "invalid-name",
            Code::InvalidConfig => "invalid-config",
            Code::InvalidRequest => "invalid-request",
            Code::InvalidSchedule => "invalid-schedule",
            Code::ServerReadOnly => "server-read-only",
            Code::LicensePolicyRefused => "license-policy-refused",
            Code::NoSuchRepository => "no-such-repository",
            Code::NoSuchBackup => "no-such-backup",
            Code::NoSuchPolicy => "no-such-policy",
            Code::RepositoryExists => "repository-exists",
            Code::PolicyExists => "policy-exists",
            Code::NotARepository => "not-a-repository",
            Code::LocationImmutable => "location-immutable",
            Code::RepositoryInUse => "repository-in-use",
            Code::ReadOnlyConfig => "read-only-config",
            Code::BackupExists => "backup-exists",
            Code::BackupInProgress => "backup-in-progress",
            Code::BackupBusy => "backup-busy",
            Code::RepositoryReadOnly => "repository-read-only",
            Code::RepositoryLocked => "repository-locked",
            Code::ObjectRetained => "object-retained",
            Code::ArchiveRestoreRequired => "archive-restore-required",
            Code::DatasetExists => "dataset-exists",
            Code::DatasetBusy => "dataset-busy",
            Code::NotManaged => "not-managed",
            Code::DuplicateDatasetId => "duplicate-dataset-id",
            Code::IncompatibleRepository => "incompatible-repository",
            Code::IncompatibleFormat => "incompatible-format",
            Code::InvalidBackup => "invalid-backup",
            Code::InsufficientStorage => "insufficient-storage",
            Code::BackupUnsupported => "backup-unsupported",
            Code::NotImplemented => "not-implemented",
            Code::RepositoryUnavailable => "repository-unavailable",
            Code::RepositoryKeyRequired => "repository-key-required",
            Code::WrongRepositoryKey => "wrong-repository-key",
            Code::ReadCapabilityRequired => "read-capability-required",
            Code::LastKeySlot => "last-key-slot",
            Code::CatalogLagging => "catalog-lagging",
            Code::TooManyTasks => "too-many-tasks",
            Code::Cancelled => "cancelled",
            Code::RestoreMismatch => "restore-mismatch",
            Code::Internal => "internal",
        }
    }

    /// The HTTP status of a response with this code.
    pub fn http_status(self) -> u16 {
        match self {
            Code::InvalidName | Code::InvalidConfig | Code::InvalidRequest => 400,
            Code::InvalidSchedule => 400,
            Code::ServerReadOnly | Code::LicensePolicyRefused | Code::ReadCapabilityRequired => 403,
            Code::NoSuchRepository | Code::NoSuchBackup | Code::NoSuchPolicy => 404,
            Code::RepositoryExists
            | Code::PolicyExists
            | Code::NotARepository
            | Code::LocationImmutable
            | Code::RepositoryInUse
            | Code::ReadOnlyConfig
            | Code::BackupExists
            | Code::BackupInProgress
            | Code::BackupBusy
            | Code::RepositoryReadOnly
            | Code::RepositoryLocked
            | Code::ObjectRetained
            | Code::ArchiveRestoreRequired
            | Code::DatasetExists
            | Code::DatasetBusy
            | Code::NotManaged
            | Code::DuplicateDatasetId
            | Code::RepositoryKeyRequired
            | Code::LastKeySlot => 409,
            Code::IncompatibleRepository
            | Code::IncompatibleFormat
            | Code::InvalidBackup
            | Code::WrongRepositoryKey => 422,
            Code::InsufficientStorage => 507,
            Code::BackupUnsupported | Code::NotImplemented => 501,
            Code::RepositoryUnavailable => 502,
            // like the engine's `Cancelled` (a query cancelled by shutdown)
            Code::CatalogLagging | Code::TooManyTasks | Code::Cancelled => 503,
            Code::RestoreMismatch | Code::Internal => 500,
        }
    }

    pub fn parse(s: &str) -> Option<Code> {
        Code::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error of a backup operation. Its text ends with the private cause, if it has one,
/// so only [`BackupError::public`] is for remote callers.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{message}{}", cause_suffix(.cause))]
pub struct BackupError {
    code: Code,
    message: String,
    /// the text of the storage failure behind a stable code, for the operator only
    cause: Option<String>,
    /// extra fields of the error body (`task` of `backup-in-progress`, `holder` of
    /// `repository-locked`, `field` of `invalid-backup`)
    extra: Option<serde_json::Map<String, J>>,
}

fn cause_suffix(cause: &Option<String>) -> String {
    cause.as_ref().map(|c| format!(": {c}")).unwrap_or_default()
}

pub type Result<T, E = BackupError> = std::result::Result<T, E>;

impl BackupError {
    pub fn new(code: Code, message: impl Into<String>) -> BackupError {
        BackupError {
            code,
            message: message.into(),
            cause: None,
            extra: None,
        }
    }

    /// An error with a code of its own that an unexpected failure caused. The text of
    /// `cause` can hold paths, so it is in the log and in the error's `Display`, and
    /// never in [`message`](Self::message) or [`body`](Self::body).
    pub fn caused(
        code: Code,
        message: impl Into<String>,
        cause: impl std::fmt::Display,
    ) -> BackupError {
        BackupError {
            cause: Some(cause.to_string()),
            ..BackupError::new(code, message)
        }
    }

    /// `dataset-busy` for an error of the engine or the catalog that keeps the dataset from
    /// being opened or replaced. The text of an unexpected failure, such as the directory
    /// and the process of a held lock, is a private cause.
    pub fn busy(e: sparkles_core::Error) -> BackupError {
        if e.is_internal() {
            BackupError::in_use(e)
        } else {
            BackupError::new(Code::DatasetBusy, e.to_string())
        }
    }

    /// `dataset-busy` for a database whose lock another process holds. `cause` can name
    /// the directory and the process, so it is private.
    pub fn in_use(cause: impl std::fmt::Display) -> BackupError {
        BackupError::caused(
            Code::DatasetBusy,
            "the dataset is in use by another process or its lock changed; retry once it is released",
            cause,
        )
    }

    /// Add a field to the error body (`{error, code, <key>: value}`).
    pub fn with(mut self, key: &str, value: impl Into<J>) -> BackupError {
        self.extra
            .get_or_insert_with(Default::default)
            .insert(key.to_string(), value.into());
        self
    }

    /// `not-implemented`: the operation `what` is not built yet.
    pub fn unsupported(what: impl std::fmt::Display) -> BackupError {
        BackupError::new(
            Code::NotImplemented,
            format!("{what} is not implemented yet"),
        )
    }

    pub fn cancelled() -> BackupError {
        BackupError::new(Code::Cancelled, "cancelled")
    }

    pub fn internal(message: impl Into<String>) -> BackupError {
        BackupError::new(Code::Internal, message)
    }

    /// `invalid-backup` naming the manifest field at fault.
    pub fn invalid_backup(field: &str, message: impl std::fmt::Display) -> BackupError {
        BackupError::new(
            Code::InvalidBackup,
            format!("invalid backup: {field}: {message}"),
        )
        .with("field", field)
    }

    pub fn code(&self) -> Code {
        self.code
    }

    pub fn http_status(&self) -> u16 {
        self.code.http_status()
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn is_cancelled(&self) -> bool {
        self.code == Code::Cancelled
    }

    /// The error for a remote caller: [`redacted`](Self::redacted), with the cause logged
    /// for the operator, or the error itself when its text is public.
    pub fn public(&self) -> BackupError {
        match self.redacted() {
            Some(public) => {
                sparkles_core::error::report_internal(self);
                public
            }
            None => self.clone(),
        }
    }

    /// The public form of an error whose text is for the operator only, or `None` when a
    /// caller may read the text. The caller of this function logs the error. An
    /// `internal` error keeps only a fixed message, since its text can hold paths and a
    /// dependency's own error. The id of a missing or damaged blob is kept, because
    /// `verify` reports the same id and the remedy is another backup. An error with a
    /// private cause keeps its code and message.
    pub fn redacted(&self) -> Option<BackupError> {
        if self.code != Code::Internal {
            return self.cause.is_some().then(|| BackupError {
                cause: None,
                ..self.clone()
            });
        }
        let extra = self.extra.as_ref();
        if let Some(id) = extra.and_then(|x| x.get("blob")?.as_str()) {
            return Some(
                BackupError::internal(format!(
                    "blob {id} of the backup is missing or damaged; verify the backup or restore another one"
                ))
                .with("blob", id),
            );
        }
        if extra.is_some_and(|x| x.contains_key("check")) {
            return Some(BackupError::internal(
                "the restored database fails its integrity check",
            ));
        }
        Some(BackupError::internal(
            sparkles_core::error::INTERNAL_MESSAGE,
        ))
    }

    /// The HTTP error body: `{error, code, …extra}`.
    pub fn body(&self) -> J {
        let mut m = self.extra.clone().unwrap_or_default();
        m.insert("error".into(), self.message.clone().into());
        m.insert("code".into(), self.code.as_str().into());
        J::Object(m)
    }
}

/// Remove the query strings of URLs in a backend message (signed or presigned
/// parameters must never reach logs or clients).
pub fn redact_urls(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find("://") {
        // copy up to the end of the scheme separator, then the URL up to its query
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | ','))
            .unwrap_or(tail.len());
        let url = &tail[..end];
        match url.find(['?', '#']) {
            Some(q) => out.push_str(&url[..q]),
            None => out.push_str(url),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Drop the response body a backend error quotes, keeping the status and an S3 error
/// code (`<Code>AccessDenied</Code>`) if the body has one: what an endpoint answered
/// must not reach clients (a misconfigured or hostile endpoint may be some other
/// service).
pub fn redact_bodies(msg: &str) -> String {
    const STATUS: &str = "Server returned non-2xx status code: ";
    const RESPONSE: &str = "Server returned error response";
    let (head, body) = if let Some(i) = msg.find(STATUS) {
        let rest = &msg[i + STATUS.len()..];
        // "404 Not Found: <body>"
        let end = rest.find(": ").unwrap_or(rest.len());
        (
            format!("{}{}", &msg[..i + STATUS.len()], &rest[..end]),
            &rest[end..],
        )
    } else if let Some(i) = msg.find(RESPONSE) {
        (
            msg[..i + RESPONSE.len()].to_string(),
            &msg[i + RESPONSE.len()..],
        )
    } else {
        return msg.to_string();
    };
    let code = body
        .split_once("<Code>")
        .and_then(|(_, r)| r.split_once("</Code>"))
        .map(|(c, _)| c)
        .filter(|c| c.len() <= 64 && c.bytes().all(|b| b.is_ascii_alphanumeric()));
    match code {
        Some(c) => format!("{head} ({c})"),
        None => head,
    }
}

impl From<object_store::Error> for BackupError {
    /// Backend errors are `repository-unavailable` (502), without URL query strings or
    /// response bodies ([`redact_bodies`]). Callers that expect `NotFound` or
    /// `AlreadyExists` match on the `object_store::Error` before converting.
    fn from(e: object_store::Error) -> BackupError {
        let message = redact_bodies(&redact_urls(&e.to_string()));
        if let object_store::Error::PermissionDenied { path, .. } = &e
            && message.ends_with(" (InvalidObjectState)")
        {
            return BackupError::new(
                Code::ArchiveRestoreRequired,
                format!("restore archived object {path:?} in S3 before reading it"),
            )
            .with("object", path.as_str());
        }
        BackupError::new(
            Code::RepositoryUnavailable,
            format!("repository unavailable: {message}"),
        )
    }
}

impl From<sparkles_core::Error> for BackupError {
    fn from(e: sparkles_core::Error) -> BackupError {
        use sparkles_core::Error as E;
        let code = match &e {
            E::Cancelled => Code::Cancelled,
            E::Unsupported(_) => Code::BackupUnsupported,
            E::Conflict(m) if m.starts_with("catalog-lagging") => Code::CatalogLagging,
            E::Invalid(_) => Code::InvalidRequest,
            // another opener holds the dataset or catalog: retry once it is released
            E::Locked { .. } => return BackupError::busy(e),
            // the temporary copy of an in-memory dataset hit the disk reserve
            E::StorageFull(_) => Code::InsufficientStorage,
            _ => Code::Internal,
        };
        BackupError::new(code, e.to_string())
    }
}

impl From<std::io::Error> for BackupError {
    fn from(e: std::io::Error) -> BackupError {
        BackupError::new(Code::Internal, format!("I/O error: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_errors_are_redacted_for_callers() {
        let marker = "/srv/marker-secret/repo";
        let e = BackupError::from(std::io::Error::other(marker)).with("path", marker);
        let public = e.public();
        assert_eq!(public.code(), Code::Internal);
        assert_eq!(public.message(), sparkles_core::error::INTERNAL_MESSAGE);
        assert!(!public.body().to_string().contains("marker-secret"));

        let damaged = BackupError::internal(format!("missing blob ab12 ({marker})"))
            .with("blob", "ab12")
            .with("path", marker)
            .public();
        assert!(damaged.message().contains("ab12"), "{damaged}");
        assert!(!damaged.body().to_string().contains("marker-secret"));

        let mismatch = BackupError::caused(Code::RestoreMismatch, "it does not open", marker);
        assert_eq!(
            mismatch.to_string(),
            format!("it does not open: {marker}"),
            "the operator reads the cause"
        );
        for e in [&mismatch, &mismatch.public()] {
            assert_eq!(e.code(), Code::RestoreMismatch);
            assert_eq!(e.message(), "it does not open");
            assert!(!e.body().to_string().contains("marker-secret"));
        }
        assert!(!mismatch.public().to_string().contains("marker-secret"));

        let locked = BackupError::new(Code::RepositoryLocked, "another backup holds the lock");
        assert_eq!(locked.public().message(), "another backup holds the lock");
    }

    #[test]
    fn codes_round_trip_with_statuses() {
        for c in Code::ALL {
            assert_eq!(Code::parse(c.as_str()), Some(c));
            assert!((400..600).contains(&c.http_status()), "{c}");
        }
        assert_eq!(Code::RepositoryLocked.http_status(), 409);
        assert_eq!(Code::InsufficientStorage.http_status(), 507);
        assert_eq!(Code::RepositoryUnavailable.http_status(), 502);
        assert_eq!(Code::InvalidBackup.http_status(), 422);
    }

    #[test]
    fn a_held_lock_is_busy_not_invalid() {
        let e = BackupError::from(sparkles_core::Error::Locked {
            path: "/data".into(),
            pid: Some(1),
        });
        assert_eq!(e.code(), Code::DatasetBusy);
        assert_eq!(e.http_status(), 409);
        assert!(
            e.to_string().contains("directory /data"),
            "the operator reads the cause: {e}"
        );
        let public = e.public();
        assert_eq!(public.code(), Code::DatasetBusy);
        for text in [public.body().to_string(), public.to_string()] {
            assert!(text.contains("in use by another process"), "{text}");
            assert!(!text.contains("/data") && !text.contains("pid"), "{text}");
        }
        // a conflict is written for the caller
        let e = BackupError::busy(sparkles_core::Error::Conflict("task 7 works on it".into()));
        assert!(e.public().message().contains("task 7 works on it"));
    }

    #[test]
    fn body_has_code_and_extras() {
        let e = BackupError::new(Code::BackupInProgress, "busy").with("task", "7");
        assert_eq!(
            e.body(),
            serde_json::json!({"error": "busy", "code": "backup-in-progress", "task": "7"})
        );
        let e = BackupError::invalid_backup("files[3].path", "not allowed");
        assert_eq!(e.body()["field"], "files[3].path");
        assert_eq!(e.http_status(), 422);
    }

    #[test]
    fn urls_lose_their_query() {
        assert_eq!(
            redact_urls("GET https://b.s3.amazonaws.com/k?X-Amz-Signature=abc failed"),
            "GET https://b.s3.amazonaws.com/k failed"
        );
        assert_eq!(
            redact_urls("(http://h:9000/a?x=1), and s3://b/p#f"),
            "(http://h:9000/a), and s3://b/p"
        );
        assert_eq!(redact_urls("no url"), "no url");
    }

    #[test]
    fn response_bodies_are_not_quoted() {
        assert_eq!(
            redact_bodies(
                "Generic S3 error: Error performing GET http://h/k in 2ms - Server returned non-2xx status code: 403 Forbidden: <Error><Code>AccessDenied</Code><Message>secret stuff</Message></Error>"
            ),
            "Generic S3 error: Error performing GET http://h/k in 2ms - Server returned non-2xx status code: 403 Forbidden (AccessDenied)"
        );
        assert_eq!(
            redact_bodies(
                "Error performing PUT x - Server returned non-2xx status code: 500 Internal Server Error: {\"internal\": \"data\"}"
            ),
            "Error performing PUT x - Server returned non-2xx status code: 500 Internal Server Error"
        );
        assert_eq!(
            redact_bodies("Server returned error response: <html>metadata</html>"),
            "Server returned error response"
        );
        assert_eq!(redact_bodies("connection refused"), "connection refused");
    }
}
