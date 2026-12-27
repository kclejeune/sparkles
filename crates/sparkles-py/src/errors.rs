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
    use sparkles::{Error as E, ErrorCategory as C, ErrorExt};
    // Python uses the non-suppressible permission guard for disabled SERVICE.
    let e = match e {
        E::NotPermitted(ref reason) if reason == "SERVICE requires the federate permission" => {
            E::Service("SERVICE is disabled".into())
        }
        other => other,
    };
    let msg = e.to_string();
    let code = e.code().to_owned();
    let retryable = e.is_retryable();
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
    if let E::BudgetExceeded(b) = e {
        let err = new_err(py, "BudgetExceededError", msg);
        let v = err.value(py);
        let _ = v.setattr("code", code);
        let _ = v.setattr("kind", b.kind.as_str());
        let _ = v.setattr("retryable", retryable);
        let _ = v.setattr("limit", b.limit);
        let _ = v.setattr("requested", b.requested);
        return err;
    }
    let class = match &e {
        E::Component(c) if c.component == "memory" => sparkles::agent_memory::error_class(c),
        E::Io(_) => match e {
            E::Io(io) => return PyErr::from(io),
            _ => unreachable!(),
        },
        _ => match e.category() {
            C::Io => unreachable!(),
            C::SparqlSyntax => "SparqlSyntaxError",
            C::RdfSyntax => "RdfSyntaxError",
            C::Timeout => "QueryTimeoutError",
            C::Cancelled => "CancelledError",
            C::BudgetExceeded => "BudgetExceededError",
            C::Unsupported | C::HistoryUnsupported => "UnsupportedError",
            C::Invalid => "InvalidInputError",
            C::Conflict | C::PreconditionFailed | C::WriterBusy => "ConflictError",
            C::WriteRejected | C::GuardMissing => "WriteRejectedError",
            C::NotFound | C::HistoryGone => "NotFoundError",
            C::NotPermitted => "PermissionDeniedError",
            C::Service => "ServiceError",
            C::Corrupt | C::Poisoned | C::StorageFull => "StorageError",
            C::Locked => "DatasetLockedError",
            C::Backup => "BackupError",
            C::Internal => "SparklesError",
            _ => "SparklesError",
        },
    };
    let err = new_err(py, class, msg);
    let _ = err.value(py).setattr("retryable", retryable);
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
