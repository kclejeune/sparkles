//! Materialized and query-time reasoning administration and diagnostics handlers.

use super::*;

#[cfg(feature = "reasoning")]
pub(super) async fn reason(
    State(st): St,
    Path(name): Path<String>,
    Extension(principal): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    let query = Params::from_query(&uri);
    let dry = dry_run::parse(&st, &query, &headers)?;
    if st.read_only && !(dry.is_some() && st.allow_dry_runs) {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let revision = ds.dataset.query_config_revision();
    let bad = |m: String| err(StatusCode::BAD_REQUEST, m);
    // a flag that the run would ignore must not turn a preview into a materialization
    let misplaced = || {
        bad(
            "give dryRun in the query string or the Sparkles-Dry-Run header, not in the body"
                .into(),
        )
    };
    if query.has("entailments") {
        return Err(bad("entailments does not apply to a reasoning run".into()));
    }
    // the input graphs the request names, if any
    let mut asked_inputs: Option<sparkles_reasoner::Inputs> = None;
    let mut policy = None;
    let storage_of = |s: &str| match s {
        "graph" => Ok(sparkles_reasoner::Storage::Graph),
        "layer" => Ok(sparkles_reasoner::Storage::Layer),
        _ => Err(bad("storage must be graph or layer".into())),
    };
    let mut storage = query.get("storage").map(storage_of).transpose()?;
    let mut refresh = query.get("refreshImports").is_some_and(truthy);
    let threads_of = |s: &str| {
        s.parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| bad("threads must be a positive number".into()))
    };
    let mut threads = query.get("threads").map(threads_of).transpose()?;
    // a request's limit of inferred triples, at most the server's
    let limit = st.reason_max_inferred;
    let max_inferred_of = |s: &str| {
        let n = s
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| bad("maxInferred must be a positive number".into()))?;
        if n > limit {
            return Err(bad(format!(
                "maxInferred {n} is above the server's limit of {limit} inferred triples (serve --reason-max-inferred)"
            )));
        }
        Ok(n)
    };
    let mut max_inferred = query.get("maxInferred").map(max_inferred_of).transpose()?;
    let (
        profile_name,
        rules,
        rerun,
        vocabularies,
        geo_default_geometry,
        full,
        promotion_ceiling_str,
    ) = if content_type(&headers) == "application/json" && !body.is_empty() {
        let v: J = serde_json::from_slice(&body)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
        if v.get("dryRun").is_some() {
            return Err(misplaced());
        }
        if let Some(value) = v.get("storage") {
            storage = Some(storage_of(value.as_str().unwrap_or(""))?);
        }
        let mut i = serde_json::Map::new();
        for k in [
            "dataGraphs",
            "ontologyGraphs",
            "imports",
            "locationMapping",
            "skipImports",
            "maxImports",
        ] {
            if !v[k].is_null() {
                i.insert(k.into(), v[k].clone());
            }
        }
        if let Some(value) = v.get("ontPolicy").filter(|v| !v.is_null()) {
            policy = Some(
                value
                    .as_str()
                    .ok_or_else(|| bad("ontPolicy requires inline RDF text".into()))?
                    .to_owned(),
            );
        }
        if !i.is_empty() {
            asked_inputs = Some(
                serde_json::from_value(J::Object(i))
                    .map_err(|e| bad(format!("input graphs: {e}")))?,
            );
        }
        refresh |= v["refreshImports"].as_bool().unwrap_or(false);
        match &v["threads"] {
            J::Null => {}
            J::Number(n) => threads = Some(threads_of(&n.to_string())?),
            _ => return Err(bad("threads must be a positive number".into())),
        }
        match &v["maxInferred"] {
            J::Null => {}
            J::Number(n) => max_inferred = Some(max_inferred_of(&n.to_string())?),
            _ => return Err(bad("maxInferred must be a positive number".into())),
        }
        let vocabularies = match &v["vocabularies"] {
            J::Null => Vec::new(),
            J::Array(a) => a
                .iter()
                .map(|x| x.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    err(
                        StatusCode::BAD_REQUEST,
                        "vocabularies must be an array of names",
                    )
                })?,
            _ => {
                return Err(err(
                    StatusCode::BAD_REQUEST,
                    "vocabularies must be an array of names",
                ));
            }
        };
        (
            v["profile"].as_str().unwrap_or("rdfs").to_string(),
            v["rules"].as_str().map(str::to_string),
            v["rerun"].as_bool().unwrap_or(false),
            vocabularies,
            v["geoDefaultGeometry"].as_bool().unwrap_or(false),
            v["full"].as_bool().unwrap_or(false),
            v["promotionCeiling"].as_str().map(str::to_string),
        )
    } else {
        let mut p = Params::default();
        p.extend_form(&body);
        if p.has("dryRun") {
            return Err(misplaced());
        }
        if let Some(s) = p.get("storage") {
            storage = Some(storage_of(s)?);
        }
        let (data, onto) = (p.all("dataGraph"), p.all("ontologyGraph"));
        policy = p.get("ontPolicy").map(str::to_owned);
        if !data.is_empty()
            || !onto.is_empty()
            || p.get("imports").is_some()
            || p.get("skipImports").is_some()
            || p.get("maxImports").is_some()
        {
            let graphs = |v: Vec<String>| {
                v.iter()
                    .map(|g| sparkles_reasoner::GraphRef::parse(g))
                    .collect::<Result<Vec<_>, _>>()
            };
            let mut i = sparkles_reasoner::Inputs::default();
            if !data.is_empty() {
                i.data_graphs = graphs(data).map_err(bad)?;
            }
            i.ontology_graphs = graphs(onto).map_err(bad)?;
            if let Some(m) = p.get("imports") {
                i.imports = m.parse().map_err(bad)?;
            }
            i.skip_imports = p.all("skipImports").into_iter().collect();
            if let Some(n) = p.get("maxImports") {
                i.max_imports = n
                    .parse()
                    .map_err(|_| bad("maxImports requires a non-negative integer".into()))?;
            }
            asked_inputs = Some(i);
        }
        refresh |= p.get("refreshImports").is_some_and(truthy);
        if let Some(t) = p.get("threads") {
            threads = Some(threads_of(t)?);
        }
        if let Some(n) = p.get("maxInferred") {
            max_inferred = Some(max_inferred_of(n)?);
        }
        (
            p.get("profile").unwrap_or("rdfs").to_string(),
            p.get("rules").map(str::to_string),
            p.get("rerun").is_some_and(truthy),
            p.all("vocabulary"),
            p.get("geoDefaultGeometry").is_some_and(truthy),
            p.get("full").is_some_and(truthy),
            p.get("promotionCeiling").map(str::to_string),
        )
    };
    let rerun = rerun || query.get("rerun").is_some_and(truthy);
    let full = full || query.get("full").is_some_and(truthy);
    let recorded = if rerun {
        // the recorded profile selector (`auto` or explicit), including its custom rules,
        // extras and input graphs
        let record = ds.read_reasoning();
        let info = record
            .as_ref()
            .ok_or_else(|| err(StatusCode::CONFLICT, "no recorded reasoning to re-run"))?;
        let conflict = |e: sparkles::Error| err(StatusCode::CONFLICT, e.to_string());
        if storage.is_none() {
            storage = Some(info.storage_mode().map_err(conflict)?);
        }
        Some((
            info.profile_request().map_err(conflict)?,
            info.parsed_promotion_ceiling().map_err(conflict)?,
            info.extras().map_err(conflict)?,
            info.run_inputs().map_err(conflict)?,
        ))
    } else {
        None
    };
    let mut inputs = match (&recorded, asked_inputs) {
        (Some((_, _, _, i)), None) => i.clone(),
        (_, Some(i)) => i,
        (None, None) => Default::default(),
    };
    if let Some(policy) = policy {
        inputs = blocking(move || {
            let xml = policy.trim_start_matches(['\u{feff}', ' ', '\n', '\t', '\r']);
            let format = if xml.starts_with("<?xml")
                || xml.starts_with("<rdf:RDF")
                || xml.contains("xmlns:rdf=")
            {
                oxrdfio::RdfFormat::RdfXml
            } else {
                oxrdfio::RdfFormat::Turtle
            };
            inputs
                .apply_ont_policy(policy.as_bytes(), format)
                .map_err(|e| bad(format!("{e:#}")))?;
            Ok(inputs)
        })
        .await?;
    }
    inputs.validate().map_err(|e| bad(format!("{e:#}")))?;
    let extras = match &recorded {
        Some((_, _, e, _)) => e.clone(),
        None => sparkles_reasoner::Extras::parse(&vocabularies, geo_default_geometry)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?,
    };
    extras
        .validate()
        .map_err(|e| err(StatusCode::NOT_IMPLEMENTED, format!("{e:#}")))?;
    let promotion_ceiling = match promotion_ceiling_str {
        Some(s) => sparkles_reasoner::parse_promotion_ceiling(&s).map_err(bad)?,
        None => recorded.as_ref().and_then(|(_, c, _, _)| c.clone()),
    };
    let profile_request: sparkles_reasoner::ProfileRequest = if let Some((p, _, _, _)) = recorded {
        p
    } else if profile_name == "rules" {
        sparkles_reasoner::ProfileRequest::Explicit(sparkles_reasoner::Profile::Rules(
            rules.unwrap_or_default(),
        ))
    } else {
        profile_name.parse().map_err(|_| {
            err(
                StatusCode::BAD_REQUEST,
                format!("unknown profile '{profile_name}'"),
            )
        })?
    };
    if let Some(p) = profile_request.explicit() {
        sparkles_reasoner::refuse_query_only(p)
            .map_err(|e| err_code(StatusCode::BAD_REQUEST, "reasoning-profile", e.to_string()))?;
    }
    if let Some(dry) = dry {
        let request = sparkles::reasoning::ReasonRequest {
            storage: storage.unwrap_or_default(),
            profile_request: Some(profile_request),
            promotion_ceiling,
            extras,
            inputs,
            incremental: !full,
            refresh_imports: refresh,
            threads,
            max_memory: dry_run::max_memory(&st, &query)?
                .map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX)),
            max_inferred: Some(max_inferred.unwrap_or(limit)),
            ..Default::default()
        };
        return preview(&st, ds, request, dry, &headers, update_timeout(&st, &query)).await;
    }
    task_start_check(&st, None, &name)?;
    let task = sparkles_runtime::reasoning::start_checked(
        &st,
        ds,
        profile_request,
        promotion_ceiling,
        extras,
        inputs,
        sparkles_runtime::reasoning::Trigger::Request,
        !full,
        refresh,
        threads,
        max_inferred,
        storage.unwrap_or_default(),
        revision,
        Some(principal),
    );
    Ok(sparkles_runtime::http::tasks_ctx::accepted(task))
}

