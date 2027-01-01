//! Resolve one target after Query authorization. Never carry a saved author's grants.
use super::*;
use crate::Params;
use crate::queries::metric;
use axum::http::Uri;
use sparkles::{
    access::GraphAccess,
    incr::{Kind, ViewDef},
    stored::{self, Definition, Parameter, Stored},
};
use sparkles_runtime::state::Dataset;

pub(super) async fn explain(
    st: St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    blocking(move || diagnose(&st, &ds, &p, &body)).await
}

fn diagnose(_st: &AppState, ds: &Dataset, p: &Principal, body: &[u8]) -> ApiResult<Json<J>> {
    let mut value: J =
        serde_json::from_slice(body).map_err(|e| err(S::BAD_REQUEST, e.to_string()))?;
    let name = value
        .as_object_mut()
        .and_then(|o| o.remove("name"))
        .unwrap_or_else(|| json!("preview"));
    let name = name
        .as_str()
        .filter(|n| sparkles::incr::views::valid_name(n))
        .ok_or_else(|| ApiError::bad_request("invalid view name"))?;
    let def: ViewDef =
        serde_json::from_value(value).map_err(|e| err(S::BAD_REQUEST, e.to_string()))?;
    def.check()?;
    if sparkles::incr::views::to_bytes(&def, None)?.len() as u64
        > sparkles::formats::MAX_DEFINITION_BYTES
    {
        return Err(ApiError::bad_request("view definition too large"));
    }
    let text = match &def.query {
        Some(q) => q.clone(),
        None => {
            ds.dataset
                .queries()
                .get_visible(
                    def.stored_query.as_deref().unwrap_or_default(),
                    None,
                    p.viewer(&ds.name, None),
                )
                .ok_or_else(|| ApiError::not_found("stored query not found"))?
                .definition
                .query
        }
    };
    let mut access = p.view_reader(&ds.name).ok_or_else(denied)?;
    if let Some(graph) = def.output_graph(name) {
        #[cfg(feature = "auth")]
        if !def.declassifies()
            && _st
                .auth
                .as_ref()
                .is_some_and(|a| a.policy().restricts_reads(&ds.name))
        {
            return Err(sparkles::incr::error(
                "declassify-required",
                "restricted graph views require declassify",
            )
            .into());
        }
        let mut g = access.as_deref().cloned().unwrap_or_else(GraphAccess::all);
        g.read = g.read.without_iri(&graph);
        access = Some(Arc::new(g));
    }
    let reason = sparkles::incr::runtime::whole_reason(access.as_ref())
        .or_else(|| sparkles::handles::views::inference(ds).map(|i| i.reason()));
    let runtime = &ds.dataset.inner_state().views;
    let (kind, plan) = runtime.explain(&text, access)?;
    if kind == Kind::Ask || def.is_graph() && kind != Kind::Construct {
        return Err(ApiError::bad_request(
            "expected SELECT or CONSTRUCT, graph mode requires CONSTRUCT",
        ));
    }
    let main = p.clone().on_branch(None);
    let can_manage = main.can(&ds.name, Level::Admin)
        && p.can(&ds.name, Level::Admin)
        && def.branches.iter().all(|branch| {
            if branch.contains('*') {
                main.admin_every_branch(&ds.name)
            } else {
                main.can(
                    &sparkles_runtime::auth::on_branch(&ds.name, branch),
                    Level::Admin,
                )
            }
        });
    let mut result = json!({
        "eligible": true,
        "kind": kind,
        "evaluationReason": reason,
        "hasRecompute": plan.has_recompute(),
        "plan": plan,
        "memoryBytes": def.memory_bytes,
        "canManage": can_manage
    });
    if p.admin_everywhere(&ds.name)
        && let Some(limit) = runtime.options().views_memory
    {
        let used = runtime
            .stats(&ds.store)
            .views
            .iter()
            .fold(0u64, |n, v| n.saturating_add(v.state_bytes));
        result["poolRemainingBytes"] = limit.saturating_sub(used).into();
    }
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Run {
    target: J,
    #[serde(default)]
    parameters: BTreeMap<String, Parameter>,
    #[serde(default)]
    values: BTreeMap<String, J>,
    #[serde(default)]
    max_rows: Option<usize>,
    #[serde(default)]
    timeout_ms: Option<usize>,
}
fn view_query(ds: &Dataset, name: &str, p: &Principal) -> ApiResult<String> {
    let access = p.view_reader(&ds.name).ok_or_else(denied)?;
    let (v, readable) = ds
        .dataset
        .views()
        .get_readable(name, access.as_ref())
        .ok_or_else(|| ApiError::not_found("view unavailable"))?;
    if let Some(iri) = v.output_graph {
        let graph =
            oxrdf::NamedNode::new(iri).map_err(|_| ApiError::bad_request("invalid graph"))?;
        return Ok(format!(
            "SELECT ?s ?p ?o WHERE {{ GRAPH {graph} {{ ?s ?p ?o }} }}"
        ));
    }
    if !readable {
        return Err(denied());
    }
    let columns = v
        .columns
        .iter()
        .map(|c| {
            oxrdf::Variable::new(c.as_str())
                .map(|v| v.to_string())
                .map_err(|_| ApiError::bad_request("invalid view column"))
        })
        .collect::<ApiResult<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(err(S::CONFLICT, "view is not ready"));
    }
    let name = oxrdf::Literal::new_simple_literal(name);
    Ok(format!(
        "PREFIX view: <urn:x-sparkles:view#> SELECT {} WHERE {{ SERVICE view:read {{ [] view:name {name} ; view:bind {} . }} }}",
        columns.join(" "),
        columns.join(", ")
    ))
}
/// What a target runs.
enum Plan {
    Query(String, stored::Bindings),
    /// A governed metric with the values for its parameters and the dimensions `by`. Only
    /// the metric evaluator checks and aggregates its facts, so its query never runs here.
    Metric(Box<Stored>, BTreeMap<String, J>),
}
fn check_lists(values: &BTreeMap<String, J>) -> ApiResult<()> {
    if values
        .values()
        .any(|v| v.as_array().is_some_and(|a| a.len() > 1000))
    {
        return Err(ApiError::bad_request("choose at most 1000 values"));
    }
    Ok(())
}
fn resolve(ds: &Dataset, p: &Principal, r: Run) -> ApiResult<Plan> {
    schema::target(&r.target).map_err(|e| err(S::BAD_REQUEST, e.to_string()))?;
    let name = r.target["name"].as_str().unwrap_or_default();
    let mut def: Definition = match r.target["kind"].as_str() {
        Some("storedQuery") => {
            let queries = ds.dataset.queries();
            let viewer = p.viewer(&ds.name, None);
            let mut stored = queries
                .get_visible(name, None, viewer)
                .ok_or_else(|| ApiError::not_found("stored query unavailable"))?;
            if stored.definition.metric.is_some() {
                stored = queries.approved_metric(name, viewer)?;
                // A dashboard sends its controls to every panel. The metric takes the
                // parameters it declares, and no others change what it means.
                let mut values = r.values;
                values.retain(|k, _| {
                    k == stored::metric::BY || stored.definition.parameters.contains_key(k)
                });
                check_lists(&values)?;
                return Ok(Plan::Metric(Box::new(stored), values));
            }
            stored.definition
        }
        _ => {
            let query = if r.target["kind"] == "view" {
                view_query(ds, name, p)?
            } else {
                r.target["query"].as_str().unwrap().to_owned()
            };
            serde_json::from_value(json!({"query":query}))
                .map_err(|e| err(S::BAD_REQUEST, e.to_string()))?
        }
    };
    if !def.kind.is_query() || def.is_graphql() {
        return Err(ApiError::bad_request("expected read-only SPARQL"));
    }
    // A dashboard sends the same controls to every panel. Only bind those the
    // query mentions. In particular, joining an unused list would multiply rows.
    let candidates = stored::Bindings {
        lists: r
            .parameters
            .keys()
            .map(|key| (key.clone(), Vec::new()))
            .collect(),
        ..Default::default()
    };
    for (key, _) in candidates.mentioned_in(&def.query).lists {
        if r.target["kind"] != "storedQuery"
            || matches!(
                key.as_str(),
                "__from" | "__to" | "__intervalMs" | "__commit"
            )
        {
            def.parameters
                .entry(key.clone())
                .or_insert_with(|| r.parameters[&key].clone());
        }
    }
    if !matches!(
        def.check()?,
        stored::Kind::Select | stored::Kind::Ask | stored::Kind::Construct
    ) {
        return Err(ApiError::bad_request("expected SELECT, ASK or CONSTRUCT"));
    }
    let mut values = r.values;
    values.retain(|k, _| def.parameters.contains_key(k));
    check_lists(&values)?;
    let mut prefixes = sparkles::io::standard_prefixes();
    prefixes.extend(ds.store.prefixes());
    let bindings = def.bind(&values, &prefixes)?.mentioned_in(&def.query);
    Ok(Plan::Query(def.query, bindings))
}

