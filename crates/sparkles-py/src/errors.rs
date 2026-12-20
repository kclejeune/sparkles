//! Engine errors as Python exceptions. The classes live in `sparkles/_errors.py`, where
//! each can have a built-in exception as a second base.

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyModule, PyType};

static ERRORS: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

/// An exception of class `class` (a name in `sparkles._errors`) with `msg`.
pub fn new_err(py: Python<'_>, class: &str, msg: impl Into<String>) -> PyErr {
    let msg = msg.into();
    let module = ERRORS.get_or_try_init(py, || py.import("sparkles._errors").map(Bound::unbind));
    let ty = module.and_then(|m| {
        m.bind(py)
            .getattr(class)?
            .cast_into::<PyType>()
            .map_err(PyErr::from)
    });
    match ty {
        Ok(ty) => PyErr::from_type(ty, (msg,)),
        Err(e) => PyRuntimeError::new_err(format!("{msg} (and sparkles._errors failed: {e})")),
    }
}

/// `sparkles::Error` as the exception of §5 of the spec.
pub fn engine(py: Python<'_>, e: sparkles::Error) -> PyErr {
    use sparkles::Error as E;
    let msg = e.to_string();
    let code = e.code().to_owned();
    // Manchester text that does not read is invalid input, with the reason, the span in
    // UTF-16 code units and the candidates of an ambiguous name as attributes
    #[cfg(feature = "ontology")]
    if let E::Component(c) = &e
        && c.code == "invalid-manchester"
    {
        let err = new_err(py, "InvalidInputError", msg);
        let _ = err.value(py).setattr("code", code);
        if let Some(f) = c.source.as_ref().and_then(|s| {
            s.downcast_ref::<sparkles::handles::ontology::dl_query::ManchesterFailure>()
        }) {
            let j = f.json();
            let v = err.value(py);
            let _ = v.setattr("reason", j["reason"].as_str().unwrap_or(""));
            let _ = v.setattr("start", j["start"].as_u64().unwrap_or(0));
            let _ = v.setattr("end", j["end"].as_u64().unwrap_or(0));
            if let Ok(cands) = crate::admin::to_py(py, &j["candidates"]) {
                let _ = v.setattr("candidates", cands);
            }
        }
        return err;
    }
    if matches!(&e, E::Component(c) if c.component == "backup") {
        let err = new_err(py, "BackupError", msg);
        let _ = err.value(py).setattr("code", code);
        return err;
    }
    let busy = matches!(e, E::WriterBusy);
    let class = match e {
        E::Component(ref c) if c.component == "memory" => {
            sparkles_mcp::mcp::embedded::error_class(c)
        }
        E::Io(io) => return PyErr::from(io),
        E::SparqlSyntax(_) => "SparqlSyntaxError",
        E::RdfParse(_) => "RdfSyntaxError",
        E::Timeout => "QueryTimeoutError",
        E::Cancelled => "CancelledError",
        E::BudgetExceeded(b) => {
            let err = new_err(py, "BudgetExceededError", msg);
            let v = err.value(py);
            let _ = v.setattr("code", code);
            let _ = v.setattr("kind", b.kind.as_str());
            let _ = v.setattr(
                "retryable",
                b.kind == sparkles::BudgetKind::ServerMemory && b.requested <= b.limit,
            );
            let _ = v.setattr("limit", b.limit);
            let _ = v.setattr("requested", b.requested);
            return err;
        }
        E::Unsupported(_) => "UnsupportedError",
        E::Locked { .. } => "DatasetLockedError",
        E::Invalid(_) => "InvalidInputError",
        E::Corrupt(_) | E::Poisoned | E::StorageFull(_) => "StorageError",
        E::Service(_) => "ServiceError",
        E::NotFound(_) | E::HistoryGone(_) => "NotFoundError",
        E::HistoryUnsupported(_) => "UnsupportedError",
        E::Conflict(_) | E::PreconditionFailed(_) | E::WriterBusy => "ConflictError",
        E::Rejected(_) | E::GuardMissing(_) | E::GateFailed(_) | E::GateMissing(_) => {
            "WriteRejectedError"
        }
        E::NotPermitted(_) => "PermissionDeniedError",
        E::Branch(ref b) => match b.kind {
            sparkles::branch::BranchErrorKind::Invalid => "InvalidInputError",
            sparkles::branch::BranchErrorKind::Forbidden => "PermissionDeniedError",
            sparkles::branch::BranchErrorKind::NotFound
            | sparkles::branch::BranchErrorKind::Gone => "NotFoundError",
            sparkles::branch::BranchErrorKind::Conflict => "ConflictError",
            sparkles::branch::BranchErrorKind::Unsupported => "UnsupportedError",
        },
        E::Patch(ref p) => match p.kind {
            sparkles::patch::PatchErrorKind::Syntax => "RdfSyntaxError",
            sparkles::patch::PatchErrorKind::Term => "InvalidInputError",
            sparkles::patch::PatchErrorKind::PrevMismatch => "ConflictError",
        },
        E::Managed(ref m) => {
            use sparkles::managed::ManagedErrorKind as K;
            match m.kind {
                K::UnsupportedProfile => "UnsupportedError",
                K::Unavailable | K::HoldsUnavailable => "StorageError",
                K::EvidenceUnavailable => "NotFoundError",
                K::IncompleteEvidence
                | K::UnanchoredEvidence
                | K::SpanMismatch
                | K::OriginNotReproduced => "InvalidInputError",
                K::Protected
                | K::HoldConflict
                | K::HoldsLimit
                | K::ImmutableRecordConflict
                | K::HeadChanged
                | K::IdempotencyConflict
                | K::AuthorityChanged
                | K::PolicyChanged
                | K::TargetChanged
                | K::DecisionSuperseded
                | K::TargetWithdrawn
                | K::EvidenceConflict
                | K::ProjectionUnavailable
                | K::IdentityConflict
                | K::ConfigurationHistoryInactive
                | K::LeaseLost
                | K::PublicationConflict
                | K::JobsOverloaded
                | K::JobsRecovering
                | K::EvidenceSettingsDrift => "ConflictError",
            }
        }
        _ => match code.as_str() {
            "not-found" | "no-such-graph" | "no-such-branch" => "NotFoundError",
            "conflict" | "precondition-failed" | "superseded" => "ConflictError",
            "timeout" => "QueryTimeoutError",
            "cancelled" => "CancelledError",
            "invalid" | "invalid-schema" | "invalid-name" => "InvalidInputError",
            "unsupported" | "classification-incomplete" => "UnsupportedError",
            _ => "SparklesError",
        },
    };
    let err = new_err(py, class, msg);
    let _ = err.value(py).setattr("retryable", busy);
    let _ = err.value(py).setattr("code", code);
    err
}

/// A method of a feature this build left out.
#[cfg(not(all(feature = "reasoning", feature = "shacl", feature = "shex")))]
pub fn missing_feature(py: Python<'_>, feature: &str) -> PyErr {
    new_err(
        py,
        "UnsupportedError",
        format!("this build of sparkles has no `{feature}` feature"),
    )
}

pub fn invalid(py: Python<'_>, msg: impl Into<String>) -> PyErr {
    new_err(py, "InvalidInputError", msg)
}

#[cfg(any(feature = "reasoning", feature = "shacl", feature = "shex"))]
pub fn syntax(py: Python<'_>, msg: impl Into<String>) -> PyErr {
    new_err(py, "RdfSyntaxError", msg)
}

/// Extension trait: `result.py(py)?` maps an engine error.
pub trait EngineResult<T> {
    fn py(self, py: Python<'_>) -> PyResult<T>;
}

impl<T> EngineResult<T> for sparkles::Result<T> {
    fn py(self, py: Python<'_>) -> PyResult<T> {
        self.map_err(|e| engine(py, e))
    }
}