/// `POST /api/v1/datasets/{ds}/reasoning?dryRun=true`: what the run would change in the inferred graph.
/// It answers the request itself instead of starting a task, so that a client that
/// disconnects stops it, and it holds the writer lock no longer than an update may run.
#[cfg(feature = "reasoning")]
async fn preview(
    st: &AppState,
    ds: Arc<Dataset>,
    request: sparkles::reasoning::ReasonRequest,
    dry: sparkles::preview::DryRun,
    headers: &HeaderMap,
    timeout: Option<Duration>,
) -> ApiResult {
    let respond = dry_run::Request::new(st, headers, &dry, false);
    let (cancel, cancel_on_drop) = cancel_on_drop();
    let work = blocking(move || {
        let control = sparkles::task::Control::with_cancel(cancel);
        match ds.dataset.reasoning().preview(&request, dry, &control) {
            Ok(preview) => Ok(respond.respond(&ds, &preview)),
            Err(Error::Component(c)) if c.code == sparkles::reasoning::run::INFERRED_LIMIT => {
                Err(ApiError(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": c.message,
                        "code": c.code,
                        "maxInferred": request.max_inferred,
                    }),
                ))
            }
            Err(e) => Err(write_error(e, false)),
        }
    });
    let Some(limit) = timeout else {
        let result = work.await;
        drop(cancel_on_drop);
        return result;
    };
    match tokio::time::timeout(limit, work).await {
        Ok(result) => result,
        Err(_) => {
            // the run stops at its next check and rolls back
            drop(cancel_on_drop);
            Err(with_timeout(Error::Timeout.into(), timeout))
        }
    }
}

