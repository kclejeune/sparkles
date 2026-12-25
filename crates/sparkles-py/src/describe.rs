//! A Python callable as the DESCRIBE handler of one query. The engine calls it on the
//! query's thread, which runs without the GIL and takes it for the call alone.

use crate::interrupt;
use crate::terms::term_to_py;
use pyo3::prelude::*;
use pyo3::types::PyString;
use sparkles::sparql::describe::CallbackHandler;
use sparkles::sparql::extensions::{MAX_BATCH_BYTES, ScalarError};
use std::cell::Cell;

thread_local! {
    static IN_CALLBACK: Cell<bool> = const { Cell::new(false) };
    /// Whether the callback that runs on this thread asked for a transaction.
    static REFUSED: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread runs a callback of a query. A request made from one stays on this
/// thread, where the engine recognises and refuses the dataset the query reads. A
/// transaction runs its requests on another thread, so it refuses them itself.
pub fn in_callback() -> bool {
    IN_CALLBACK.get()
}

/// Why a callback's request on a transaction is refused.
pub const TRANSACTION: &str = "a DESCRIBE callback cannot use a transaction";

/// Record that the running callback asked for a transaction, which fails its query whatever
/// the callback makes of the refusal.
pub fn refuse_transaction() {
    REFUSED.set(true);
}

/// Marks the thread for the length of a callback, also when the callback unwinds. Holds
/// the marks of the callback around it.
struct Running {
    outer: bool,
    outer_refused: bool,
}

impl Running {
    fn enter() -> Self {
        Running {
            outer: IN_CALLBACK.replace(true),
            outer_refused: REFUSED.replace(false),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        IN_CALLBACK.set(self.outer);
        REFUSED.set(self.outer_refused);
    }
}

/// The handler that calls `callable` with each resource. The text it returns may use
/// `prefixes`, the prefixes of the query's own arguments.
pub fn handler(
    callable: &Bound<'_, PyAny>,
    prefixes: Vec<(String, String)>,
) -> sparkles::Result<CallbackHandler> {
    let callable = callable.clone().unbind();
    CallbackHandler::new("callback", prefixes, move |_, resource| {
        let _running = Running::enter();
        let answer =
            Python::try_attach(|py| call(callable.bind(py), resource)).unwrap_or_else(|| {
                Err(ScalarError::Execution(
                    "Python cannot run the DESCRIBE callback".into(),
                ))
            });
        if REFUSED.get() {
            return Err(ScalarError::Execution(TRANSACTION.into()));
        }
        answer
    })
}

fn call(callable: &Bound<'_, PyAny>, resource: &oxrdf::Term) -> Result<String, ScalarError> {
    let py = callable.py();
    let raised = |e: PyErr| {
        interrupt::keep_interrupt(py, &e);
        // The type alone: the exception's text comes from application code that would run
        // here, and may hold data the query's caller must not see.
        let name = e
            .get_type(py)
            .name()
            .map_or_else(|_| "an exception".to_owned(), |n| n.to_string());
        ScalarError::Execution(format!("the DESCRIBE callback raised {name}"))
    };
    let resource = term_to_py(py, resource).map_err(raised)?;
    let answer = callable.call1((resource,)).map_err(raised)?;
    let Ok(text) = answer.cast::<PyString>() else {
        return Err(ScalarError::Execution(
            "the DESCRIBE callback must return the text of a CONSTRUCT query as str".into(),
        ));
    };
    let text = text.to_str().map_err(raised)?;
    if text.len() as u64 > MAX_BATCH_BYTES {
        return Err(ScalarError::Execution(format!(
            "the DESCRIBE callback returned a query longer than {MAX_BATCH_BYTES} bytes"
        )));
    }
    Ok(text.to_owned())
}
