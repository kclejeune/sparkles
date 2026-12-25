//! Graph algorithms: runs of PageRank, communities, similarity and embeddings, and the
//! dataset's named projections.
use crate::projection_export::PyProjectionExport;
use crate::{admin, errors::EngineResult, handles::handle};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use sparkles::sparql::QueryOptions;
use sparkles::sparql::algoexport::ExportRequest;
use sparkles::sparql::algorun::AlgoRequest;
use sparkles::store::Snapshot;
use std::sync::Arc;

handle!(PyAlgorithms, "Algorithms");
handle!(PyProjections, "Projections");

pub(crate) fn parse_request(request: &Bound<'_, PyAny>) -> PyResult<AlgoRequest> {
    let v: serde_json::Value = admin::from_py(request, "algorithm request")?;
    AlgoRequest::from_json(v).map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}

pub(crate) fn stats_to_py<'py>(
    py: Python<'py>,
    text: sparkles::sparql::output::OwnedText,
) -> PyResult<Bound<'py, PyAny>> {
    let value: serde_json::Value = serde_json::from_str(text.as_str())
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
    admin::to_py(py, &value)
}

/// Run `f` on the state and with the query options that `args` name, so that a signal or
/// the caller's token stops it.
fn controlled_read<T: Send + 'static>(
    py: Python<'_>,
    ds: sparkles::Dataset,
    args: &crate::dataset::QueryArgs<'_>,
    f: impl Fn(&sparkles::Dataset, Arc<Snapshot>, &QueryOptions) -> sparkles::Result<T>
    + Send
    + Sync
    + 'static,
) -> PyResult<T> {
    let (mut opts, at) = crate::dataset::query_options(args)?;
    crate::dataset::apply_defaults(py, &ds, &mut opts, args)?;
    if at.is_some() {
        // Resolving even a named snapshot fences the writer. Check the Python
        // owner here, before run_again can hand the call to another thread.
        crate::dataset::check_transaction(py, &ds)?;
    }
    let token = args.cancel.as_ref().and(opts.cancel.clone());
    crate::interrupt::run_again(py, token, move |flag| {
        let mut opts = opts.clone();
        opts.cancel = Some(flag);
        let snap = match &at {
            None => ds.snapshot(),
            Some(at) => {
                let prep = sparkles::access::Preparation::for_request(&opts)?;
                let snap = ds.store().snapshot_at_controlled(at, &prep)?;
                opts.max_memory_bytes = opts
                    .max_memory_bytes
                    .map(|cap| cap.saturating_sub(prep.used()));
                snap
            }
        };
        f(&ds, snap, &opts)
    })
}

#[pymethods]
impl PyAlgorithms {
    /// The named projections.
    #[getter]
    fn projections(&self, py: Python<'_>) -> PyProjections {
        PyProjections {
            owner: self.owner.clone_ref(py),
        }
    }

    /// The SPARQL query that a request without `write` stands for.
    #[pyo3(signature=(request,*,summary=false))]
    fn query_text(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        summary: bool,
    ) -> PyResult<String> {
        let ds = self.ds(py)?;
        let req = parse_request(request)?;
        py.detach(|| ds.algorithms().query_text(&req, summary))
            .py(py)
    }