#[cfg(feature = "reasoning")]
pub(super) async fn unreason(State(st): St, Path(name): Path<String>) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let st2 = st.clone();
    blocking(move || {
        let n = ds.dataset.reasoning().clear()?;
        st2.save_registry()?;
        Ok(Json(json!({ "removed": n })).into_response())
    })
    .await
}

#[cfg(not(feature = "reasoning"))]
pub(super) async fn reason() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

#[cfg(not(feature = "reasoning"))]
pub(super) async fn unreason() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

/// `PUT /api/v1/datasets/{ds}/settings/reason-auto`: the dataset's own automatic re-run setting,
/// `{"enabled": bool, "debounceSeconds"?: number, "maxDelaySeconds"?: number}`. Answers
/// with the reasoning status.
pub(super) async fn reason_auto_set(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    let bad = |m: &str| err(StatusCode::BAD_REQUEST, m.to_string());
    let v: J = serde_json::from_slice(&body).map_err(|e| bad(&e.to_string()))?;
    let enabled = v["enabled"]
        .as_bool()
        .ok_or_else(|| bad("enabled must be true or false"))?;
    let secs = |k: &str| match &v[k] {
        J::Null => Ok(None),
        x => x
            .as_f64()
            .filter(|s| s.is_finite() && (0.0..=86_400.0 * 365.0).contains(s))
            .map(Some)
            .ok_or_else(|| bad(&format!("{k} must be a number of seconds"))),
    };
    let promotion_ceiling = match &v["promotionCeiling"] {
        J::Null => None,
        J::String(s) => {
            #[cfg(feature = "reasoning")]
            sparkles_reasoner::parse_promotion_ceiling(s)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
            Some(s.clone())
        }
        _ => {
            return Err(bad(
                "promotionCeiling must be a profile name or \"unbounded\"",
            ));
        }
    };
    let setting = sparkles_runtime::state::AutoSetting {
        enabled,
        debounce_seconds: secs("debounceSeconds")?,
        max_delay_seconds: secs("maxDelaySeconds")?,
        promotion_ceiling,
    };
    set_auto(&st, &name, Some(setting)).await
}