pub(super) async fn run(
    st: St,
    Path(ds): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    mut h: HeaderMap,
    Json(r): Json<Run>,
) -> ApiResult {
    let ds = dataset(&st, &ds)?;
    p.view_reader(&ds.name).ok_or_else(denied)?;
    let mut params = Params::from_query(&uri);
    params.0.retain(|(k, _)| k == "at");
    let limit = r.max_rows.unwrap_or(10000).clamp(1, 10000);
    params.0.push(("send".into(), limit.to_string()));
    params.0.push((
        "timeout".into(),
        (r.timeout_ms.unwrap_or(15000).clamp(1, 15000) as f64 / 1000.0).to_string(),
    ));
    h.insert(
        header::ACCEPT,
        header::HeaderValue::from_static("application/x-sparkles+json"),
    );
    let (target, viewer) = (ds.clone(), p.clone());
    let name = r.target["name"].as_str().unwrap_or_default().to_owned();
    match blocking(move || resolve(&target, &viewer, r)).await? {
        Plan::Query(query, bindings) => {
            crate::run_query(st.0, ds, p, uri, h, params, query, bindings).await
        }
        Plan::Metric(stored, values) => {
            let form = metric::Form::Table { limit };
            metric::run(st.0, ds, p, uri, h, params, name, *stored, values, form).await
        }
    }
}