    /// Run a request without `write` and return the result of its query. The keyword
    /// arguments are those of `Dataset.query`.
    #[pyo3(signature=(request,**query_kwargs))]
    fn run<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        query_kwargs: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let text = self.query_text(py, request, false)?;
        self.owner
            .bind(py)
            .call_method("query", (text,), query_kwargs)
    }

    /// The statistics of a run as a dict (nodes, edges, iterations, …).
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(request,*,at=None,include_inferred=None,inference=None,timeout=None,max_memory_bytes=None,cancel=None))]
    fn stats<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        at: Option<Bound<'py, PyAny>>,
        include_inferred: Option<bool>,
        inference: Option<Bound<'py, PyAny>>,
        timeout: Option<f64>,
        max_memory_bytes: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = crate::dataset::QueryArgs {
            at,
            include_inferred,
            inference,
            timeout,
            max_memory_bytes,
            cancel,
            ..Default::default()
        };
        let ds = self.ds(py)?;
        let req = parse_request(request)?;
        let text = controlled_read(py, ds, &args, move |ds, snap, opts| {
            ds.algorithms().stats_of(snap, &req, opts)
        })?;
        stats_to_py(py, text)
    }

    /// Read a projection, a name or a definition, for export as Arrow tables of its nodes
    /// and its edges. The keyword arguments are those of `stats`, and `graph` names the
    /// graph to read in place of the default graph.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(projection=None,*,graph=None,at=None,include_inferred=None,inference=None,timeout=None,max_memory_bytes=None,cancel=None))]
    fn export_projection<'py>(
        &self,
        py: Python<'py>,
        projection: Option<&Bound<'py, PyAny>>,
        graph: Option<String>,
        at: Option<Bound<'py, PyAny>>,
        include_inferred: Option<bool>,
        inference: Option<Bound<'py, PyAny>>,
        timeout: Option<f64>,
        max_memory_bytes: Option<u64>,
        cancel: Option<Bound<'py, PyAny>>,
    ) -> PyResult<PyProjectionExport> {
        let mut request = serde_json::Map::new();
        if let Some(p) = projection {
            request.insert("projection".into(), admin::from_py(p, "projection")?);
        }
        request.extend(graph.map(|g| ("graph".to_string(), g.into())));
        let req = ExportRequest::from_json(request.into())
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let args = crate::dataset::QueryArgs {
            at,
            include_inferred,
            inference,
            timeout,
            max_memory_bytes,
            cancel,
            ..Default::default()
        };
        let ds = self.ds(py)?;
        controlled_read(py, ds, &args, move |ds, snap, opts| {
            PyProjectionExport::new(ds.algorithms().export_of(snap, &req, opts)?)
        })
    }

    /// Run a request with `write` and write its results to the graph in batched commits.
    /// Returns the run's report.
    #[pyo3(signature=(request,*,author=None,cancel=None,progress=None,timeout=None))]
    fn run_write<'py>(
        &self,
        py: Python<'py>,
        request: &Bound<'py, PyAny>,
        author: Option<String>,
        cancel: Option<&Bound<'py, PyAny>>,
        progress: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.write(py)?;
        let req = parse_request(request)?;
        let opts = QueryOptions {
            cancellation: crate::interrupt::additional(cancel)?,
            ..Default::default()
        };
        let report =
            crate::interrupt::controlled_write(py, cancel, progress, timeout, move |ctl| {
                ds.algorithms()
                    .run_write(&req, &opts, author.map(Into::into), &ctl)
            })?;
        admin::to_py(py, &report)
    }
}

#[pymethods]
impl PyProjections {
    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let list: Vec<_> = py
            .detach(|| ds.algorithms().projections().list())
            .into_iter()
            .map(|(name, s)| serde_json::json!({"name": name, "stored": s}))
            .collect();
        admin::to_py(py, &list)
    }

    fn get<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(py, &py.detach(|| ds.algorithms().projections().get(name)))
    }

    #[pyo3(signature=(name,definition,*,author=None,if_revision=None))]
    fn put<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        definition: &Bound<'py, PyAny>,
        author: Option<String>,
        if_revision: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.write(py)?;
        let v: serde_json::Value = admin::from_py(definition, "projection definition")?;
        let def = sparkles::algo::catalog::ProjectionDef::from_json(v)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let (stored, created) = py
            .detach(|| {
                ds.algorithms()
                    .projections()
                    .put(name, def, author, if_revision)
            })
            .py(py)?;
        admin::to_py(
            py,
            &serde_json::json!({"stored": stored, "created": created}),
        )
    }

    #[pyo3(signature=(name,*,if_revision=None))]
    fn delete(&self, py: Python<'_>, name: &str, if_revision: Option<u64>) -> PyResult<bool> {
        let ds = self.write(py)?;
        py.detach(|| ds.algorithms().projections().delete(name, if_revision))
            .py(py)
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyAlgorithms>()?;
    m.add_class::<PyProjections>()?;
    Ok(())
}
