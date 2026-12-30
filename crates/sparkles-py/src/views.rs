//! Incremental views and live queries (spec F13).
use crate::{admin, errors::EngineResult, handles::handle};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};
use sparkles::incr::{LiveEvent, LiveQuery, LiveRow, ViewDef};
use std::sync::Arc;
use std::time::{Duration, Instant};

handle!(PyViews, "Views");

#[pymethods]
impl PyViews {
    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(py, &py.detach(|| ds.views().list()))
    }
    fn get<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(py, &py.detach(|| ds.views().get(name)))
    }
    /// Define or replace a view from `query`, or from a definition mapping with
    /// `definition`.
    #[pyo3(signature=(name, query=None, *, definition=None, principal=None, wait=None))]
    fn put<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        query: Option<String>,
        definition: Option<&Bound<'py, PyAny>>,
        principal: Option<String>,
        wait: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.write(py)?;
        let mut def: ViewDef = match (query, definition) {
            (Some(q), None) => ViewDef::table(q),
            (None, Some(d)) => admin::from_py(d, "view definition")?,
            _ => {
                return Err(pyo3::exceptions::PyValueError::new_err(
                    "give the query or a definition, not both",
                ));
            }
        };
        if principal.is_some() {
            def.principal = principal;
        }
        let wait = crate::interrupt::parse_deadline(wait)?;
        let info = py
            .detach(|| {
                let v = ds.views().put(name, def)?;
                match wait {
                    Some(s) => ds
                        .views()
                        .wait_built(name, s.saturating_duration_since(Instant::now())),
                    None => Ok(v),
                }
            })
            .py(py)?;
        admin::to_py(py, &info)
    }
    /// Remove a view, and with `drop_graph` also the triples a graph view wrote.
    #[pyo3(signature=(name, *, drop_graph=false))]
    fn delete(&self, py: Python<'_>, name: &str, drop_graph: bool) -> PyResult<bool> {
        let ds = self.write(py)?;
        py.detach(|| ds.views().delete_with(name, drop_graph))
            .py(py)
    }
    /// The graphs that views write or wrote, with whether each is marked undeclassified.
    fn graphs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(py, &py.detach(|| ds.views().graphs()).py(py)?)
    }
    /// Remove the mark of a graph that a view wrote without `declassify`.
    fn declassify_graph(&self, py: Python<'_>, graph: &str) -> PyResult<bool> {
        let ds = self.write(py)?;
        py.detach(|| ds.views().declassify_graph(graph)).py(py)
    }
    fn rebuild(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        let ds = self.write(py)?;
        py.detach(|| ds.views().rebuild(name)).py(py)
    }
    #[pyo3(signature=(name, timeout=60.0, *, cancel=None))]
    fn wait_built<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        timeout: f64,
        cancel: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let name = name.to_string();
        let deadline = crate::interrupt::parse_deadline(Some(timeout))?;
        let extra = crate::interrupt::additional(cancel)?;
        // Pass timeout=None to `interrupt::controlled` so deadline expiry preserves
        // `Ok(Building)` instead of converting it to `Error::Timeout`, while caller
        // cancellation and Ctrl-C still stop and raise.
        let v = crate::interrupt::controlled(py, cancel, None, None, move |ctl| {
            let ctl = sparkles::task::Control { deadline, ..ctl };
            wait_built_loop(&ctl, extra.as_ref(), Duration::from_millis(25), |wait| {
                ds.views().wait_built(&name, wait)
            })
        })?;
        admin::to_py(py, &v)
    }
    /// The rows of a view as `{"columns", "commit", "rows"}`, each row a tuple of terms
    /// (`None` for unbound) repeated by its multiplicity.
    fn read<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyDict>> {
        let ds = self.ds(py)?;
        let r = py.detach(|| ds.views().read(name)).py(py)?;
        let out = PyDict::new(py);
        out.set_item("columns", &r.columns)?;
        out.set_item("commit", r.commit)?;
        let rows = PyList::empty(py);
        for (terms, n) in &r.rows {
            let t = terms_tuple(py, terms)?;
            for _ in 0..(*n).max(0) {
                rows.append(&t)?;
            }
        }
        out.set_item("rows", rows)?;
        Ok(out)
    }
    fn explain<'py>(&self, py: Python<'py>, query: &str) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let (kind, plan) = py.detach(|| ds.views().explain(query)).py(py)?;
        admin::to_py(py, &serde_json::json!({ "kind": kind, "plan": plan }))
    }
}