/// `DELETE /api/v1/datasets/{ds}/settings/reason-auto`: the dataset follows the server's `--auto-reason`
/// again.
pub(super) async fn reason_auto_clear(
    State(st): St,
    Path(name): Path<String>,
) -> ApiResult<Json<J>> {
    set_auto(&st, &name, None).await
}

#[cfg(not(feature = "reasoning"))]
async fn set_auto(
    _: &Arc<AppState>,
    _: &str,
    _: Option<sparkles_runtime::state::AutoSetting>,
) -> ApiResult<Json<J>> {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

#[cfg(feature = "reasoning")]
async fn set_auto(
    st: &Arc<AppState>,
    name: &str,
    auto: Option<sparkles_runtime::state::AutoSetting>,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(st, name)?;
    let st2 = st.clone();
    let ds2 = ds.clone();
    if !blocking(move || {
        if !ds2.dataset.state().set_reasoning_schedule(auto)? {
            return Ok(false);
        }
        st2.save_registry()?;
        Ok(true)
    })
    .await?
    {
        return Err(err(
            StatusCode::CONFLICT,
            "no recorded reasoning: materialize inferences first",
        ));
    }
    if let Some(auto) = &st.auto_reason {
        auto.wake(name);
    }
    Ok(Json(sparkles_runtime::reasoning::status_json(st, &ds)))
}

fn write_query_setting(
    st: &AppState,
    ds: &Dataset,
    setting: Option<sparkles::reasoning::QuerySetting>,
    p: &Principal,
) -> ApiResult<()> {
    use sparkles_runtime::settings::{QUERY_REASONING, http::locked_error_of};
    if !st
        .settings
        .write_query_reasoning(st, ds, setting, &p.id())?
    {
        return Err(locked_error_of(
            QUERY_REASONING,
            &[String::new()],
            &format!("/{}", ds.name),
        ));
    }
    Ok(())
}

/// `PUT /api/v1/datasets/{ds}/settings/reason-query`: the dataset's query-time reasoning setting (spec F17
/// §2.2): the mode of a query that names none, the profile and rules that derive on
/// demand, the input graphs, the derivation budget and whether `auto` reads a stale
/// materialization. Answers with the setting as `GET` does.
pub(super) async fn reason_query_set(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let setting: sparkles::reasoning::QuerySetting = serde_json::from_slice(&body)
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "reasoning-setting", e.to_string()))?;
    setting
        .validate()
        .map_err(|e| err_code(StatusCode::BAD_REQUEST, "reasoning-setting", e.to_string()))?;
    let st2 = st.clone();
    blocking(move || {
        write_query_setting(&st2, &ds, Some(setting), &p)?;
        Ok(Json(query_setting_json(Some(&*st2), &ds, &p)))
    })
    .await
}

