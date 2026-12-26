//! Write previews (dry runs): `dryRun=true` or `Sparkles-Dry-Run: true` on an update, a
//! Graph Store write or an upload runs the write up to its commit and answers with what
//! the commit would be (see `docs/specs/C15-write-previews.md`). The write handlers catch
//! [`Error::DryRun`] before they map errors, and answer with [`Request::respond`].

use super::*;
use sparkles::preview::{DryRun, Outcome, Preview};

#[cfg(feature = "reasoning")]
pub(super) use sparkles_runtime::http::dry_run_ctx::max_memory;
#[cfg(any(test, feature = "reasoning"))]
pub use sparkles_runtime::http::dry_run_ctx::{ANALYSIS_JSON_CONTROLS, ANALYSIS_TEXT_CONTROLS};
pub use sparkles_runtime::http::dry_run_ctx::{
    Format, SPARKLES_DRY_RUN, SPARKLES_DRY_RUN_OUTCOME, flag, format, parse,
};

/// What a dry-run request asked for, for its response.
#[derive(Clone)]
pub(super) struct Request {
    format: Format,
    /// the changed quads to list in JSON
    changes: usize,
    /// the caller's grants cover only some graphs
    pub(super) restricted: bool,
    /// `--max-export-mb`
    max_bytes: Option<u64>,
    #[cfg(feature = "reasoning")]
    entailments: Option<sparkles::reasoning::analysis::AnalysisOptions>,
    #[cfg(feature = "reasoning")]
    analysis_deadline: Option<std::time::Instant>,
    #[cfg(feature = "reasoning")]
    max_result_bytes: Option<u64>,
    #[cfg(feature = "reasoning")]
    sample_limit: usize,
}

impl Request {
    pub(super) fn new(st: &AppState, headers: &HeaderMap, dr: &DryRun, restricted: bool) -> Self {
        Request {
            format: format(headers),
            changes: dr.changes,
            restricted,
            max_bytes: st.limits.max_export_bytes,
            #[cfg(feature = "reasoning")]
            entailments: None,
            #[cfg(feature = "reasoning")]
            analysis_deadline: None,
            #[cfg(feature = "reasoning")]
            max_result_bytes: st.limits.max_result_bytes,
            #[cfg(feature = "reasoning")]
            sample_limit: st.limits.max_rows.min(100),
        }
    }

