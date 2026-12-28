//! Commit history endpoints, commit headers, and write-receipt responses.

use super::*;

/// Response header: the commit (`seq`) a response reflects.
pub(super) const SPARKLES_COMMIT: &str = "sparkles-commit";
/// Response header: the dataset id that commit belongs to.
pub use sparkles_runtime::http::SPARKLES_DATASET_ID;

/// Add the commit headers to a response.
pub(super) fn with_commit(mut r: Response, ds: &Dataset, seq: u64) -> Response {
    r.headers_mut().insert(SPARKLES_COMMIT, seq.into());
    branches::ServingSource::of(ds).attach(&mut r);
    r
}

/// The `Sparkles-Commit-Message` of a request, or why it is invalid (MCP writes and
/// stored-query versions).
pub fn commit_message_header(h: &HeaderMap) -> Result<Option<Arc<str>>, String> {
    conditional::commit_message(h).map_err(|e| {
        e.1["error"]
            .as_str()
            .unwrap_or("invalid Sparkles-Commit-Message")
            .to_string()
    })
}

/// The client asked for a commit receipt: `receipt=true`, or an `Accept` that names the
/// Sparkles media type (`*/*` does not count).
pub(super) fn receipt_wanted(params: &Params, headers: &HeaderMap) -> bool {
    params.get("receipt").is_some_and(truthy) || params_wants_sparkles(headers)
}

/// A write response: `body` as JSON, plus the receipt members when asked for (as the
/// Sparkles media type), plus the commit headers.
/// The response to a write. `restricted`: the caller's grants cover only some graphs,
/// so the receipt leaves out the commit's quad counts and the guard's validation summary,
/// which cover every graph.
pub(super) fn write_response(
    ds: &Dataset,
    status: StatusCode,
    body: Option<J>,
    receipt: &sparkles::commit::Receipt,
    wanted: bool,
    restricted: bool,
) -> Response {
    conditional_write_response(ds, None, status, body, receipt, wanted, restricted)
}

/// [`write_response`] for a write that kept its branch name through publication:
/// `source` is what [`branches::conditional_write`] captured. The receipt and the headers
/// both name it, whatever a rename has done since.
pub(super) fn conditional_write_response(
    ds: &Dataset,
    source: Option<branches::ServingSource>,
    status: StatusCode,
    body: Option<J>,
    receipt: &sparkles::commit::Receipt,
    wanted: bool,
    restricted: bool,
) -> Response {
    let members = wanted.then(|| {
        let mut members = serde_json::Map::new();
        if let Ok(J::Object(mut rm)) = serde_json::to_value(receipt) {
            if restricted {
                rm.remove("validation");
                if let Some(c) = rm.get_mut("commit") {
                    redact_commit_json(c);
                }
            }
            members.insert("dataset".into(), ds.name.clone().into());
            members.extend(rm);
        }
        members
    });
    let source = source.unwrap_or_else(|| branches::ServingSource::of(ds));
    receipt_response(source, status, body, receipt, members, restricted)
}

/// [`write_response`] with the receipt members already rendered, for the ontology pattern
/// edits that bound the size of their response.
#[cfg(feature = "ontology")]
pub(super) fn write_response_with_receipt_map(
    ds: &Dataset,
    status: StatusCode,
    body: Option<J>,
    receipt: &sparkles::commit::Receipt,
    receipt_override: Option<serde_json::Map<String, J>>,
    wanted: bool,
    restricted: bool,
) -> Response {
    let Some(members) = receipt_override.filter(|_| wanted) else {
        return write_response(ds, status, body, receipt, wanted, restricted);
    };
    let source = branches::ServingSource::of(ds);
    receipt_response(source, status, body, receipt, Some(members), restricted)
}