/// `GET /api/v1/datasets/{ds}/settings/reason-query`: the query-time reasoning setting, with the status of the
/// cache of derived tables for callers with the metrics permission, and under `owl-ql`
/// the profile check of the ontology the caller reads.
pub(super) async fn reason_query_get(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    blocking(move || Ok(Json(query_setting_json(Some(&*st), &ds, &p)))).await
}

/// `DELETE /api/v1/datasets/{ds}/settings/reason-query`: queries read the materialized inferences again, and
/// derivation on demand needs a profile or a materialization.
pub(super) async fn reason_query_clear(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        write_query_setting(&st, &ds, None, &p)?;
        Ok(Json(query_setting_json(None, &ds, &p)))
    })
    .await
}

/// The query-time reasoning setting as `GET /api/v1/datasets/{ds}/settings/reason-query` answers it: the
/// setting's members, `tables`, the process-wide cache of derived tables, for a caller
/// with the metrics permission, and, with `st`, `owlQl`, the axioms the OWL 2 QL
/// rewriting reads and ignores in the graphs the caller reads.
fn query_setting_json(st: Option<&AppState>, ds: &Dataset, p: &Principal) -> J {
    let mut body = ds
        .dataset
        .query_reasoning()
        .and_then(|s| serde_json::to_value(&s).ok())
        .unwrap_or_else(|| json!({}));
    if p.has(ServerPerm::Metrics)
        && let Some(tables) = sparkles_runtime::server_memory::derived_table_cache_stats()
    {
        body["tables"] = tables;
    }
    // under auto or owl-ql, expose live routing resolution and/or QL profile check for
    // the graphs the caller can read (spec F17 §7)
    #[cfg(feature = "reasoning")]
    if let Some(st) = st {
        let opts = CallerContext::for_caller(st, ds, p).read_options();
        match ds.dataset.query_routing_status(&opts) {
            Ok(Some(routing)) => body["routing"] = routing,
            Ok(None) => {}
            Err(e) => body["routing"] = json!({ "error": e.to_string() }),
        }
        match ds.dataset.owl_ql_status(&opts) {
            Ok(Some(check)) => body["owlQl"] = check,
            Ok(None) => {}
            Err(e) => body["owlQl"] = json!({ "error": e.to_string() }),
        }
    }
    #[cfg(not(feature = "reasoning"))]
    let _ = st;
    body
}

/// `GET /api/v1/datasets/{ds}/reasoning`: the reasoning status, with the freshness of the inferences.
pub(super) async fn reason_status(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(
        match sparkles_runtime::reasoning::status_json(&st, &ds) {
            J::Null => json!({ "reasoning": null, "head": ds.store.head_commit().seq }),
            s => s,
        },
    ))
}