fn terms_tuple<'py>(
    py: Python<'py>,
    terms: &[Option<oxrdf::Term>],
) -> PyResult<Bound<'py, PyTuple>> {
    let items: Vec<Bound<'py, PyAny>> = terms
        .iter()
        .map(|t| match t {
            Some(t) => crate::terms::term_to_py(py, t),
            None => Ok(py.None().into_bound(py)),
        })
        .collect::<PyResult<_>>()?;
    PyTuple::new(py, items)
}

fn rows_py<'py>(py: Python<'py>, rows: &[LiveRow]) -> PyResult<Bound<'py, PyList>> {
    let out = PyList::empty(py);
    for r in rows {
        out.append((terms_tuple(py, &r.terms)?, r.count))?;
    }
    Ok(out)
}

/// The positions of an ordered window's rows, parallel to the rows, or `None` for rows
/// without positions.
fn positions(rows: &[LiveRow]) -> Option<Vec<u64>> {
    if rows.is_empty() {
        return None;
    }
    rows.iter().map(|r| r.position).collect()
}

/// An event as a dict: `event` is `snapshot`, `reset`, `diff` or `error`.
fn event_py<'py>(py: Python<'py>, e: &LiveEvent) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    match e {
        LiveEvent::Snapshot {
            commit,
            vars,
            rows,
            value,
            reset,
        } => {
            d.set_item("event", if *reset { "reset" } else { "snapshot" })?;
            d.set_item("commit", commit)?;
            d.set_item("vars", vars.to_vec())?;
            match value {
                Some(v) => d.set_item("value", v)?,
                None => {
                    d.set_item("rows", rows_py(py, rows)?)?;
                    if let Some(p) = positions(rows) {
                        d.set_item("positions", p)?;
                    }
                }
            }
        }
        LiveEvent::Diff {
            commit,
            from,
            removed,
            added,
        } => {
            d.set_item("event", "diff")?;
            d.set_item("commit", commit)?;
            d.set_item("from", from)?;
            d.set_item("removed", rows_py(py, removed)?)?;
            d.set_item("added", rows_py(py, added)?)?;
            let (r, a) = (positions(removed), positions(added));
            if r.is_some() || a.is_some() {
                d.set_item("removed_positions", r.unwrap_or_default())?;
                d.set_item("added_positions", a.unwrap_or_default())?;
            }
        }
        LiveEvent::Value {
            commit,
            from,
            value,
        } => {
            d.set_item("event", "diff")?;
            d.set_item("commit", commit)?;
            d.set_item("from", from)?;
            d.set_item("value", value)?;
        }
        LiveEvent::Error { code, message } => {
            d.set_item("event", "error")?;
            d.set_item("code", code)?;
            d.set_item("message", message)?;
        }
    }
    Ok(d)
}

/// A live query: iterate it for its events. Each row is a tuple of terms with its
/// count. Iteration waits for the next event and ends with the subscription.
#[pyclass(frozen, module = "sparkles", name = "LiveQuery")]
pub struct PyLiveQuery {
    pub(crate) live: std::sync::Mutex<Option<Arc<LiveQuery>>>,
}

impl PyLiveQuery {
    fn get(&self) -> Option<Arc<LiveQuery>> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[pymethods]
impl PyLiveQuery {
    #[getter]
    fn vars(&self) -> Vec<String> {
        self.get().map(|l| l.vars().to_vec()).unwrap_or_default()
    }
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyDict>>> {
        let Some(live) = self.get() else {
            return Ok(None);
        };
        loop {
            // wait in slices, so that Ctrl-C reaches Python
            let e = py.detach(|| live.next_timeout(Duration::from_millis(200)));
            match e {
                Some(e) => return Ok(Some(event_py(py, &e)?)),
                None if live.is_closed() => return Ok(None),
                None => py.check_signals()?,
            }
        }
    }
    /// The next event, waiting at most `timeout` seconds; `None` when none arrived.
    #[pyo3(signature=(timeout=None))]
    fn next<'py>(
        &self,
        py: Python<'py>,
        timeout: Option<f64>,
    ) -> PyResult<Option<Bound<'py, PyDict>>> {
        let Some(live) = self.get() else {
            return Ok(None);
        };
        let e = match crate::interrupt::parse_deadline(timeout)? {
            Some(t) => py.detach(|| live.next_timeout(t.saturating_duration_since(Instant::now()))),
            None => return self.__next__(py),
        };
        e.map(|e| event_py(py, &e)).transpose()
    }
    /// End the subscription. A thread waiting in `next` returns `None`.
    fn close(&self) {
        let live = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(l) = live {
            l.close();
        }
    }
    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __exit__(
        &self,
        _t: Option<&Bound<'_, PyAny>>,
        _v: Option<&Bound<'_, PyAny>>,
        _tb: Option<&Bound<'_, PyAny>>,
    ) {
        self.close();
    }
}

