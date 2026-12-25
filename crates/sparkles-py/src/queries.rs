//! Named, versioned, parameterized SPARQL queries.
use crate::{admin, errors::EngineResult, handles::handle};
use pyo3::prelude::*;
use pyo3::types::PyDict;
handle!(PyStoredQueries, "StoredQueries");
#[pymethods]
impl PyStoredQueries {
    #[pyo3(signature=(*,owner=None))]
    fn list<'py>(&self, py: Python<'py>, owner: Option<&str>) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(py, &py.detach(|| ds.queries().list_own(owner)))
    }
    #[pyo3(signature=(name,*,version=None,owner=None))]
    fn get<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        version: Option<u64>,
        owner: Option<&str>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(
            py,
            &py.detach(|| {
                ds.queries().get_visible(
                    name,
                    version,
                    sparkles::stored::Viewer::TRUSTED.with_owner(owner),
                )
            }),
        )
    }
    #[pyo3(signature=(name,*,owner=None))]
    fn versions<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        owner: Option<&str>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(
            py,
            &py.detach(|| {
                ds.queries()
                    .versions_visible(name, sparkles::stored::Viewer::TRUSTED.with_owner(owner))
            }),
        )
    }
    #[pyo3(signature=(name,query,*,parameters=None,description=None,results=None,mcp=true,author=None,message=None,if_version=None,kind="query",owner=None,preconditions=None,review=false,metric=None))]
    #[allow(clippy::too_many_arguments)]
    fn put<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        query: String,
        parameters: Option<&Bound<'py, PyAny>>,
        description: Option<String>,
        results: Option<String>,
        mcp: bool,
        author: Option<String>,
        message: Option<String>,
        if_version: Option<u64>,
        kind: &str,
        owner: Option<String>,
        preconditions: Option<&Bound<'py, PyAny>>,
        review: bool,
        metric: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.write(py)?;
        let def = sparkles::stored::Definition {
            query,
            parameters: parameters
                .map(|p| admin::from_py(p, "query parameters"))
                .transpose()?
                .unwrap_or_default(),
            description,
            results,
            mcp,
            questions: Vec::new(),
            language: Default::default(),
            operation_name: None,
            kind: serde_json::from_value(serde_json::json!(kind))
                .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?,
            visibility: if owner.is_some() {
                sparkles::stored::Visibility::Private
            } else {
                Default::default()
            },
            owner,
            preconditions: preconditions
                .map(|p| admin::from_py(p, "update preconditions"))
                .transpose()?
                .unwrap_or_default(),
            review,
            metric: metric
                .map(|m| admin::from_py(m, "metric"))
                .transpose()?,
        };
        let change = sparkles::stored::Change {
            author: author.clone(),
            message,
            if_version,
            dataset_commit: Some(ds.head_commit().seq),
        };
        let r = py.detach(|| ds.queries().put(name, def, change)).py(py)?;
        admin::to_py(
            py,
            &serde_json::json!({"stored":r.stored,"created":r.created,"changed":r.changed}),
        )
    }
    #[pyo3(signature=(name,*,if_version=None,owner=None))]
    fn delete(
        &self,
        py: Python<'_>,
        name: &str,
        if_version: Option<u64>,
        owner: Option<&str>,
    ) -> PyResult<bool> {
        let ds = self.write(py)?;
        py.detach(|| {
            ds.queries().delete_as(
                name,
                if_version,
                sparkles::stored::Viewer::TRUSTED.with_owner(owner),
            )
        })
        .py(py)
    }
    #[pyo3(signature=(name,params=None,*,version=None,owner=None,cancel=None,timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn update<'py>(
        &self,
        py: Python<'py>,
        name: String,
        params: Option<&Bound<'py, PyAny>>,
        version: Option<u64>,
        owner: Option<String>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.write(py)?;
        let params = params
            .map(|p| admin::from_py(p, "query parameters"))
            .transpose()?
            .unwrap_or_default();
        let extra = crate::interrupt::additional(cancel)?;
        let stats = crate::interrupt::controlled_write(py, cancel, None, timeout, move |ctl| {
            ctl.check()?;
            let stored = ds
                .queries()
                .get_visible(
                    &name,
                    version,
                    sparkles::stored::Viewer::TRUSTED.with_owner(owner.as_deref()),
                )
                .ok_or_else(|| sparkles::Error::NotFound(format!("no stored update '{name}'")))?;
            if stored.definition.kind != sparkles::stored::DefKind::Update {
                return Err(sparkles::Error::invalid("expected a stored update"));
            }
            ds.queries().update_stored(
                &name,
                &stored,
                &params,
                &sparkles::sparql::QueryOptions {
                    cancel: Some(ctl.cancel.flag()),
                    cancellation: extra,
                    deadline: ctl.deadline,
                    ..Default::default()
                },
            )
        })?;
        admin::to_py(
            py,
            &serde_json::json!({"inserted":stats.inserted,"deleted":stats.deleted,"commit":stats.commit}),
        )
    }
    #[pyo3(signature=(name,params=None,*,version=None,owner=None,progress=None,**query_kwargs))]
    #[allow(clippy::too_many_arguments)]
    fn run<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        params: Option<&Bound<'py, PyAny>>,
        version: Option<u64>,
        owner: Option<&str>,
        progress: Option<&Bound<'py, PyAny>>,
        query_kwargs: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let params = params
            .map(|p| admin::from_py(p, "query parameter values"))
            .transpose()?
            .unwrap_or_default();
        let (stored, bindings) = py
            .detach(|| {
                let stored = ds
                    .queries()
                    .get_visible(
                        name,
                        version,
                        sparkles::stored::Viewer::TRUSTED.with_owner(owner),
                    )
                    .ok_or_else(|| {
                        sparkles::Error::NotFound(format!("no stored query '{name}'"))
                    })?;
                let bindings = ds.queries().bind_stored(&stored, &params)?;
                Ok((stored, bindings))
            })
            .py(py)?;
        if stored.definition.kind == sparkles::stored::DefKind::Update {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "'{name}' is a stored update: run it with queries.update"
            )));
        }
        if stored.definition.metric.is_some() {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "'{name}' is a metric: run it over HTTP, MCP or the command line"
            )));
        }
        let kwargs = match query_kwargs {
            Some(d) => d.copy()?,
            None => PyDict::new(py),
        };
        let values = match kwargs.get_item("bindings")? {
            Some(d) if !d.is_none() => d.cast::<PyDict>()?.copy()?,
            _ => PyDict::new(py),
        };
        for (name, value) in &bindings.initial {
            values.set_item(name, crate::terms::term_to_py(py, value)?)?;
        }
        // a list parameter binds a list, which the query joins as one VALUES block
        for (name, terms) in &bindings.lists {
            let items = terms
                .iter()
                .map(|t| crate::terms::term_to_py(py, t))
                .collect::<PyResult<Vec<_>>>()?;
            values.set_item(name, pyo3::types::PyList::new(py, items)?)?;
        }
        kwargs.set_item("bindings", values)?;
        let token = kwargs.get_item("cancel")?;
        let timeout = kwargs
            .get_item("timeout")?
            .filter(|t| !t.is_none())
            .map(|t| t.extract::<f64>())
            .transpose()?;
        let owner = self.owner.clone_ref(py);
        let kwargs = kwargs.unbind();
        let result =
            crate::interrupt::controlled(py, token.as_ref(), progress, timeout, move |ctl| {
                ctl.progress.report(0.0, "running stored query");
                ctl.check()?;
                Ok(Python::attach(|py| -> PyResult<Py<PyAny>> {
                    let kwargs = kwargs.bind(py);
                    kwargs.set_item(
                        "cancel",
                        Py::new(
                            py,
                            crate::interrupt::PyCancelToken {
                                flag: ctl.cancel.flag(),
                                additional: None,
                            },
                        )?,
                    )?;
                    owner
                        .bind(py)
                        .call_method("query", (stored.definition.query,), Some(kwargs))
                        .map(Bound::unbind)
                }))
            })??;
        Ok(result.into_bound(py))
    }
}
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyStoredQueries>()?;
    Ok(())
}