/// A write response from the store `source` names, with the receipt's `members` when the
/// client asked for them.
fn receipt_response(
    source: branches::ServingSource,
    status: StatusCode,
    body: Option<J>,
    receipt: &sparkles::commit::Receipt,
    members: Option<serde_json::Map<String, J>>,
    restricted: bool,
) -> Response {
    sparkles_runtime::otel::commit(receipt);
    let validation = receipt.validation.clone().filter(|_| !restricted);
    let mut r = if let Some(members) = members {
        let mut doc = body.unwrap_or_else(|| json!({}));
        if let Some(m) = doc.as_object_mut() {
            m.extend(members);
            m.insert("branch".into(), source.name.clone().into());
        }
        let status = if status == StatusCode::NO_CONTENT {
            StatusCode::OK
        } else {
            status
        };
        (
            status,
            [(header::CONTENT_TYPE, SolutionsFormat::Sparkles.media_type())],
            doc.to_string(),
        )
            .into_response()
    } else {
        match body {
            Some(b) => (status, Json(b)).into_response(),
            None => status.into_response(),
        }
    };
    r.headers_mut()
        .insert(SPARKLES_COMMIT, receipt.commit.seq.into());
    source.attach(&mut r);
    validation::with_validation(r, validation.as_deref())
}

/// Leave out of a commit's JSON what describes every graph of the dataset: its quad
/// counts, whether they are exact, whether it touched the default graph, and its change
/// digest (which could confirm a guess at a hidden change).
pub fn redact_commit_json(c: &mut J) {
    if let Some(m) = c.as_object_mut() {
        for k in [
            "inserted",
            "deleted",
            "quads",
            "exact",
            "digest",
            "defaultGraph",
        ] {
            m.remove(k);
        }
    }
}

/// An error of a write for a caller whose grants cover only some graphs: a refusal by
/// the write guard without its results, which can quote any graph.
pub fn write_error(e: Error, restricted: bool) -> ApiError {
    match e {
        Error::Rejected(r) if restricted => ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "the write does not conform to the dataset's validation guard; nothing was committed",
                "head": r.head,
            }),
        ),
        Error::GuardMissing(_) if restricted => Error::GuardMissing(
            "the dataset requires a validation guard; contact a dataset administrator".into(),
        )
        .into(),
        e => e.into(),
    }
}