/// Wait in short slices so cancellation stops waiting promptly without restarting the
/// overall deadline or returning prematurely while the view is still `Building`.
fn wait_built_loop(
    ctl: &sparkles::task::Control,
    extra: Option<&sparkles::task::Cancellation>,
    slice: Duration,
    mut wait_slice: impl FnMut(Duration) -> sparkles::Result<sparkles::incr::ViewInfo>,
) -> sparkles::Result<sparkles::incr::ViewInfo> {
    loop {
        ctl.cancel.check()?;
        if let Some(extra) = extra {
            extra.check()?;
        }
        let left = match ctl.deadline {
            Some(d) => d.saturating_duration_since(Instant::now()),
            None => slice,
        };
        match wait_slice(left.min(slice)) {
            Ok(info) => {
                if !matches!(info.state, sparkles::incr::ViewState::Building)
                    || ctl.deadline.is_some_and(|d| Instant::now() >= d)
                {
                    return Ok(info);
                }
                ctl.cancel.check()?;
                if let Some(extra) = extra {
                    extra.check()?;
                }
            }
            Err(sparkles::Error::Timeout) => {
                ctl.cancel.check()?;
                if let Some(extra) = extra {
                    extra.check()?;
                }
                if ctl.deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err(sparkles::Error::Timeout);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyViews>()?;
    m.add_class::<PyLiveQuery>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::incr::{ViewInfo, ViewState};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn info(state: ViewState) -> ViewInfo {
        ViewInfo {
            name: "v".into(),
            definition: ViewDef::table("SELECT * WHERE { ?s ?p ?o }"),
            state,
            commit: None,
            output_graph: None,
            output_commit: None,
            columns: vec![],
            rows: 0,
            state_bytes: 0,
            passes: 0,
            skipped: 0,
            pass_ms: 0.0,
            recompute_ms: 0.0,
            evaluation: None,
            evaluation_reason: None,
            plan: None,
        }
    }

    #[test]
    fn wait_built_loop_continues_while_building_until_current_or_deadline() {
        let ctl = sparkles::task::Control {
            deadline: Some(Instant::now() + Duration::from_secs(2)),
            ..sparkles::task::Control::default()
        };
        let mut calls = 0;
        let out = wait_built_loop(&ctl, None, Duration::from_millis(5), |_| {
            calls += 1;
            if calls < 3 {
                Ok(info(ViewState::Building))
            } else {
                Ok(info(ViewState::Current))
            }
        })
        .unwrap();
        assert_eq!(calls, 3);
        assert!(matches!(out.state, ViewState::Current));

        // A zero-time poll returns Building if the registry yielded a snapshot.
        let expired_ctl = sparkles::task::Control {
            deadline: Some(Instant::now()),
            ..sparkles::task::Control::default()
        };
        let mut expired_calls = 0;
        let out = wait_built_loop(&expired_ctl, None, Duration::from_millis(5), |wait| {
            expired_calls += 1;
            assert_eq!(wait, Duration::ZERO);
            Ok(info(ViewState::Building))
        })
        .unwrap();
        assert_eq!(expired_calls, 1);
        assert!(matches!(out.state, ViewState::Building));

        // A busy registry can leave the same poll without any snapshot.
        let err = wait_built_loop(&expired_ctl, None, Duration::from_millis(5), |_| {
            Err(sparkles::Error::Timeout)
        })
        .unwrap_err();
        assert!(matches!(err, sparkles::Error::Timeout));

        // Stops with Cancelled when an additional caller flag fires mid-wait.
        let caller = Arc::new(AtomicBool::new(false));
        let extra = sparkles::task::Cancellation::from_flags([caller.clone()]);
        let mut cancel_calls = 0;
        let err = wait_built_loop(&ctl, Some(&extra), Duration::from_millis(5), |_| {
            cancel_calls += 1;
            caller.store(true, Ordering::Relaxed);
            Ok(info(ViewState::Building))
        })
        .unwrap_err();
        assert_eq!(cancel_calls, 1);
        assert!(matches!(err, sparkles::Error::Cancelled));
    }
}
