//! The one error type that crosses the boundary. The Kotlin side maps each kind to the
//! Jena exception that Jena raises in the same situation (P04 §4.3).

use crate::encode::Malformed;

/// What went wrong, as the Kotlin side tells the cases apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ErrorKind {
    SparqlSyntax,
    RdfParse,
    Timeout,
    Cancelled,
    BudgetExceeded,
    Unsupported,
    Invalid,
    Conflict,
    WriterBusy,
    PreconditionFailed,
    Rejected,
    GuardMissing,
    NotFound,
    HistoryGone,
    HistoryUnsupported,
    NotPermitted,
    Service,
    Corrupt,
    Poisoned,
    StorageFull,
    Io,
    /// the database directory is locked by another process
    Locked,
    /// a write transaction was aborted by an earlier failure, or has ended
    TransactionEnded,
    /// a batch that does not follow the encoding (a bug in the binding)
    Malformed,
    Other,
    /// a backup repository failure (appended to preserve existing wire ordinals)
    Backup,
}

#[derive(Debug, uniffi::Error)]
pub enum FfiError {
    Engine {
        kind: ErrorKind,
        /// the engine's message (not `message`, which the Kotlin exception has already)
        detail: String,
        /// stable machine code from `sparkles::Error::code`, when available
        code: Option<String>,
        /// for `BudgetExceeded`: which budget (`rows`, `memory`, …), its limit and the
        /// amount asked for
        budget: Option<String>,
        limit: Option<u64>,
        requested: Option<u64>,
    },
}

impl std::fmt::Display for FfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let FfiError::Engine { kind, detail, .. } = self;
        write!(f, "{kind:?}: {detail}")
    }
}

impl std::error::Error for FfiError {}

impl FfiError {
    #[cold]
    #[inline(never)]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> FfiError {
        FfiError::Engine {
            kind,
            detail: message.into(),
            code: None,
            budget: None,
            limit: None,
            requested: None,
        }
    }

    pub fn kind(&self) -> ErrorKind {
        let FfiError::Engine { kind, .. } = self;
        *kind
    }
}

impl From<Malformed> for FfiError {
    #[cold]
    #[inline(never)]
    fn from(m: Malformed) -> FfiError {
        FfiError::new(ErrorKind::Malformed, m.to_string())
    }
}

impl From<sparkles::Error> for FfiError {
    #[cold]
    #[inline(never)]
    fn from(e: sparkles::Error) -> FfiError {
        use sparkles::{Error as E, ErrorCategory as C, ErrorExt};
        let message = e.to_string();
        let code = Some(e.code().to_string());
        if let E::BudgetExceeded(b) = &e {
            return FfiError::Engine {
                kind: ErrorKind::BudgetExceeded,
                detail: message,
                code,
                budget: Some(b.kind.as_str().to_string()),
                limit: Some(b.limit),
                requested: Some(b.requested),
            };
        }
        let kind = match e.category() {
            C::Io => ErrorKind::Io,
            C::SparqlSyntax => ErrorKind::SparqlSyntax,
            C::RdfSyntax => ErrorKind::RdfParse,
            C::Timeout => ErrorKind::Timeout,
            C::Cancelled => ErrorKind::Cancelled,
            C::BudgetExceeded => ErrorKind::BudgetExceeded,
            C::Unsupported => ErrorKind::Unsupported,
            C::HistoryUnsupported => ErrorKind::HistoryUnsupported,
            C::Invalid => ErrorKind::Invalid,
            C::Conflict => ErrorKind::Conflict,
            C::WriterBusy => ErrorKind::WriterBusy,
            C::PreconditionFailed => ErrorKind::PreconditionFailed,
            C::WriteRejected => ErrorKind::Rejected,
            C::GuardMissing => ErrorKind::GuardMissing,
            C::NotFound => ErrorKind::NotFound,
            C::HistoryGone => ErrorKind::HistoryGone,
            C::NotPermitted => ErrorKind::NotPermitted,
            C::Service => ErrorKind::Service,
            C::Corrupt => ErrorKind::Corrupt,
            C::Poisoned => ErrorKind::Poisoned,
            C::StorageFull => ErrorKind::StorageFull,
            C::Locked => ErrorKind::Locked,
            C::Backup => ErrorKind::Backup,
            C::Internal => ErrorKind::Other,
            _ => ErrorKind::Other,
        };
        FfiError::Engine {
            kind,
            detail: message,
            code,
            budget: None,
            limit: None,
            requested: None,
        }
    }
}

pub type FfiResult<T> = Result<T, FfiError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gone_history_keeps_ffi_classification_with_known_or_unresolved_sequence() {
        for seq in [Some(12), None] {
            let error = sparkles::Error::HistoryGone(Box::new(sparkles::history::HistoryGone {
                message: "retained state is gone".into(),
                seq,
                at: seq.is_none().then_some(sparkles::history::At::Time(1_000)),
                head: 57,
                snapshot: None,
                reconstructable: vec![(40, 57)],
                metadata: None,
            }));
            assert_eq!(FfiError::from(error).kind(), ErrorKind::HistoryGone);
        }
    }

    #[test]
    fn backup_text_history_and_patch_map_via_canonical_category() {
        let backup = sparkles::Error::Component(Box::new(sparkles::error::ComponentError::new(
            "backup",
            "repository-locked",
            "locked",
        )));
        assert_eq!(FfiError::from(backup).kind(), ErrorKind::Backup);
        assert_eq!(
            FfiError::from(sparkles::Error::TextUnavailable("stale".into())).kind(),
            ErrorKind::Unsupported
        );
        assert_eq!(
            FfiError::from(sparkles::Error::HistoryUnsupported("none".into())).kind(),
            ErrorKind::HistoryUnsupported
        );
        let patch = sparkles::Error::Patch(Box::new(sparkles::patch::PatchError {
            kind: sparkles::patch::PatchErrorKind::PrevMismatch,
            message: "prev mismatch".into(),
            row: None,
            line: Some(1),
            column: None,
            offset: None,
            mismatch: None,
        }));
        assert_eq!(FfiError::from(patch).kind(), ErrorKind::Conflict);
    }
}