    /// Bind analysis to the caller's read grants and the write request's controls.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn for_write(
        st: &AppState,
        headers: &HeaderMap,
        params: &Params,
        dr: &DryRun,
        restricted: bool,
        principal: Option<&Principal>,
        ds: &Dataset,
        write: &sparkles::guard::WriteOptions,
    ) -> ApiResult<Self> {
        let request = Self::new(st, headers, dr, restricted);
        if !dr.retain_states {
            return Ok(request);
        }
        #[cfg(not(feature = "reasoning"))]
        {
            let _ = (params, principal, ds, write);
            Err(err(
                StatusCode::NOT_IMPLEMENTED,
                "built without the reasoning feature",
            ))
        }
        #[cfg(feature = "reasoning")]
        {
            let mut request = request;
            let mut value = serde_json::Map::new();
            for &key in ANALYSIS_TEXT_CONTROLS {
                if let Some(text) = params.get(key) {
                    value.insert(key.into(), text.into());
                }
            }
            for &key in ANALYSIS_JSON_CONTROLS {
                if let Some(text) = params.get(key) {
                    value.insert(
                        key.into(),
                        serde_json::from_str(text).map_err(|error| {
                            err(StatusCode::BAD_REQUEST, format!("invalid {key}: {error}"))
                        })?,
                    );
                }
            }
            let mut analysis =
                sparkles::reasoning::analysis::AnalysisOptions::from_json(&J::Object(value))
                    .map_err(|error| err(StatusCode::BAD_REQUEST, error.to_string()))?;
            let local = Principal::local();
            let principal = principal.unwrap_or(&local);
            branches::check(
                principal,
                &ds.name,
                &ds.store.branch_name(),
                sparkles_runtime::auth::Level::Read,
                Some(sparkles_runtime::auth::Endpoint::Query),
            )?;
            super::entailments::options(
                st,
                principal,
                &sparkles_runtime::auth::on_branch(&ds.name, &ds.store.branch_name()),
                &mut analysis,
            );
            analysis.cancel = write.cancel.clone();
            let deadline = analysis
                .timeout
                .and_then(|timeout| std::time::Instant::now().checked_add(timeout));
            request.analysis_deadline = match (deadline, write.deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            request.entailments = Some(analysis);
            Ok(request)
        }
    }

    /// Start the analysis clock with execution after a streamed body has arrived.
    pub(super) fn started(self, write: &sparkles::guard::WriteOptions) -> Self {
        #[cfg(feature = "reasoning")]
        {
            let mut request = self;
            if let Some(analysis) = &mut request.entailments {
                analysis.cancel = write.cancel.clone();
                let deadline = analysis
                    .timeout
                    .and_then(|timeout| std::time::Instant::now().checked_add(timeout));
                request.analysis_deadline = match (deadline, write.deadline) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            request
        }
        #[cfg(not(feature = "reasoning"))]
        {
            let _ = write;
            self
        }
    }

    pub(super) fn unchanged_entailments(&self, ds: &Dataset, commit: u64) -> ApiResult<J> {
        #[cfg(feature = "reasoning")]
        if let Some(analysis) = &self.entailments {
            let mut request =
                sparkles::reasoning::diff::DiffRequest::new(commit.to_string(), commit.to_string());
            request.analysis = analysis.clone();
            request.sample_limit = self.sample_limit;
            request.analysis.timeout = self
                .analysis_deadline
                .map(|deadline| deadline.saturating_duration_since(std::time::Instant::now()));
            let document = ds.dataset.reasoning().diff_admitted(&request)?.to_json();
            if let Some(limit) = self.max_result_bytes {
                let size = serde_json::to_vec(&document).unwrap().len() as u64;
                if size > limit {
                    return Err(Error::BudgetExceeded(sparkles::Budget {
                        kind: BudgetKind::ResultBytes,
                        limit,
                        requested: size,
                    })
                    .into());
                }
            }
            return Ok(document);
        }
        let _ = (ds, commit);
        Ok(J::Null)
    }

    pub(super) fn json_checked(&self, ds: &Dataset, preview: &Preview) -> ApiResult<J> {
        let doc = self.json(ds, preview);
        #[cfg(feature = "reasoning")]
        {
            let mut doc = doc;
            if let Some(analysis) = &self.entailments {
                if preview.states.is_some() {
                    let mut request =
                        sparkles::reasoning::diff::DiffRequest::new("before", "after");
                    request.analysis = analysis.clone();
                    request.sample_limit = self.sample_limit;
                    request.analysis.timeout = self.analysis_deadline.map(|deadline| {
                        deadline.saturating_duration_since(std::time::Instant::now())
                    });
                    doc["entailments"] = ds
                        .dataset
                        .reasoning()
                        .diff_preview_admitted(preview, &request)?
                        .to_json();
                } else {
                    doc["entailments"] = J::Null;
                    doc["entailmentsUnavailable"] = json!(format!(
                        "the {} preview has no candidate state",
                        preview.outcome().name()
                    ));
                }
                if let Some(limit) = self.max_result_bytes {
                    let size = serde_json::to_vec(&doc).unwrap().len() as u64;
                    if size > limit {
                        return Err(Error::BudgetExceeded(sparkles::Budget {
                            kind: BudgetKind::ResultBytes,
                            limit,
                            requested: size,
                        })
                        .into());
                    }
                }
            }
            Ok(doc)
        }
        #[cfg(not(feature = "reasoning"))]
        {
            Ok(doc)
        }
    }

    /// The response to a dry run: the status the write would get, the preview as JSON
    /// (or as an RDF Patch of a write that would succeed), and the dry-run headers.
    pub(super) fn respond(&self, ds: &Dataset, p: &Preview) -> Response {
        let outcome = p.outcome();
        let status = match outcome {
            Outcome::Commit | Outcome::NoChange => StatusCode::OK,
            Outcome::PreconditionFailed => StatusCode::PRECONDITION_FAILED,
            Outcome::Rejected => StatusCode::UNPROCESSABLE_ENTITY,
            Outcome::StorageRefused => StatusCode::INSUFFICIENT_STORAGE,
        };
        let succeeds = matches!(outcome, Outcome::Commit | Outcome::NoChange);
        let resp = match self.format {
            Format::Patch(_) | Format::PatchBinary if succeeds => match self.patch(ds, p) {
                Ok(r) => r,
                Err(e) => return e.into_response(),
            },
            _ => match self.json_checked(ds, p) {
                Ok(doc) => (
                    status,
                    [(header::CONTENT_TYPE, "application/json")],
                    doc.to_string(),
                )
                    .into_response(),
                Err(error) => return error.into_response(),
            },
        };
        let mut resp = with_commit(resp, ds, p.head.seq);
        let h = resp.headers_mut();
        h.insert(SPARKLES_DRY_RUN, header::HeaderValue::from_static("true"));
        h.insert(
            SPARKLES_DRY_RUN_OUTCOME,
            header::HeaderValue::from_static(outcome.name()),
        );
        let validation = p.validation.as_deref().filter(|_| !self.restricted);
        let report = RequestReport {
            rows: Some(p.graphs.iter().map(|g| g.inserted + g.deleted).sum()),
            ..Default::default()
        };
        report.attach(validation::with_validation(resp, validation))
    }

    /// The whole net change as an RDF Patch from the head to the state after the write.
    fn patch(&self, ds: &Dataset, p: &Preview) -> ApiResult {
        let id = ds.store.dataset_id();
        let to = p.commit.as_ref().unwrap_or(&p.head).seq;
        let binary = self.format == Format::PatchBinary;
        let mut pw = sparkles::patch::PatchWriter::new(Vec::new(), binary);
        let io = |e: std::io::Error| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        pw.header("id", &sparkles::patch::commit_iri(id, to))
            .map_err(io)?;
        pw.header("prev", &sparkles::patch::commit_iri(id, p.head.seq))
            .map_err(io)?;
        pw.begin().map_err(io)?;
        for (op, q) in &p.changes {
            pw.change(*op, q).map_err(io)?;
        }
        pw.commit().map_err(io)?;
        let body = pw.into_inner();
        if let Some(max) = self.max_bytes
            && body.len() as u64 > max
        {
            return Err(Error::BudgetExceeded(sparkles::Budget {
                kind: BudgetKind::ResultBytes,
                limit: max,
                requested: body.len() as u64,
            })
            .into());
        }
        let ct = match self.format {
            Format::Patch(t) => format!("{t}; charset=utf-8"),
            _ => sparkles::patch::MEDIA_TYPE_BINARY.to_string(),
        };
        Ok(([(header::CONTENT_TYPE, ct)], body).into_response())
    }

    /// The preview as JSON (see the spec, §2.3).
    pub(super) fn json(&self, ds: &Dataset, p: &Preview) -> J {
        preview_json(
            &ds.name,
            ds.store.owner_dataset_id(),
            &ds.store,
            p,
            self.changes,
            self.restricted,
        )
    }
}

/// The C15 preview document. HTTP applies graph-grant redaction when needed.
pub fn preview_json(
    dataset: &str,
    dataset_id: uuid::Uuid,
    store: &sparkles::store::Store,
    p: &Preview,
    changes: usize,
    restricted: bool,
) -> J {
    let outcome = p.outcome();
    let would = p.commit.is_some();
    let commit = match &p.commit {
        Some(c) => {
            let note = sparkles::annotations::Annotation {
                message: p.message.clone(),
                digest: None,
            };
            let mut j = json!(sparkles::commit::AnnotatedCommit {
                commit: c,
                annotation: Some(&note),
            });
            // only known when the commit is made
            if let Some(m) = j.as_object_mut() {
                m.remove("timestamp");
            }
            j
        }
        None => {
            let note = store.annotation(p.head.seq);
            json!(sparkles::commit::AnnotatedCommit {
                commit: &p.head,
                annotation: note.as_ref(),
            })
        }
    };
    let mut commit = commit;
    if restricted {
        redact_commit_json(&mut commit);
    }
    let graphs: Vec<J> = p
        .graphs
        .iter()
        .map(|g| {
            let name = match &g.graph {
                oxrdf::GraphName::DefaultGraph => J::Null,
                oxrdf::GraphName::NamedNode(n) => json!(n.as_str()),
                oxrdf::GraphName::BlankNode(b) => json!(b.to_string()),
            };
            json!({ "graph": name, "inserted": g.inserted, "deleted": g.deleted })
        })
        .collect();
    let mut doc = json!({
        "dryRun": true,
        "dataset": dataset,
        "datasetId": dataset_id,
        "branch": store.branch_name(),
        "branchId": p.branch_id,
        "committed": false,
        "wouldCommit": would,
        "outcome": outcome.name(),
        "head": p.head.seq,
        "commit": commit,
        "graphs": graphs,
    });
    if let Some(total) = p.changes_total.filter(|_| changes > 0) {
        let quads: Vec<J> = p
            .changes
            .iter()
            .take(changes)
            .map(|(op, q)| diff::quad_json(*op, q))
            .collect();
        doc["changes"] = json!({
            "total": total,
            "limit": changes,
            "truncated": (quads.len() as u64) < total,
            "quads": quads,
        });
    }
    if let Some(v) = p.validation.as_deref().filter(|_| !restricted) {
        let mut v = serde_json::to_value(v).unwrap_or(J::Null);
        if p.rejected() {
            v["head"] = json!(p.head.seq);
            v["kind"] = json!(p.kind.name());
        }
        doc["validation"] = v;
    }
    if let Some(pre) = &p.precondition {
        doc["precondition"] = match pre {
            Ok(()) => json!({ "status": "passed" }),
            Err(m) => json!({ "status": "failed", "error": m }),
        };
    }
    let s = &p.storage;
    let mut storage = json!({
        "status": if s.refused.is_some() { "refused" } else { "fits" },
    });
    if !restricted {
        for (k, v) in [
            ("limit", s.limit),
            ("used", s.used),
            ("projected", s.projected),
        ] {
            if let Some(v) = v {
                storage[k] = json!(v);
            }
        }
    }
    match &s.refused {
        Some(Error::BudgetExceeded(b)) => {
            storage["budget"] = json!(b.kind);
            storage["error"] = json!(s.refused.as_ref().unwrap().to_string());
        }
        Some(e) => {
            storage["code"] = json!("storage-full");
            storage["error"] = json!(e.to_string());
        }
        None => {}
    }
    doc["storage"] = storage;
    match outcome {
        Outcome::PreconditionFailed => {
            doc["code"] = json!("precondition-failed");
        }
        Outcome::StorageRefused => {
            if let Some(Error::BudgetExceeded(b)) = &s.refused {
                doc["budget"] = json!(b.kind);
                if !restricted {
                    doc["limit"] = json!(b.limit);
                    doc["requested"] = json!(b.requested);
                }
            } else {
                doc["code"] = json!("storage-full");
            }
        }
        Outcome::Rejected | Outcome::Commit | Outcome::NoChange => {}
    }
    let error = match outcome {
        // a limited caller learns that the guard refused, not what it found
        Outcome::Rejected if restricted => Some(
            "the write does not conform to the dataset's validation guard; it would not be committed"
                .to_string(),
        ),
        _ => p.error(),
    };
    if let Some(e) = error {
        doc["error"] = json!(e);
    }
    doc
}

#[cfg(all(test, feature = "reasoning"))]
mod control_tests {
    use super::*;

    #[test]
    fn started_analysis_uses_the_actual_write_deadline_and_cancellation() {
        let deadline = std::time::Instant::now() + Duration::from_millis(100);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let write = sparkles::guard::WriteOptions {
            deadline: Some(deadline),
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let request = Request {
            format: Format::Json,
            changes: 0,
            restricted: false,
            max_bytes: None,
            entailments: Some(sparkles::reasoning::analysis::AnalysisOptions {
                timeout: Some(Duration::from_secs(30)),
                ..Default::default()
            }),
            analysis_deadline: None,
            max_result_bytes: None,
            sample_limit: 1,
        }
        .started(&write);
        assert_eq!(request.analysis_deadline, Some(deadline));
        assert!(Arc::ptr_eq(
            request.entailments.unwrap().cancel.as_ref().unwrap(),
            &cancel
        ));
    }
}