/// `GET /api/v1/datasets/{ds}/reasoning/diagnostics`: inconsistency checks over data (and inferences).
#[cfg(feature = "reasoning")]
pub(super) async fn reason_diagnostics(
    State(st): St,
    Path(name): Path<String>,
    Extension(principal): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult {
    use sparkles_reasoner::diagnostics::{self, Closure, DiagnoseOptions, ReportContext};
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    // JSON unless `format=turtle` or an Accept header that prefers Turtle
    const OFFERS: [&str; 2] = ["application/json", "text/turtle"];
    let turtle = match params.get("format") {
        Some("json") => false,
        Some("turtle" | "ttl") => true,
        Some(f) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("unknown report format '{f}' (expected json or turtle)"),
            ));
        }
        None => {
            let accept = headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("*/*");
            negotiate(accept, &OFFERS) == Some(1)
        }
    };
    let checks: Vec<String> = params
        .get("checks")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    if let Err(bad) = diagnostics::select_checks(&checks) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("unknown diagnostics check '{bad}'"),
        ));
    }
    let limit = match params.get("limit") {
        None => 100,
        Some(l) => l
            .parse::<usize>()
            .ok()
            .filter(|l| (1..=diagnostics::MAX_LIMIT).contains(l))
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    format!("limit must be between 1 and {}", diagnostics::MAX_LIMIT),
                )
            })?,
    };
    let closure = match params.get("closure") {
        None => Closure::Subclass,
        Some(c) => Closure::parse(c).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("unknown closure '{c}' (expected subclass or none)"),
            )
        })?,
    };
    let graphs = diagnostics::parse_graphs(&params.all("graph")).map_err(|bad| {
        err(
            StatusCode::BAD_REQUEST,
            format!("graph must be default or an absolute IRI, not '{bad}'"),
        )
    })?;
    let justify = match params.get("justify") {
        None | Some("false" | "0") => false,
        Some("true" | "1" | "") => true,
        _ => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "justify must be true or false",
            ));
        }
    };
    let max_checks = match params.get("maxChecks") {
        None => 500,
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|checks| (1..=100_000).contains(checks))
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    "maxChecks must be between 1 and 100000",
                )
            })?,
    };
    let max_result_bytes = st.limits.max_result_bytes;
    let mut analysis = sparkles::reasoning::analysis::AnalysisOptions::default();
    entailments::options(&st, &principal, &ds.name, &mut analysis);
    let (cancel, _guard) = cancel_on_drop();
    analysis.cancel = Some(cancel);
    let reasoning = ds.dataset.reasoning();
    // the inferences follow from the default graph: included by default when it is checked
    let inferences = reasoning.record().is_some()
        && match params.get("reasoning") {
            Some(v) => sparkles::reasoning::ReasoningMode::from_param(Some(v)).reads_inferences(),
            None => graphs.is_empty() || graphs.iter().any(|g| g == diagnostics::DEFAULT_GRAPH),
        };
    let mut prefixes: Vec<(String, String)> = ds.store.prefixes().into_iter().collect();
    prefixes.retain(|(_, ns)| !ns.is_empty());
    let opts = DiagnoseOptions {
        checks,
        limit,
        inferences,
        graphs,
        closure,
        timeout: Some(timeout_param(&st, &params)),
        prefixes,
        // the admitted grant, read on the request's task before the blocking thread
        grant: sparkles_runtime::server_memory::current_grant(),
    };
    blocking(move || {
        let supports = if justify {
            Some(reasoning.diagnostics_justified(&opts, &analysis, max_checks)?)
        } else {
            None
        };
        let diagnostics = match &supports {
            Some(supports) => supports.diagnostics.clone(),
            None => reasoning.diagnostics(&opts)?,
        };
        let (report, mut j) =
            sparkles_runtime::reasoning::diagnostics_render(&ds.name, diagnostics);
        if let Some(supports) = &supports {
            supports.attach(&mut j);
        }
        let seq = j["commit"].as_u64().unwrap_or(0);
        let r = if turtle {
            let inf = &j["scope"]["inferences"];
            let mut ttl = report.to_turtle(&ReportContext {
                dataset: Some(&ds.name),
                profile: inf["profile"].as_str(),
                stale: inf["stale"].as_bool(),
                commits_since: inf["commitsSince"].as_u64(),
                prefixes: &opts.prefixes,
            });
            if let Some(supports) = &supports {
                ttl.push_str(&supports.supports.to_turtle());
            }
            entailments::output(
                ttl.into_bytes(),
                "text/turtle; charset=utf-8",
                max_result_bytes,
            )?
        } else {
            entailments::output(
                serde_json::to_vec(&j).unwrap(),
                "application/json",
                max_result_bytes,
            )?
        };
        Ok(with_commit(r, &ds, seq))
    })
    .await
}

#[cfg(not(feature = "reasoning"))]
pub(super) async fn reason_diagnostics() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `reasoning` feature",
    ))
}

/// Add `Sparkles-Inferences` to a read of commit `seq` that `included` the inferred
/// graph, when those inferences are not known to be fresh.
pub(super) fn with_inferences(mut r: Response, ds: &Dataset, included: bool, seq: u64) -> Response {
    if included && let Some(v) = sparkles_runtime::reasoning::inferences_header(ds, seq) {
        r.headers_mut()
            .insert(sparkles_runtime::reasoning::SPARKLES_INFERENCES, v);
    }
    r
}
