//! Canonical error classification and retryability shared across language bindings.
//!
//! Because [`sparkles_core::Error`] lives in `sparkles-core`, these helpers live here as
//! free functions and the [`ErrorExt`] extension trait so every binding derives its
//! exception class and retryable flag from one exhaustive match rather than duplicating
//! the `Error`, `BranchErrorKind`, `PatchErrorKind`, and `ManagedErrorKind` tables.

use sparkles_core::branch::BranchErrorKind;
use sparkles_core::managed::ManagedErrorKind;
use sparkles_core::patch::PatchErrorKind;
use sparkles_core::{BudgetKind, Error};

/// Binding-independent category for a [`sparkles_core::Error`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorCategory {
    Io,
    SparqlSyntax,
    RdfSyntax,
    Timeout,
    Cancelled,
    BudgetExceeded,
    Unsupported,
    HistoryUnsupported,
    Invalid,
    Conflict,
    WriterBusy,
    PreconditionFailed,
    WriteRejected,
    GuardMissing,
    NotFound,
    HistoryGone,
    NotPermitted,
    Service,
    Corrupt,
    Poisoned,
    StorageFull,
    Locked,
    Backup,
    Internal,
}

/// Classify a [`sparkles_core::Error`] into its canonical [`ErrorCategory`].
pub fn category(error: &Error) -> ErrorCategory {
    match error {
        Error::Io(_) => ErrorCategory::Io,
        Error::SparqlSyntax(_) => ErrorCategory::SparqlSyntax,
        Error::RdfParse(_) => ErrorCategory::RdfSyntax,
        Error::Timeout => ErrorCategory::Timeout,
        Error::Cancelled => ErrorCategory::Cancelled,
        Error::BudgetExceeded(_) => ErrorCategory::BudgetExceeded,
        Error::Unsupported(_) | Error::TextUnavailable(_) => ErrorCategory::Unsupported,
        Error::HistoryUnsupported(_) => ErrorCategory::HistoryUnsupported,
        Error::Locked { .. } => ErrorCategory::Locked,
        Error::Invalid(_) => ErrorCategory::Invalid,
        Error::Corrupt(_) => ErrorCategory::Corrupt,
        Error::Service(_) => ErrorCategory::Service,
        Error::Poisoned => ErrorCategory::Poisoned,
        Error::NotFound(_) => ErrorCategory::NotFound,
        Error::HistoryGone(_) => ErrorCategory::HistoryGone,
        Error::Conflict(_) => ErrorCategory::Conflict,
        Error::PreconditionFailed(_) => ErrorCategory::PreconditionFailed,
        Error::WriterBusy => ErrorCategory::WriterBusy,
        Error::Rejected(_) | Error::GateFailed(_) => ErrorCategory::WriteRejected,
        Error::GuardMissing(_) | Error::GateMissing(_) => ErrorCategory::GuardMissing,
        Error::NotPermitted(_) => ErrorCategory::NotPermitted,
        Error::StorageFull(_) => ErrorCategory::StorageFull,
        Error::Branch(b) => match b.kind {
            BranchErrorKind::Invalid => ErrorCategory::Invalid,
            BranchErrorKind::Forbidden => ErrorCategory::NotPermitted,
            BranchErrorKind::NotFound | BranchErrorKind::Gone => ErrorCategory::NotFound,
            BranchErrorKind::Conflict => ErrorCategory::Conflict,
            BranchErrorKind::Unsupported => ErrorCategory::Unsupported,
        },
        Error::Patch(p) => match p.kind {
            PatchErrorKind::Syntax => ErrorCategory::RdfSyntax,
            PatchErrorKind::Term => ErrorCategory::Invalid,
            PatchErrorKind::PrevMismatch => ErrorCategory::Conflict,
        },
        Error::Managed(m) => managed_category(m.kind),
        Error::Component(c) if c.component == "memory" => {
            crate::agent_memory::error::error_category(c)
        }
        Error::Component(c) if c.component == "backup" => ErrorCategory::Backup,
        // A strict classification that would leave axioms out, matching OWL API behavior.
        Error::Component(c) if c.component == "classifier" => ErrorCategory::Unsupported,
        Error::Component(c) if c.component == "metric" => {
            match crate::stored::metric::status(&c.code) {
                409 => ErrorCategory::Conflict,
                _ => ErrorCategory::Invalid,
            }
        }
        Error::Component(c) if c.code == "invalid-manchester" => ErrorCategory::Invalid,
        Error::Component(c) => code_category(&c.code),
        Error::DryRun(_) | Error::ReadReplica { .. } | Error::Demoted | Error::Diverged(_) => {
            ErrorCategory::Internal
        }
    }
}

