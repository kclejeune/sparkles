//! Materialized reasoning and RDFS on read.
use crate::interrupt;
use crate::{
    admin,
    errors::{EngineResult, invalid},
    handles::handle,
};
use pyo3::prelude::*;
handle!(PyReasoning, "Reasoning");
handle!(PyRdfsSetting, "RdfsSetting");
#[pymethods]
impl PyReasoning {
    /// The query-time policy, or None when no setting has been saved.
    fn query_setting<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        admin::to_py(py, &self.ds(py)?.query_reasoning())
    }

    /// Replace the dataset policy. None restores the binding defaults.
    fn set_query_setting(
        &self,
        py: Python<'_>,
        setting: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let ds = self.write(py)?;
        let setting = setting
            .map(|s| crate::inference::setting(admin::from_py(s, "query setting")?).py(py))
            .transpose()?;
        py.detach(|| ds.set_query_reasoning(setting)).py(py)
    }

    #[pyo3(signature=(*,include_inferred=None,inference=None))]
    fn effective<'py>(
        &self,
        py: Python<'py>,
        include_inferred: Option<bool>,
        inference: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let args = crate::dataset::QueryArgs {
            include_inferred,
            inference,
            ..Default::default()
        };
        let value = args
            .overrides()?
            .apply(&ds, include_inferred, &mut ds.query_options())
            .py(py)?;
        admin::to_py(py, &value)
    }

    #[getter]
    fn rdfs(&self, py: Python<'_>) -> PyRdfsSetting {
        PyRdfsSetting {
            owner: self.owner.clone_ref(py),
        }
    }
    fn status<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        admin::to_py(
            py,
            &py.detach(|| ds.reasoning().status())
                .map(|s| status_json(&s)),
        )
    }
    #[pyo3(signature=(profile="rdfs",*,rules=None,inputs=None,incremental=true,cancel=None,progress=None,timeout=None,max_inferred=None))]
    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        py: Python<'_>,
        profile: &str,
        rules: Option<String>,
        inputs: Option<&Bound<'_, PyAny>>,
        incremental: bool,
        cancel: Option<&Bound<'_, PyAny>>,
        progress: Option<&Bound<'_, PyAny>>,
        timeout: Option<f64>,
        max_inferred: Option<u64>,
    ) -> PyResult<crate::validate::PyReasonReport> {
        let ds = self.write(py)?;
        #[cfg(feature = "reasoning")]
        {
            let profile = match rules {
                Some(text) => {
                    sparkles_reasoner::parse_rules(&text)
                        .map_err(|e| crate::errors::syntax(py, e.to_string()))?;
                    sparkles_reasoner::Profile::Rules(text)
                }
                None => profile.parse().map_err(|e| invalid(py, format!("{e}")))?,
            };
            let req = sparkles::reasoning::ReasonRequest {
                profile,
                inputs: inputs
                    .map(|v| admin::from_py(v, "reasoning inputs"))
                    .transpose()?
                    .unwrap_or_default(),
                incremental,
                // 0 sets no limit
                max_inferred: max_inferred.map(|n| {
                    usize::try_from(n)
                        .ok()
                        .filter(|&n| n > 0)
                        .unwrap_or(usize::MAX)
                }),
                ..Default::default()
            };
            let r = interrupt::controlled(py, cancel, progress, timeout, move |ctl| {
                ds.reasoning().run_with(&req, &ctl)
            })?;
            Ok(r.report.into())
        }
        #[cfg(not(feature = "reasoning"))]
        {
            let _ = (
                ds,
                profile,
                rules,
                inputs,
                incremental,
                cancel,
                progress,
                timeout,
                max_inferred,
            );
            Err(crate::errors::new_err(
                py,
                "UnsupportedError",
                "reasoning feature is disabled",
            ))
        }
    }
    fn clear(&self, py: Python<'_>) -> PyResult<u64> {
        let ds = self.write(py)?;
        #[cfg(feature = "reasoning")]
        {
            py.detach(|| ds.reasoning().clear()).py(py)
        }
        #[cfg(not(feature = "reasoning"))]
        {
            let _ = ds;
            Err(crate::errors::new_err(
                py,
                "UnsupportedError",
                "reasoning feature is disabled",
            ))
        }
    }
    #[pyo3(signature=(*,checks=None,limit=100,include_inferred=false,graphs=None,justify=false,max_checks=500,max_memory=None,cancel=None,progress=None,timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn diagnostics<'py>(
        &self,
        py: Python<'py>,
        checks: Option<Vec<String>>,
        limit: usize,
        include_inferred: bool,
        graphs: Option<Vec<String>>,
        justify: bool,
        max_checks: usize,
        max_memory: Option<usize>,
        cancel: Option<&Bound<'py, PyAny>>,
        progress: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        #[cfg(feature = "reasoning")]
        {
            let r = interrupt::controlled(py, cancel, progress, timeout, move |ctl| {
                let opts = sparkles_reasoner::diagnostics::DiagnoseOptions {
                    checks: checks.unwrap_or_default(),
                    limit,
                    inferences: include_inferred,
                    graphs: graphs.unwrap_or_default(),
                    timeout: ctl
                        .deadline
                        .map(|d| d.saturating_duration_since(std::time::Instant::now())),
                    ..Default::default()
                };
                let report = if justify {
                    let supports = ds.reasoning().diagnostics_justified(
                        &opts,
                        &sparkles::reasoning::analysis::AnalysisOptions {
                            timeout: opts.timeout,
                            cancel: Some(ctl.cancel.flag()),
                            max_memory,
                            ..Default::default()
                        },
                        max_checks,
                    )?;
                    let mut report = supports.diagnostics.report.to_json();
                    supports.attach(&mut report);
                    report
                } else {
                    ds.reasoning().diagnostics(&opts)?.report.to_json()
                };
                ctl.check()?;
                ctl.progress.report(1.0, "diagnosed dataset");
                Ok(report)
            })?;
            admin::to_py(py, &r)
        }
        #[cfg(not(feature = "reasoning"))]
        {
            let _ = (
                ds,
                checks,
                limit,
                include_inferred,
                graphs,
                justify,
                max_checks,
                max_memory,
                cancel,
                progress,
                timeout,
            );
            Err(crate::errors::new_err(
                py,
                "UnsupportedError",
                "reasoning feature is disabled",
            ))
        }
    }
    /// Compare inferred additions and removals without writing. `options` accepts the
    /// public diff program, sample and memory controls.
    #[pyo3(signature=(from_state,to_state="head",*,options=None,cancel=None,timeout=None))]
    fn diff<'py>(
        &self,
        py: Python<'py>,
        from_state: String,
        to_state: &str,
        options: Option<&Bound<'py, PyAny>>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let mut request: serde_json::Value = options
            .map(|options| admin::from_py(options, "diff options"))
            .transpose()?
            .unwrap_or_else(|| serde_json::json!({}));
        if !request.is_object() {
            return Err(invalid(py, "diff options must be an object"));
        }
        request["from"] = from_state.into();
        request["to"] = to_state.into();
        #[cfg(feature = "reasoning")]
        {
            let value = interrupt::controlled(py, cancel, None, timeout, move |control| {
                let mut request = sparkles::reasoning::diff::DiffRequest::from_json(&request)?;
                request.analysis.timeout = match (
                    request.analysis.timeout,
                    control.deadline.map(|deadline| {
                        deadline.saturating_duration_since(std::time::Instant::now())
                    }),
                ) {
                    (Some(asked), Some(limit)) => Some(asked.min(limit)),
                    (asked, limit) => asked.or(limit),
                };
                request.analysis.cancel = Some(control.cancel.flag());
                let result = ds.reasoning().diff_admitted(&request)?;
                control.check()?;
                Ok(result.to_json())
            })?;
            admin::to_py(py, &value)
        }
        #[cfg(not(feature = "reasoning"))]
        {
            let _ = (ds, request, cancel, timeout);
            Err(crate::errors::new_err(
                py,
                "UnsupportedError",
                "reasoning feature is disabled",
            ))
        }
    }

    /// Find minimal asserted supports. `target` contains finding, class, or classes.
    #[pyo3(signature=(target,*,options=None,cancel=None,timeout=None))]
    fn justify<'py>(
        &self,
        py: Python<'py>,
        target: &Bound<'py, PyAny>,
        options: Option<&Bound<'py, PyAny>>,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let ds = self.ds(py)?;
        let target: serde_json::Value = admin::from_py(target, "justification target")?;
        let mut request: serde_json::Value = options
            .map(|options| admin::from_py(options, "justification options"))
            .transpose()?
            .unwrap_or_else(|| serde_json::json!({}));
        let object = request
            .as_object_mut()
            .ok_or_else(|| invalid(py, "justification options must be an object"))?;
        let target = target
            .as_object()
            .ok_or_else(|| invalid(py, "justification target must be an object"))?;
        object.extend(
            target
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
        #[cfg(feature = "reasoning")]
        {
            let value = interrupt::controlled(py, cancel, None, timeout, move |control| {
                let mut request =
                    sparkles::reasoning::justify::JustifyRequest::from_json(&request)?;
                request.analysis.timeout = match (
                    request.analysis.timeout,
                    control.deadline.map(|deadline| {
                        deadline.saturating_duration_since(std::time::Instant::now())
                    }),
                ) {
                    (Some(asked), Some(limit)) => Some(asked.min(limit)),
                    (asked, limit) => asked.or(limit),
                };
                request.analysis.cancel = Some(control.cancel.flag());
                let result = ds.reasoning().justify(&request)?;
                control.check()?;
                Ok(result.to_json())
            })?;
            admin::to_py(py, &value)
        }
        #[cfg(not(feature = "reasoning"))]
        {
            let _ = (ds, request, cancel, timeout);
            Err(crate::errors::new_err(
                py,
                "UnsupportedError",
                "reasoning feature is disabled",
            ))
        }
    }

    /// Why the dataset entails a triple, given in Turtle with the dataset's prefixes:
    /// the JSON answer of `POST /api/v1/datasets/{ds}/reasoning/explain`, with `entailed: false` when no
    /// derivation is found.
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature=(triple,*,mode="why",source=None,profile=None,max_trees=1,max_depth=32,max_missing=2,max_hypotheses=10,cancel=None,timeout=None))]
    fn explain<'py>(
        &self,
        py: Python<'py>,
        triple: String,
        mode: &str,
        source: Option<String>,
        profile: Option<String>,
        max_trees: usize,
        max_depth: u32,
        max_missing: usize,
        max_hypotheses: usize,
        cancel: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        use sparkles::reasoning::explain as ex;
        let ds = self.ds(py)?;
        let mode = mode.to_string();
        let r = interrupt::controlled(py, cancel, None, timeout, move |ctl| {
            let prefixes: Vec<(String, String)> = ds.prefixes().into_iter().collect();
            let triple = ex::triple_from_text(&triple, &prefixes)?;
            let term = ex::term_json;
            let request = serde_json::json!({"triple":{"s":term(&triple[0]),"p":term(&triple[1]),"o":term(&triple[2])},
                "mode":mode,"source":source,"profile":profile,"maxTrees":max_trees,"maxDepth":max_depth,
                "maxMissing":max_missing,"maxHypotheses":max_hypotheses});
            let (mut req, _, _) = ex::request_from_json(&request)?;
            req.timeout = ctl
                .deadline
                .map(|d| d.saturating_duration_since(std::time::Instant::now()));
            req.cancel = Some(ctl.cancel.flag());
            let e = ds.reasoning().explain(&req)?;
            ctl.check()?;
            Ok(ex::explanation_json(&e))
        })?;
        admin::to_py(py, &r)
    }
}
#[pymethods]
impl PyRdfsSetting {
    fn get<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        use sparkles::sparql::rdfs::SchemaSource;
        let ds = self.ds(py)?;
        let r = ds.reasoning().rdfs().get().map(|r| match &r.source {
            SchemaSource::Graph(g) => {
                serde_json::json!({"source":"graph","graph":g.as_deref().unwrap_or("default")})
            }
            SchemaSource::Fixed(_) => serde_json::json!({"source":"fixed"}),
        });
        admin::to_py(py, &r)
    }
    #[pyo3(signature=(schema=None,*,graph=None,format=None))]
    fn set(
        &self,
        py: Python<'_>,
        schema: Option<&Bound<'_, PyAny>>,
        graph: Option<&Bound<'_, PyAny>>,
        format: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        use sparkles::reasoning::rdfs::NewSchema;
        let ds = self.write(py)?;
        let source = match (schema, graph) {
            (Some(text), None) => {
                let src = crate::io::source_from_py(
                    py,
                    Some(text),
                    format,
                    None,
                    None,
                    None,
                    None,
                    false,
                )?;
                let tmp = sparkles::Dataset::memory();
                py.detach(|| tmp.load_sources_receipt(vec![src])).py(py)?;
                let triples = tmp
                    .quads(None, None, None, None)
                    .map(|q| q.map(|q| oxrdf::Triple::new(q.subject, q.predicate, q.object)))
                    .collect::<sparkles::Result<Vec<_>>>()
                    .py(py)?;
                NewSchema::Triples(triples)
            }
            (None, Some(graph)) => {
                let g =
                    if graph.is_none() || graph.extract::<String>().is_ok_and(|v| v == "default") {
                        "default".into()
                    } else {
                        crate::terms::iri_from_py(graph)?.into_string()
                    };
                NewSchema::Graph(g)
            }
            _ => return Err(invalid(py, "give schema or graph")),
        };
        py.detach(|| ds.reasoning().rdfs().set(source)).py(py)
    }
    fn reset(&self, py: Python<'_>) -> PyResult<()> {
        let ds = self.write(py)?;
        py.detach(|| ds.reasoning().rdfs().reset()).py(py)
    }
}
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyReasoning>()?;
    m.add_class::<PyRdfsSetting>()?;
    Ok(())
}

fn status_json(s: &sparkles::reasoning::ReasoningStatus) -> serde_json::Value {
    let mut j = serde_json::to_value(&s.record).expect("reasoning record serializes");
    j["head"] = s.head.into();
    j["stale"] = s.freshness.stale.into();
    j["commitsSince"] = serde_json::json!(s.freshness.commits_since);
    if let Some(reason) = &s.freshness.reason {
        j["staleReason"] = reason.clone().into();
    }
    j
}