pub(super) async fn list_commits(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult<Json<J>> {
    use sparkles::commit::CommitRange;
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let num = |k: &str| -> ApiResult<Option<u64>> {
        params
            .get(k)
            .map(|v| {
                v.parse::<u64>().map_err(|_| {
                    err(
                        StatusCode::BAD_REQUEST,
                        format!("invalid commit range: {k}={v}"),
                    )
                })
            })
            .transpose()
    };
    let limit = num("limit")?.unwrap_or(50);
    if limit == 0 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid commit range: limit=0",
        ));
    }
    let limit = limit.min(1000) as usize;
    let range = match (num("before")?, num("after")?) {
        (Some(_), Some(_)) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "invalid commit range: use either before or after",
            ));
        }
        (Some(b), None) => CommitRange::Before(b),
        (None, Some(a)) => CommitRange::After(a),
        (None, None) => CommitRange::Latest,
    };
    let head = ds.store.head_commit();
    let page = ds.dataset.history().commits(range, limit);
    let next = match (range, page.commits.last()) {
        (CommitRange::After(_), Some(last)) if last.seq < head.seq => Some(format!(
            "/api/v1/datasets/{name}/commits?after={}&limit={limit}",
            last.seq
        )),
        (CommitRange::Latest | CommitRange::Before(_), Some(last))
            if last.seq > page.first_retained =>
        {
            Some(format!(
                "/api/v1/datasets/{name}/commits?before={}&limit={limit}",
                last.seq
            ))
        }
        _ => None,
    };
    let (oldest, reconstructable, mut commits) = history::commit_list_extras(&ds, &page.commits);
    // a persistent dataset's history follows its branch: the branch's own commits,
    // then those it shares with its upstream, each with the branch that made it
    let mut page = page;
    if ds.kind == DbType::Persistent {
        let main = ds.main().unwrap_or_else(|| ds.clone());
        let branch = ds.branch_name().to_string();
        let lineage = {
            let main = main.clone();
            blocking(move || Ok(main.store.branch_commits(&branch, range, limit)?)).await?
        };
        let mut by_owner: std::collections::HashMap<uuid::Uuid, (J, Vec<J>)> = Default::default();
        let mut list = Vec::with_capacity(lineage.len());
        for c in &lineage {
            let e = by_owner.entry(c.branch_id).or_insert_with(|| {
                let owner = match &c.branch {
                    Some(b) => st.branch_dataset(&main, b).ok(),
                    None => None,
                };
                match owner {
                    Some(o) => {
                        let (_, r, _) = history::commit_list_extras(&o, &[]);
                        (r, Vec::new())
                    }
                    None => (json!([]), Vec::new()),
                }
            });
            let inside = e.0.as_array().is_some_and(|rs| {
                rs.iter().any(|r| {
                    let a = r.get(0).and_then(J::as_u64).or_else(|| r["from"].as_u64());
                    let b = r.get(1).and_then(J::as_u64).or_else(|| r["to"].as_u64());
                    a.zip(b)
                        .is_some_and(|(a, b)| a <= c.commit.seq && c.commit.seq <= b)
                })
            });
            let mut j = json!(sparkles::commit::AnnotatedCommit {
                commit: &c.commit,
                annotation: c.annotation.as_ref(),
            });
            j["reconstructable"] = json!(inside);
            if c.branch_id == ds.store.branch_id()
                && let Some(own) = commits
                    .iter()
                    .find(|x| x["seq"].as_u64() == Some(c.commit.seq))
            {
                j["reconstructable"] = own["reconstructable"].clone();
                if let Some(s) = own.get("snapshots") {
                    j["snapshots"] = s.clone();
                }
            }
            j["branch"] = json!(c.branch);
            j["branchId"] = json!(c.branch_id);
            if let Some(m) = &c.merged_from {
                j["mergedFrom"] =
                    json!({ "branch": m.branch, "branchId": m.branch_id, "seq": m.seq });
            }
            if let Some(m) = &c.replayed_from {
                j["replayedFrom"] =
                    json!({ "branch": m.branch, "branchId": m.branch_id, "seq": m.seq });
            }
            list.push(j);
        }
        page.commits = lineage.iter().map(|c| c.commit).collect();
        commits = list;
    }
    let next = if ds.kind == DbType::Persistent {
        match (range, page.commits.last()) {
            (CommitRange::After(_), Some(last)) if last.seq < head.seq => Some(format!(
                "/api/v1/datasets/{name}/commits?after={}&limit={limit}",
                last.seq
            )),
            (CommitRange::Latest | CommitRange::Before(_), Some(last))
                if last.seq > 0 && page.commits.len() >= limit =>
            {
                Some(format!(
                    "/api/v1/datasets/{name}/commits?before={}&limit={limit}",
                    last.seq
                ))
            }
            _ => None,
        }
    } else {
        next
    };
    if p.restricted(&ds.name) {
        commits.iter_mut().for_each(redact_commit_json);
    }
    Ok(Json(json!({
        "dataset": name,
        "datasetId": ds.store.owner_dataset_id(),
        "head": head.seq,
        "firstRetained": page.first_retained,
        "complete": page.complete,
        "oldestReconstructable": oldest,
        "reconstructable": reconstructable,
        "commits": commits,
        "next": next,
    })))
}

pub(super) async fn get_commit(
    State(st): St,
    Path((name, reference)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    use sparkles::handles::CommitRef;
    let ds = dataset(&st, &name)?;
    // `head`, `N` or `commit:N`: this route takes no commit IRIs
    let r = reference
        .parse::<CommitRef>()
        .ok()
        .filter(|r| !matches!(r, CommitRef::Iri(_)))
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid commit reference '{reference}'"),
            )
        })?;
    let detail = match ds.dataset.history().commit(&r) {
        Ok(Some(d)) => d,
        Ok(None) => {
            // only a commit number after the head names no commit
            let seq = if let CommitRef::Seq(n) = r { n } else { 0 };
            let head = ds.store.head_commit().seq;
            return Err(err(
                StatusCode::NOT_FOUND,
                format!("no commit {seq} in dataset {name} (head is {head})"),
            ));
        }
        // the commit's metadata is no longer retained
        Err(Error::NotFound(m)) => return Err(err(StatusCode::GONE, m)),
        Err(e) => return Err(e.into()),
    };
    let mut commit = json!(detail);
    if p.restricted(&ds.name) {
        redact_commit_json(&mut commit);
    }
    Ok(Json(json!({
        "dataset": name,
        "datasetId": ds.store.owner_dataset_id(),
        "commit": commit,
    })))
}