fn managed_category(kind: ManagedErrorKind) -> ErrorCategory {
    match kind {
        ManagedErrorKind::UnsupportedProfile => ErrorCategory::Unsupported,
        ManagedErrorKind::Unavailable | ManagedErrorKind::HoldsUnavailable => {
            ErrorCategory::Corrupt
        }
        ManagedErrorKind::EvidenceUnavailable => ErrorCategory::NotFound,
        ManagedErrorKind::IncompleteEvidence
        | ManagedErrorKind::UnanchoredEvidence
        | ManagedErrorKind::SpanMismatch
        | ManagedErrorKind::OriginNotReproduced => ErrorCategory::Invalid,
        ManagedErrorKind::Protected
        | ManagedErrorKind::HoldConflict
        | ManagedErrorKind::HoldsLimit
        | ManagedErrorKind::ImmutableRecordConflict
        | ManagedErrorKind::HeadChanged
        | ManagedErrorKind::IdempotencyConflict
        | ManagedErrorKind::AuthorityChanged
        | ManagedErrorKind::PolicyChanged
        | ManagedErrorKind::TargetChanged
        | ManagedErrorKind::DecisionSuperseded
        | ManagedErrorKind::TargetWithdrawn
        | ManagedErrorKind::EvidenceConflict
        | ManagedErrorKind::ProjectionUnavailable
        | ManagedErrorKind::IdentityConflict
        | ManagedErrorKind::ConfigurationHistoryInactive
        | ManagedErrorKind::LeaseLost
        | ManagedErrorKind::PublicationConflict
        | ManagedErrorKind::JobsOverloaded
        | ManagedErrorKind::JobsRecovering
        | ManagedErrorKind::EvidenceSettingsDrift
        | ManagedErrorKind::ViewGraph => ErrorCategory::Conflict,
    }
}

fn code_category(code: &str) -> ErrorCategory {
    match code {
        "not-found" | "no-such-graph" | "no-such-branch" => ErrorCategory::NotFound,
        "conflict" | "precondition-failed" | "superseded" => ErrorCategory::Conflict,
        "timeout" => ErrorCategory::Timeout,
        "cancelled" => ErrorCategory::Cancelled,
        "invalid" | "invalid-schema" | "invalid-name" => ErrorCategory::Invalid,
        "unsupported" | "classification-incomplete" => ErrorCategory::Unsupported,
        _ => ErrorCategory::Internal,
    }
}

/// Whether retrying the same request unchanged may succeed later.
pub fn is_retryable(error: &Error) -> bool {
    match error {
        Error::WriterBusy => true,
        Error::BudgetExceeded(b) => b.kind == BudgetKind::ServerMemory && b.requested <= b.limit,
        _ => false,
    }
}

/// Extension methods providing [`category`] and [`is_retryable`] on [`sparkles_core::Error`].
pub trait ErrorExt {
    fn category(&self) -> ErrorCategory;
    fn is_retryable(&self) -> bool;
}

impl ErrorExt for Error {
    fn category(&self) -> ErrorCategory {
        category(self)
    }

    fn is_retryable(&self) -> bool {
        is_retryable(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles_core::Budget;
    use sparkles_core::error::ComponentError;
    use sparkles_core::managed::ManagedError;
    use sparkles_core::patch::{PatchError, PatchErrorKind};

    #[test]
    fn classifies_patch_history_text_and_backup() {
        let make_patch = |kind| {
            Error::Patch(Box::new(PatchError {
                kind,
                message: "bad".into(),
                row: None,
                line: Some(1),
                column: None,
                offset: None,
                mismatch: None,
            }))
        };
        let patch_syntax = make_patch(PatchErrorKind::Syntax);
        assert_eq!(patch_syntax.category(), ErrorCategory::RdfSyntax);
        assert!(!patch_syntax.is_retryable());

        assert_eq!(
            make_patch(PatchErrorKind::Term).category(),
            ErrorCategory::Invalid
        );
        assert_eq!(
            make_patch(PatchErrorKind::PrevMismatch).category(),
            ErrorCategory::Conflict
        );

        assert_eq!(
            Error::HistoryUnsupported("no history".into()).category(),
            ErrorCategory::HistoryUnsupported
        );
        assert_eq!(
            Error::TextUnavailable("stale".into()).category(),
            ErrorCategory::Unsupported
        );

        let backup = Error::Component(Box::new(ComponentError::new(
            "backup",
            "repository-locked",
            "locked",
        )));
        assert_eq!(backup.category(), ErrorCategory::Backup);
    }

    #[test]
    fn classifies_every_managed_error_kind_and_retryability() {
        for kind in ManagedErrorKind::ALL {
            let err = Error::Managed(Box::new(ManagedError {
                kind,
                code: "code",
                message: "msg".into(),
            }));
            let cat = err.category();
            assert_ne!(cat, ErrorCategory::Internal, "{kind:?} should classify");
            assert!(!err.is_retryable());
        }

        assert!(Error::WriterBusy.is_retryable());
        assert_eq!(Error::WriterBusy.category(), ErrorCategory::WriterBusy);

        let retryable_budget = Error::BudgetExceeded(Budget {
            kind: BudgetKind::ServerMemory,
            limit: 100,
            requested: 80,
        });
        assert!(retryable_budget.is_retryable());

        let oversized_budget = Error::BudgetExceeded(Budget {
            kind: BudgetKind::ServerMemory,
            limit: 100,
            requested: 120,
        });
        assert!(!oversized_budget.is_retryable());

        let row_budget = Error::BudgetExceeded(Budget {
            kind: BudgetKind::Rows,
            limit: 10,
            requested: 11,
        });
        assert!(!row_budget.is_retryable());
    }
}
