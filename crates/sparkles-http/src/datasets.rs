//! Server status, dataset lifecycle, statistics, prefixes, cache, and compaction handlers.

use super::*;
use sparkles_runtime::state::ExportRefused;

pub(super) async fn ping() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/plain")], now())
}

pub(super) async fn server_instances(
    State(st): St,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    let authority = match headers.get(header::HOST) {
        Some(host) => host.to_str().ok(),
        None => uri.authority().map(|a| a.as_str()),
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(st.server_instances(authority)),
    )
}

/// `{state, docs}` of the dataset's full-text index, or null.
fn text_summary(ds: &Dataset) -> J {
    match ds.dataset.indexes().text().status() {
        Some(s) => json!({ "state": s.state, "docs": s.docs }),
        None => J::Null,
    }
}

fn dataset_info(st: &AppState, ds: &Dataset) -> J {
    let n = &ds.name;
    #[cfg_attr(not(any(feature = "shacl", feature = "shex")), allow(unused_mut))]
    let mut endpoints = json!({
        "query": format!("/{n}/sparql"),
        "update": format!("/{n}/update"),
        "gsp": format!("/{n}/data"),
        "upload": format!("/{n}/upload"),
    });
    #[cfg(feature = "shacl")]
    {
        endpoints["shacl"] = format!("/{n}/shacl").into();
    }
    #[cfg(feature = "shex")]
    {
        endpoints["shex"] = format!("/api/v1/datasets/{n}/validation/shex").into();
    }
    let head = ds.store.head_commit();
    let mut info = json!({
        "name": n,
        "type": ds.kind,
        "endpoints": endpoints,
        "quads": ds.store.snapshot().len(),
        "reasoning": sparkles_runtime::reasoning::info_json(ds),
        "id": ds.store.dataset_id(),
        "head": head.seq,
        "modified": head.timestamp(),
        "branches": ds.store.branch_count(),
        "text": text_summary(ds),
        "geo": sparkles_runtime::geo::summary(ds),
        "rdfs": sparkles_runtime::rdfs::info_json(ds),
        // attached by --loc or --mem: the operator removes it, not the API
        "declared": ds.ephemeral,
    });
    // a clone: where it was forked from
    if let Some(f) = ds.store.forked_from() {
        info["forkedFrom"] = json!(f);
    }
    if let Some(o) = ds.dataset.origin() {
        info["origin"] = o.clone();
    }
    // a restore: the backup it came from
    #[cfg(feature = "backup")]
    if let Some(r) = ds
        .store
        .root()
        .and_then(sparkles_runtime::backup::restored_from)
    {
        info["restoredFrom"] = r;
    }
    // Fuseki's description of the dataset and its services
    if let Some(o) = info.as_object_mut() {
        o.extend(fuseki::describe(st, ds));
    }
    info
}

/// The `DatasetInfo` of every dataset the caller may read, with its `access` level
/// when auth is enabled.
fn visible_datasets(st: &AppState, p: &Principal) -> Vec<J> {
    let datasets: Vec<Arc<Dataset>> = st.datasets().values().cloned().collect();
    datasets
        .iter()
        // a dataset is listed when some branch of it is readable
        .filter(|d| {
            p.level_any_branch(&d.name)
                .is_some_and(|l| l >= Level::Read)
        })
        .map(|d| dataset_info_for(st, d, p))
        .collect()
}

fn dataset_info_for(st: &AppState, d: &Dataset, p: &Principal) -> J {
    let mut info = dataset_info(st, d);
    sparkles_runtime::obs::index_health(&mut info, d, p, None);
    if let Some(a) = p.access(&d.name) {
        info["access"] = a.as_str().into();
    }
    if let Some(v) = p.view(&d.name, sparkles_runtime::auth::Endpoint::Info) {
        redact_dataset_info(&mut info);
        // the quads the caller can read, its guarded graphs decided at the snapshot
        let snap = d.store.snapshot();
        let opts = CallerContext::for_caller(st, d, p)
            .options(&Params::empty(), sparkles_runtime::auth::Endpoint::Info);
        if let Ok(n) = sparkles::access::Preparation::for_request(&opts)
            .and_then(|prep| v.masked_controlled_read_only(&snap, &prep))
            .and_then(|prepared| prepared.visible_quads())
        {
            info["quads"] = n.into();
        }
    }
    info
}

/// Leave out of a `DatasetInfo` the figures that count every graph (quads, index
/// entries, inferences), for a caller whose grants cover only some graphs; `graphs:
/// "limited"` says so. The caller fills in the quads it can read.
pub fn redact_dataset_info(info: &mut J) {
    if let Some(m) = info.as_object_mut() {
        m.remove("quads");
        for k in ["text", "geo", "reasoning"] {
            if let Some(J::Object(o)) = m.get_mut(k) {
                o.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "state" | "profile" | "stale" | "at" | "commit" | "commitsSince"
                    )
                });
            }
        }
        m.insert("graphs".into(), "limited".into());
    }
}

/// `GET /$/server`; anonymous callers (with auth) do not get the version and limits.
pub(super) async fn server_info(
    State(st): St,
    Extension(p): Extension<Principal>,
    Extension(build): Extension<crate::BuildInfo>,
) -> Json<J> {
    let mut doc = json!({
        "startedAt": st.started_at,
        "uptimeSeconds": uptime_secs(&st),
        // Fuseki's names
        "startDateTime": st.started_at,
        "uptime": uptime_secs(&st),
        "readOnly": st.read_only,
        "locked":sparkles_runtime::http::policy::locked(&st),
        "datasets": visible_datasets(&st, &p),
        "auth": sparkles_runtime::auth::server_json(&st),
        // the UI's pages name its origins in their CSP anyway
        "mapStyleUrl": st.map_style_url,
        // typed operations a client discovers before using them (spec C25 §5): a
        // client of claims never falls back to an asserting endpoint without them
        "capabilities": {
            "config":sparkles_runtime::http::policy::capabilities(&st),
            "claims": {
                "profiles": [1],
                "propose": "/api/v1/datasets/{ds}/claims",
                "resolve": "/api/v1/datasets/{ds}/claims/resolve",
                "review": "/api/v1/datasets/{ds}/claims/review",
                "withdraw": "/api/v1/datasets/{ds}/claims/withdraw",
                // identity proposals are reviewed through `review` under a matching
                // policy, and their resolution maps are read here
                "identities": "/api/v1/datasets/{ds}/claims/identities",
                // the assessments that depend on changed evidence records
                "dependents": "/api/v1/datasets/{ds}/claims/dependents",
            },
        },
    });
    if !p.is_anonymous() {
        doc["version"] = env!("CARGO_PKG_VERSION").into();
        doc["commit"] = build.commit.into();
        doc["target"] = build.target.into();
        doc["limits"] = st.limits.json(st.default_timeout);
        // the file versions this build writes and reads, so an operator can see which
        // databases it opens
        doc["formats"] = sparkles::formats::report();
        // A refused dataset is listed like a served one, to the callers that may read
        // it. The reason names paths, so only a server administrator gets it whole. A
        // server without auth answers as the local principal, which administers it.
        let admin = p.has(ServerPerm::ServerAdmin);
        let sees = |name: &str| admin || p.level_any_branch(name).is_some_and(|l| l >= Level::Read);
        let refused: Vec<J> = st
            .catalog
            .refusals()
            .into_iter()
            .filter(|(name, _)| sees(name))
            .map(|(name, r)| {
                let reason = if admin {
                    r.message
                } else {
                    sparkles_runtime::state::redacted_refusal(r.kind).to_string()
                };
                json!({ "name": name, "reason": reason, "kind": r.kind })
            })
            .collect();
        if !refused.is_empty() {
            doc["refusedDatasets"] = refused.into();
        }
        // the datasets that startup has not opened yet (spec C01 §4.1)
        let opening: Vec<J> = st
            .unavailable_datasets()
            .into_iter()
            .filter(|(name, _, u)| {
                *u == sparkles_runtime::state::Unavailable::Opening && sees(name)
            })
            .map(|(name, _, _)| name.into())
            .collect();
        if !opening.is_empty() {
            doc["openingDatasets"] = opening.into();
        }
    }
    Json(doc)
}

/// `GET /api/v1/server/memory`: the query memory pool, the shared caches and their bytes per
/// dataset (permission `metrics`).
pub(super) async fn server_memory(State(st): St) -> Json<J> {
    Json(sparkles_runtime::server_memory::report(&st))
}

pub(super) async fn list_datasets(State(st): St, Extension(p): Extension<Principal>) -> Json<J> {
    Json(json!({ "datasets": visible_datasets(&st, &p) }))
}

pub(super) async fn get_dataset(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(dataset_info_for(&st, &ds, &p)))
}

pub(super) async fn create_dataset(
    State(st): St,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    let actor = sparkles_runtime::audit::Actor::request(&p);
    let mut attempted = None;
    let mut dispatched = false;
    let result = create_dataset_inner(
        st,
        uri,
        headers,
        body,
        &actor,
        &mut attempted,
        &mut dispatched,
    )
    .await;
    if !dispatched && let Err(error) = &result {
        actor.failed("dataset_created", attempted.as_deref(), error.audit_code());
    }
    result
}

/// A field of a create request under its Fuseki name or its short alias (`dbName` or
/// `name`, `dbType` or `type`). Both may be given only with the same value.
fn aliased<'a>(
    fuseki: &str,
    alias: &str,
    a: Option<&'a str>,
    b: Option<&'a str>,
) -> ApiResult<Option<&'a str>> {
    match (a, b) {
        (Some(x), Some(y)) if x != y => Err(err(
            StatusCode::BAD_REQUEST,
            format!("{fuseki} '{x}' and {alias} '{y}' differ; give one of them"),
        )),
        (x, y) => Ok(x.or(y)),
    }
}

async fn create_dataset_inner(
    st: Arc<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    actor: &sparkles_runtime::audit::Actor,
    attempted: &mut Option<String>,
    dispatched: &mut bool,
) -> ApiResult {
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    // Fuseki: parameters first, then a service description (an assembler) in an RDF
    // syntax; Sparkles also takes JSON
    let assembler = match ct.as_str() {
        _ if params.has("dbName") || params.has("name") => None,
        "" | "application/json" | "application/x-www-form-urlencoded" => None,
        "multipart/form-data" => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Service configuration from a multipart upload not supported",
            ));
        }
        other => Some(sparkles::io::format_for_media_type(other).ok_or_else(|| {
            err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!("unsupported content type '{other}'"),
            )
        })?),
    };
    let dry_run = params
        .get("dryRun")
        .map(|v| dry_run::flag(v, "dryRun"))
        .transpose()?
        .unwrap_or(false);
    if st.read_only && !(st.allow_dry_runs && dry_run) {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    if dry_run && assembler.is_none() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "dryRun=true needs a service description in an RDF syntax",
        ));
    }
    let mut description = None;
    let (name, kind, geo, text) = if let Some(format) = assembler {
        let (st2, body) = (st.clone(), body.clone());
        let read = blocking(move || {
            let server = fuseki::assembler::Server {
                union_default_graph: st2.store_opts.union_default_graph,
                gsp_direct_naming: &st2.gsp_direct_naming,
                file_loads: &st2.file_loads,
            };
            let fuseki::assembler::Spec { plan, mut report } =
                match fuseki::assembler::parse(&body, format, &server) {
                    Ok(spec) => spec,
                    Err(refusal) => {
                        let e = err(StatusCode::BAD_REQUEST, refusal.message);
                        return Ok(Err((refusal.report, e)));
                    }
                };
            let place = format!("dataset /{}", plan.name);
            let prepared = (|| -> ApiResult<_> {
                let prepared =
                    sparkles_runtime::fuseki_config::runtime::Prepared::new(plan, &st2.file_loads)?;
                let geo = sparkles_runtime::geo::create_option(&prepared.geo)?;
                let text = text_create_option(&prepared.text)?;
                Ok((prepared, geo, text))
            })();
            match prepared {
                Ok((prepared, geo, text)) => Ok(Ok((prepared, geo, text, report))),
                // the server failed, which says nothing of the description
                Err(e) if e.0.is_server_error() && e.0 != StatusCode::NOT_IMPLEMENTED => Err(e),
                Err(e) => {
                    report.unsupported(place, e.1["error"].as_str().unwrap_or_default());
                    Ok(Err((report, e)))
                }
            }
        })
        .await?;
        let (prepared, geo, text, report) = match read {
            Ok(read) => read,
            Err((report, _)) if dry_run => {
                return Ok(Json(json!({
                    "dryRun": true,
                    "accepted": false,
                    "report": report.items,
                }))
                .into_response());
            }
            Err((_, e)) => return Err(e),
        };
        let kind = match prepared.kind {
            DbType::Mem => "mem",
            DbType::Persistent => "persistent",
        };
        let options = (prepared.name.clone(), kind.to_string(), geo, text);
        description = Some((prepared, report));
        options
    } else if ct == "application/json" {
        let v: J = serde_json::from_slice(&body)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
        (
            aliased("dbName", "name", v["dbName"].as_str(), v["name"].as_str())?
                .unwrap_or_default()
                .to_string(),
            aliased("dbType", "type", v["dbType"].as_str(), v["type"].as_str())?
                .unwrap_or("persistent")
                .to_string(),
            sparkles_runtime::geo::create_option(&v["geo"])?,
            text_create_option(&v["text"])?,
        )
    } else {
        params.extend_form(&body);
        // `geo` and `text` take true or false here; a configuration needs a JSON body
        let flag = |k: &str| match params.get(k) {
            None | Some("false") => Ok(J::Null),
            Some("true") => Ok(J::Bool(true)),
            Some(_) => Err(err(
                StatusCode::BAD_REQUEST,
                format!("{k} must be true or false (a configuration needs a JSON body)"),
            )),
        };
        let (geo, text) = (flag("geo")?, flag("text")?);
        (
            aliased("dbName", "name", params.get("dbName"), params.get("name"))?
                .unwrap_or_default()
                .to_string(),
            aliased("dbType", "type", params.get("dbType"), params.get("type"))?
                .unwrap_or("persistent")
                .to_string(),
            sparkles_runtime::geo::create_option(&geo)?,
            text_create_option(&text)?,
        )
    };
    let name = name.trim_start_matches('/').to_string();
    if name.is_empty() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "the dataset name is missing: give dbName (or name)",
        ));
    }
    let kind = match kind.as_str() {
        "mem" => DbType::Mem,
        "persistent" | "tdb" | "tdb2" => DbType::Persistent,
        other => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("unknown dbType '{other}'"),
            ));
        }
    };
    if !sparkles_runtime::state::valid_name(&name) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid dataset name '{name}': use letters, digits, '_', '-' or '.' (max 64 characters)"
            ),
        ));
    }
    sparkles::catalog::check_new_name(&name)?;
    *attempted = Some(name.clone());
    if st.get(&name).is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            format!("dataset /{name} already exists"),
        ));
    }
    if let Some(t) = st.reserved_by(&name) {
        return Err(err(
            StatusCode::CONFLICT,
            format!("dataset /{name} is being created by task {t}"),
        ));
    }
    let (mut description, report) = description.unzip();
    if dry_run && let (Some(d), Some(report)) = (&description, &report) {
        return Ok(Json(json!({
            "dryRun": true,
            "accepted": true,
            "name": name,
            "type": if kind == DbType::Mem { "mem" } else { "persistent" },
            "text": d.text,
            "geo": d.geo,
            "report": report.items,
        }))
        .into_response());
    }
    if description.as_ref().is_some_and(|d| d.has_work()) {
        task_start_check(&st, None, &name)?;
    }
    let st2 = st.clone();
    let actor = actor.clone();
    // The continuing worker owns its terminal record once dispatched.
    *dispatched = true;
    let (ds, task) = blocking(move || {
        let result = (|| -> ApiResult<Arc<Dataset>> {
            let ds = st2.create(&name, kind)?;
            // a new dataset with its spatial and full-text indexes, or none at all
            let enabled = (|| -> sparkles::Result<()> {
                if let Some(cfg) = geo {
                    ds.store.enable_geo(cfg)?;
                }
                #[cfg(feature = "text")]
                if let Some(cfg) = text {
                    ds.store.enable_text(cfg)?;
                }
                #[cfg(not(feature = "text"))]
                let _ = text;
                if let Some(d) = &mut description {
                    d.configure(&st2, &ds, actor.principal())?;
                }
                Ok(())
            })();
            if let Err(e) = enabled {
                drop(ds);
                st2.delete(&name)?;
                return Err(e.into());
            }
            Ok(ds)
        })();
        match &result {
            Ok(ds) => sparkles_runtime::audit::dataset(
                "dataset_created",
                Some(&ds.name),
                Some(ds.store.dataset_id()),
                &actor,
                sparkles_runtime::audit::Fields {
                    kind: Some(if kind == DbType::Mem {
                        "mem"
                    } else {
                        "persistent"
                    }),
                    declared: Some(ds.ephemeral),
                    ..Default::default()
                },
            ),
            Err(error) => actor.failed("dataset_created", Some(&name), error.audit_code()),
        }
        let ds = result?;
        let task = match description {
            Some(d) => d.start(&st2, ds.clone())?,
            None => None,
        };
        Ok((ds, task))
    })
    .await?;
    let Some(report) = report else {
        return Ok((StatusCode::CREATED, Json(dataset_info(&st, &ds))).into_response());
    };
    let Some(task) = task else {
        let mut info = dataset_info(&st, &ds);
        info["report"] = json!(report.items);
        return Ok((StatusCode::CREATED, Json(info)).into_response());
    };
    let location = if uri.path().starts_with("/api/v1/") {
        format!("/api/v1/server/tasks/{}", task.id)
    } else {
        format!("/$/tasks/{}", task.id)
    };
    let mut body = json!(task);
    body["report"] = json!(report.items);
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(body),
    )
        .into_response())
}

/// `POST /api/v1/datasets/{ds}/clone?name=NEW[&inferences=copy|drop]` (query, form or JSON
/// body): copy one snapshot of the dataset into a new persistent dataset, as a task.
pub(super) async fn clone_dataset(
    State(st): St,
    Path(source): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    if content_type(&headers) == sparkles::cloning::ARCHIVE_MEDIA_TYPE {
        let params = Params::from_query(&uri);
        refuse_archived_jobs(params.get("jobs"))?;
        return transfer(
            st,
            source,
            p,
            params.get("name").unwrap_or_default(),
            Some(body),
            None,
        )
        .await;
    }
    let body = read_body(body, st.limits.max_admin_body_bytes, "--max-admin-body-mb").await?;
    if content_type(&headers) == "application/json"
        && let Ok(v) = serde_json::from_slice::<J>(&body)
        && let Some(remote) = v.get("remote")
    {
        refuse_archived_jobs(Params::from_query(&uri).get("jobs"))?;
        refuse_archived_jobs(match &v["jobs"] {
            J::Null => None,
            jobs => Some(jobs.as_str().unwrap_or("not a string")),
        })?;
        let remote = serde_json::from_value(remote.clone())
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid remote: {e}")))?;
        return transfer(
            st,
            source,
            p,
            v["name"].as_str().unwrap_or_default(),
            None,
            Some(remote),
        )
        .await;
    }
    let actor = sparkles_runtime::audit::Actor::request(&p);
    let result = clone_dataset_inner(st, source.clone(), p, uri, headers, body, &actor).await;
    if let Err(error) = &result {
        actor.failed("dataset_cloned", Some(&source), error.audit_code());
    }
    result
}

/// Refuse an archive transfer that asks for job records, which no archive carries.
fn refuse_archived_jobs(jobs: Option<&str>) -> ApiResult<()> {
    match jobs {
        None | Some("drop") => Ok(()),
        Some(_) => Err(err(
            StatusCode::BAD_REQUEST,
            "an archive carries no job records, so jobs must be drop",
        )),
    }
}

async fn clone_dataset_inner(
    st: Arc<AppState>,
    source: String,
    p: Principal,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    actor: &sparkles_runtime::audit::Actor,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let src = dataset(&st, &source)?;
    let mut params = Params::from_query(&uri);
    let (name, inferences, jobs, kind, mode, graphs) =
        if content_type(&headers) == "application/json" && !body.is_empty() {
            let v: J = serde_json::from_slice(&body)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
            if let Some(a) = v["at"].as_str() {
                params.0.push(("at".into(), a.to_string()));
            }
            let get = |k: &str| v[k].as_str().or_else(|| params.get(k)).map(str::to_string);
            let graphs = match &v["graphs"] {
                J::Null => params.all("graph"),
                J::Array(a) => a
                    .iter()
                    .map(|g| {
                        g.as_str().map(str::to_string).ok_or_else(|| {
                            err(
                                StatusCode::BAD_REQUEST,
                                "graphs must be an array of strings",
                            )
                        })
                    })
                    .collect::<ApiResult<Vec<_>>>()?,
                _ => {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        "graphs must be an array of strings",
                    ));
                }
            };
            (
                get("name"),
                get("inferences"),
                get("jobs"),
                get("type"),
                get("mode"),
                graphs,
            )
        } else {
            params.extend_form(&body);
            let get = |k: &str| params.get(k).map(str::to_string);
            (
                get("name"),
                get("inferences"),
                get("jobs"),
                get("type"),
                get("mode"),
                params.all("graph"),
            )
        };
    // a past state: checked (and materialized) before the task starts
    let at = history::at_param(&params)?;
    if let Some(a) = at.clone() {
        let src = src.clone();
        blocking(move || Ok(src.store.snapshot_at(&a, &Default::default()).map(|_| ())?)).await?;
    }
    let name = name.unwrap_or_default().trim_start_matches('/').to_string();
    if !sparkles_runtime::state::valid_name(&name) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("invalid dataset name '{name}'"),
        ));
    }
    // a clone may only create a dataset its caller could then manage
    if p.level(&name) != Some(Level::Admin) {
        let msg = format!("no admin access to the target name /{name}");
        return Ok(sparkles_runtime::auth::forbidden(&p, &msg));
    }
    let in_memory = match kind.as_deref() {
        None | Some("persistent" | "tdb" | "tdb2") => false,
        Some("mem") => true,
        Some(k) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!("type must be persistent or mem, not '{k}'"),
            ));
        }
    };
    let inferences = match inferences.as_deref() {
        None => sparkles_runtime::clone::Inferences::Copy,
        Some(i) => sparkles_runtime::clone::Inferences::parse(i).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("inferences must be copy or drop, not '{i}'"),
            )
        })?,
    };
    let jobs = match jobs.as_deref() {
        None => sparkles_runtime::clone::JobRecords::Drop,
        Some(j) => sparkles_runtime::clone::JobRecords::parse(j).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("jobs must be copy or drop, not '{j}'"),
            )
        })?,
    };
    // The records carry the payloads and principals of every submitter, which only an
    // administrator of the source inspects.
    if jobs == sparkles_runtime::clone::JobRecords::Copy && !p.can(&source, Level::Admin) {
        let msg = format!("copying the job records needs admin access to /{source}");
        return Ok(sparkles_runtime::auth::forbidden(&p, &msg));
    }
    let mode = match mode.as_deref() {
        None => sparkles::store::CloneMode::Auto,
        Some(m) => sparkles::store::CloneMode::parse(m).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("mode must be auto, link or rebuild, not '{m}'"),
            )
        })?,
    };
    if let Some(g) = graphs
        .iter()
        .find(|g| !sparkles_runtime::clone::valid_graph_name(g))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!("graph '{g}' is not default, an absolute IRI or an IRI pattern with *"),
        ));
    }
    // A clone has a new administrator. Authorize each proposal against
    // the source, before it becomes archived history in the destination.
    let allowed = if src.store.is_branch() {
        // Only the dataset's main store owns request definitions.
        Default::default()
    } else {
        src.store
            .merge_requests()?
            .into_iter()
            .filter(|r| crate::merge_requests::visible(&src, &p, r))
            .map(|r| (r.id, r.revision))
            .collect()
    };
    let spec = sparkles_runtime::clone::Spec {
        merge_request_revisions: Some(allowed),
        inferences,
        graphs: (!graphs.is_empty()).then_some(graphs),
        mode,
        at,
        jobs,
    };
    spec.check_jobs(&src.store)?;
    task_start_check(&st, None, &source)?;
    let id = st.next_task_id();
    let reservation = st
        .reserve(&name, &id)
        .map_err(sparkles_runtime::http::errors::conflict)?;
    let st2 = st.clone();
    let target = name.clone();
    let mut audit = sparkles_runtime::audit::PendingClone::new(actor.clone(), name.clone());
    let scope = sparkles_runtime::state::BranchScope::of(&src);
    let task = st.start_task_on(id, "clone", &source, scope, Some(&name), true, move |h| {
        let ctl = h.control();
        let result = st2.catalog.clone_from_reserved(
            &src.dataset,
            reservation,
            &sparkles::catalog::CloneRequest {
                kind: Some(if in_memory {
                    DbType::Mem
                } else {
                    DbType::Persistent
                }),
                spec,
            },
            &ctl,
        );
        let (created, rep) = match result {
            Ok(created) => created,
            Err(error) => {
                audit.failed(error.code());
                return Err(error.into());
            }
        };
        audit.completed(created.dataset_id(), &src.name, &rep);
        drop(created);
        h.set_cancellable(false);
        let mut detail = json!({
            "method": rep.method.name(),
            "rebuildReason": rep.rebuild_reason,
            "type": if in_memory { "mem" } else { "persistent" },
            "quads": rep.quads,
            "graphs": rep.graphs,
            "bytes": rep.bytes,
            "millis": rep.millis,
        });
        if let Some(jobs) = rep.jobs {
            detail["jobs"] = json!(jobs);
        }
        h.set_detail(detail);
        Ok(format!(
            "cloned /{} at commit {} ({} quads) into /{target}",
            src.name, rep.forked_from.seq, rep.quads
        ))
    });
    let location = format!("/api/v1/server/tasks/{}", task.id);
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(task),
    )
        .into_response())
}

pub(super) async fn rename_dataset(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    AdminBody(body): AdminBody,
) -> ApiResult {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    enum Change {
        Name(String),
        State(String),
    }
    let change: Change =
        serde_json::from_slice(&body).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let target = match change {
        Change::State(state) => {
            let uri = match state.as_str() {
                "active" => "/?state=active",
                "offline" => "/?state=offline",
                _ => return Err(err(StatusCode::BAD_REQUEST, "invalid dataset state")),
            };
            let _lease = st.catalog.get_for_request(&name).map_err(|_| {
                err(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "dataset restore in progress",
                )
            })?;
            return fuseki::set_state(State(st), Path(name), uri.parse().unwrap()).await;
        }
        Change::Name(target) => target,
    };
    if !p.has(ServerPerm::ServerAdmin) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "server-admin permission required",
        ));
    }
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let value = json!({"name":target});
    let target = value["name"]
        .as_str()
        .filter(|n| sparkles_runtime::state::valid_name(n))
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "name must be a valid dataset name"))?
        .to_string();
    #[cfg(feature = "auth")]
    if let Some(auth) = &st.auth {
        // A grant or token scope that covers both names, such as `*`, keeps applying
        // after the rename. Only those that cover one name and not the other change
        // who may reach the dataset.
        let mut grants = auth.policy().dataset_grants_changing(&name, &target);
        for token in auth.tokens.list(|t| t.expires_at() > auth.now()) {
            for pattern in token.scope.datasets.keys() {
                if sparkles_runtime::auth::glob(pattern, &name)
                    != sparkles_runtime::auth::glob(pattern, &target)
                {
                    grants.push(format!("token {}: dataset grant {pattern}", token.id));
                }
            }
        }
        grants.sort();
        grants.dedup();
        if !grants.is_empty() {
            return Err(err(
                StatusCode::CONFLICT,
                format!("rename is blocked by grants: {}", grants.join("; ")),
            ));
        }
    }
    let old = name.clone();
    let new = target.clone();
    blocking(move || {
        st.rename(&old, &new)?;
        Ok(())
    })
    .await?;
    Ok((
        [(header::LOCATION, format!("/api/v1/datasets/{target}"))],
        Json(json!({"name": target, "renamedFrom": name})),
    )
        .into_response())
}

pub(super) async fn delete_dataset(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult {
    let actor = sparkles_runtime::audit::Actor::request(&p);
    let mut dispatched = false;
    let result = delete_dataset_inner(st, &name, &actor, &mut dispatched).await;
    if !dispatched && let Err(error) = &result {
        actor.failed("dataset_deleted", Some(&name), error.audit_code());
    }
    result
}

async fn delete_dataset_inner(
    st: Arc<AppState>,
    name: &str,
    actor: &sparkles_runtime::audit::Actor,
    dispatched: &mut bool,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    // the operator declared it on the command line, and the next start would attach it
    // again (spec C19 §5.1)
    if st.get(name).is_some_and(|ds| ds.ephemeral) {
        return Err(err_code(
            StatusCode::CONFLICT,
            "declared-dataset",
            format!(
                "dataset /{name} is declared in the server's configuration (--loc or --mem); remove it there instead"
            ),
        ));
    }
    let st2 = st.clone();
    let n = name.to_string();
    let actor = actor.clone();
    *dispatched = true;
    blocking(move || {
        let result = (|| -> ApiResult {
            let (deleted, identity) = st2.delete_with_audit_identity(&n)?;
            if !deleted {
                return Err(err(StatusCode::NOT_FOUND, format!("no such dataset: /{n}")));
            }
            sparkles_runtime::audit::dataset(
                "dataset_deleted",
                Some(&n),
                identity,
                &actor,
                Default::default(),
            );
            Ok(StatusCode::OK.into_response())
        })();
        if let Err(error) = &result {
            actor.failed("dataset_deleted", Some(&n), error.audit_code());
        }
        result
    })
    .await
}

pub(super) async fn stats(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let reasoning = sparkles_runtime::reasoning::status_json(&st, &ds);
    let derived_table_cache = if p.has(sparkles_runtime::auth::ServerPerm::Metrics) {
        sparkles_runtime::server_memory::derived_table_cache_stats()
    } else {
        None
    };
    // Fuseki's form: `{datasets: {"/ds": counters}}`
    let fuseki = json!({ format!("/{name}"): fuseki::fuseki_stats(&st, &ds) });
    let params = Params::from_query(&uri);
    let at = history::at_param(&params)?;
    let opts = query_options(&st, &ds, &params);
    blocking(move || {
        let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
        let stats = ds.dataset.stats_of(&snap, resolved.as_ref())?;
        let mut body = serde_json::to_value(&stats).unwrap_or_default();
        // what the server adds: the name it serves the dataset under, its quota, the
        // reasoning, spatial index and compaction status, whether it groups commits, and
        // Fuseki's counters
        body["name"] = ds.name.clone().into();
        body["quota"] = (ds.kind == DbType::Persistent)
            .then(|| budgets::quota_json(&ds))
            .into();
        body["reasoning"] = reasoning;
        if let Some(cache) = derived_table_cache {
            body["derivedTableCache"] = cache;
        }
        body["datasets"] = fuseki;
        body["geo"] = sparkles_runtime::geo::status_json(&ds);
        sparkles_runtime::obs::index_health(&mut body, &ds, &p, None);
        body["compaction"] = sparkles_runtime::compaction::status_json(&st, &ds);
        body["groupCommit"] = ds.store.groups_commits().into();
        let resp = with_commit(Json(body).into_response(), &ds, snap.commit);
        Ok(history::history_headers(resp, resolved.as_ref(), &uri))
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/cache/evictions` (extension): drop the dataset's cached query results and
/// its cached remote SERVICE results.
pub(super) async fn clear_cache(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    let c = ds.store.result_cache();
    let (entries, bytes) = (c.entries(), c.bytes());
    let (s_entries, s_bytes) = (c.service.entries(), c.service.bytes());
    c.clear();
    c.service.clear().map_err(Error::from)?;
    Ok(Json(json!({
        "cleared": entries,
        "bytes": bytes,
        "serviceCleared": s_entries,
        "serviceBytes": s_bytes,
    })))
}

/// `/{ds}/prefixes`, after Fuseki's prefixes service, on the runtime layer of the
/// prefixes (spec C20 §5). GET: `?prefix=` → its stored IRI, `?uri=` → the stored
/// prefixes bound to it, neither → all stored prefixes. POST / PUT with `prefix` and
/// `uri` (query, form or JSON body) sets one; DELETE `?prefix=` removes one, and a
/// prefix the settings file declares stays removed. A locked prefix is a `409`.
pub(super) async fn dataset_prefixes(
    State(st): St,
    Path(name): Path<String>,
    principal: Option<Extension<Principal>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let author = sparkles_runtime::settings::http::who(principal);
    let mut params = Params::from_query(&uri);
    match content_type(&headers).as_str() {
        "application/x-www-form-urlencoded" => params.extend_form(&body),
        "application/json" => {
            let j: J = serde_json::from_slice(&body)
                .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
            for k in ["prefix", "uri"] {
                if let Some(v) = j.get(k).and_then(J::as_str) {
                    params.0.push((k.to_string(), v.to_string()));
                }
            }
        }
        _ => {}
    }
    let prefixes = ds.store.prefixes();
    let prefix = params.get("prefix").map(str::to_string);
    let iri = params.get("uri").map(str::to_string);
    if method != Method::GET && method != Method::HEAD && st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let missing = |what: &str| {
        err(
            StatusCode::BAD_REQUEST,
            format!("missing '{what}' parameter"),
        )
    };
    match method {
        Method::GET | Method::HEAD => Ok(match (prefix, iri) {
            (Some(p), _) => match prefixes.get(&p) {
                Some(u) => Json(json!({ "prefix": p, "uri": u })).into_response(),
                None => return Err(err(StatusCode::NOT_FOUND, format!("no prefix '{p}'"))),
            },
            (None, Some(u)) => {
                let bound: Vec<&String> = prefixes
                    .iter()
                    .filter(|(_, v)| **v == u)
                    .map(|(k, _)| k)
                    .collect();
                Json(json!({ "uri": u, "prefixes": bound })).into_response()
            }
            (None, None) => Json(json!({ "prefixes": prefixes })).into_response(),
        }),
        Method::POST | Method::PUT => {
            let p = prefix.ok_or_else(|| missing("prefix"))?;
            let u = iri.ok_or_else(|| missing("uri"))?;
            use sparkles_runtime::settings::prefixes::{FusekiWrite, fuseki_write};
            fuseki_write(
                st.clone(),
                ds.clone(),
                FusekiWrite::Set(p.clone(), u.clone()),
                author,
            )
            .await?;
            Ok(Json(json!({ "prefix": p, "uri": u })).into_response())
        }
        Method::DELETE => {
            let p = prefix.ok_or_else(|| missing("prefix"))?;
            use sparkles_runtime::settings::prefixes::{FusekiWrite, fuseki_write};
            if fuseki_write(
                st.clone(),
                ds.clone(),
                FusekiWrite::Remove(p.clone()),
                author,
            )
            .await?
            {
                Ok(StatusCode::NO_CONTENT.into_response())
            } else {
                Err(err(StatusCode::NOT_FOUND, format!("no prefix '{p}'")))
            }
        }
        _ => Err(err(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")),
    }
}

/// `POST /$/compact/{ds}[?deleteOld=true]`. Fuseki keeps the old storage unless
/// `deleteOld` is given. Sparkles always removes the old generation once neither a
/// reader nor retained history needs it, which is what `deleteOld=true` asks for, so
/// `deleteOld=false` is refused.
pub(super) async fn compact(State(st): St, Path(name): Path<String>, uri: Uri) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    match Params::from_query(&uri).get("deleteOld") {
        None => {}
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => {}
        Some(v) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "deleteOld={v} is not supported: compaction always removes the old \
                     generation once no reader or retained history needs it"
                ),
            ));
        }
    }
    task_start_check(&st, Some("compact"), &name)?;
    let task = sparkles_runtime::compaction::start_compaction(&st, ds, None);
    if uri.path().starts_with("/api/v1/") {
        Ok(sparkles_runtime::http::tasks_ctx::accepted(task))
    } else {
        Ok((
            StatusCode::ACCEPTED,
            [(header::LOCATION, format!("/$/tasks/{}", task.id))],
            Json(task),
        )
            .into_response())
    }
}

/// The body of an archive export. It ends cleanly only for a task that ended as done, so
/// a client never gets a complete archive from an export whose cancellation was accepted.
struct ExportBody {
    inner: axum::body::BodyDataStream,
    done: Arc<AtomicBool>,
    /// the stream gave its end or its error, and only ends from then on
    ended: bool,
    /// dropped after `inner`, when the client leaves
    _cancel: sparkles_runtime::obs::CancelOnDrop,
}

impl futures_util::Stream for ExportBody {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.ended {
            return std::task::Poll::Ready(None);
        }
        let item = std::task::ready!(futures_util::Stream::poll_next(
            std::pin::Pin::new(&mut this.inner),
            cx
        ));
        this.ended = !matches!(item, Some(Ok(_)));
        std::task::Poll::Ready(match item {
            // the task ends before its body does
            None if !this.done.load(std::sync::atomic::Ordering::Acquire) => Some(Err(
                axum::Error::new(std::io::Error::other("the export was cancelled")),
            )),
            item => item,
        })
    }
}

/// `GET /$/export/{ds}[?branch=&at=&timeout=]`: stream one snapshot as an archive. The
/// export is listed as a task until its last byte is sent, so that cancelling the task,
/// closing the connection or passing the deadline each stop it. The deadline counts from
/// the request's arrival, before it waited for query memory. An export takes one of the
/// server's export slots, and is refused with `503` when none is free. A remote clone sends the
/// time it has left as `timeout`, so both servers give up at the same moment.
pub(super) async fn export(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    Extension(limit): Extension<params::RequestDeadline>,
    uri: Uri,
) -> ApiResult {
    if p.view(&name, sparkles_runtime::auth::Endpoint::GspR)
        .is_some()
    {
        return Err(err(
            StatusCode::FORBIDDEN,
            "export requires the complete dataset",
        ));
    }
    let ds = dataset(&st, &name)?;
    let params = Params::from_query(&uri);
    let at = history::at_param(&params)?;
    let deadline = limit.at;
    let branch = (ds.branch_name(), ds.store.branch_id());
    let task = match st.start_export(
        sparkles_runtime::auth::split_branch(&name).0,
        ds.store.owner_dataset_id(),
        branch,
    ) {
        Ok(task) => task,
        Err(ExportRefused::Draining) => {
            return Err(err(StatusCode::SERVICE_UNAVAILABLE, "server draining"));
        }
        Err(ExportRefused::Busy) => {
            let body = json!({
                "error": "too many archive exports are running; try again later",
                "code": "export-busy",
            });
            let mut refused = ApiError(StatusCode::SERVICE_UNAVAILABLE, body).into_response();
            let after = header::HeaderValue::from_static("5");
            refused.headers_mut().insert(header::RETRY_AFTER, after);
            return Ok(refused);
        }
    };
    let (cancel, done) = (task.cancel_flag(), task.done_flag());
    // Dropped with this future or with the response body, whichever the client leaves.
    let guard = sparkles_runtime::obs::CancelOnDrop(cancel.clone());
    let opts = sparkles::store::CloneOptions {
        at,
        deadline,
        cancel: Some(cancel.clone()),
        label: "export".into(),
        ..Default::default()
    };
    // The body ends with the task and at the deadline, although its producer waits for
    // the reader or has finished.
    let control = stream::StreamControl::of_task(cancel.clone(), deadline);
    let stream = stream::serialize_controlled(
        st.limits.max_export_bytes,
        control,
        false,
        stream_timeouts(&st),
        move |w| ds.store.export_archive(w, &opts),
        // A producer that never runs drops the task, which ends it as cancelled.
        move |end| {
            stream_end_log("archive export", &end);
            task.finish(match end.error {
                None => Ok((
                    format!("exported {} bytes", end.bytes),
                    json!({ "bytes": end.bytes, "millis": end.serialize_ms as u64 }),
                )),
                // The body timer also sets the cancel flag, so its own reason comes first.
                Some(e @ (sparkles::Error::Timeout | sparkles::Error::BudgetExceeded(_))) => Err(e),
                Some(_)
                    if end.disconnected || cancel.load(std::sync::atomic::Ordering::Relaxed) =>
                {
                    Err(sparkles::Error::Cancelled)
                }
                Some(e) => Err(e),
            });
        },
    )
    .await
    .map_err(|e| params::with_timeout(e, Some(limit.timeout)))?;
    let abort = stream.abort_handle();
    let body = match stream {
        stream::Serialized::Whole { body, .. } => axum::body::Body::from(body),
        stream::Serialized::Streamed(body) | stream::Serialized::Timed { body, .. } => body,
    };
    let body = axum::body::Body::from_stream(ExportBody {
        inner: body.into_data_stream(),
        done,
        ended: false,
        _cancel: guard,
    });
    let mut response = (
        [(header::CONTENT_TYPE, sparkles::cloning::ARCHIVE_MEDIA_TYPE)],
        body,
    )
        .into_response();
    if let Some(abort) = abort {
        response.extensions_mut().insert(abort);
    }
    Ok(response)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteArchive {
    url: String,
    branch: Option<String>,
    at: Option<String>,
    credential: Option<String>,
}

/// Open the export of a remote dataset, which both servers end at `deadline`.
async fn remote_archive(
    st: &AppState,
    remote: RemoteArchive,
    deadline: std::time::Instant,
) -> ApiResult<axum::body::Body> {
    let invalid = || err(StatusCode::BAD_REQUEST, "expected a remote dataset URL");
    let mut url = url::Url::parse(&remote.url).map_err(|_| invalid())?;
    if url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.scheme(), "http" | "https")
    {
        return Err(invalid());
    }
    let dataset = url
        .path_segments()
        .and_then(|mut p| p.next_back())
        .filter(|d| sparkles_runtime::state::valid_name(d))
        .ok_or_else(invalid)?
        .to_owned();
    let token = remote
        .credential
        .map(|key| {
            sparkles_runtime::resources::load::archive_credential(&st.data_dir, url.as_str(), &key)
        })
        .transpose()?;
    url.path_segments_mut()
        .map_err(|_| invalid())?
        .pop()
        .extend(["api", "v1", "datasets", &dataset, "archive"]);
    if let Some(branch) = remote.branch {
        url.query_pairs_mut().append_pair("branch", &branch);
    }
    if let Some(at) = remote.at {
        url.query_pairs_mut().append_pair("at", &at);
    }
    // The source runs the export as its own task. A source that cannot see this server
    // disconnect still stops on time.
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    if left.is_zero() {
        return Err(sparkles::Error::Timeout.into());
    }
    url.query_pairs_mut()
        .append_pair("timeout", &format!("{:.3}", left.as_secs_f64().max(0.001)));
    let policy = &st.outbound;
    let download = policy
        .open_source_download(url.as_str(), deadline, 0, token.as_deref())
        .await?;
    if download.status() != StatusCode::OK {
        return Err(err(
            StatusCode::BAD_GATEWAY,
            format!("remote export returned {}", download.status()),
        ));
    }
    let limit = policy.max_response_bytes.min(policy.max_request_bytes);
    let chunks =
        futures_util::stream::try_unfold((download, limit), |(mut download, left)| async move {
            let Some(chunk) = download.chunk().await? else {
                return Ok::<_, sparkles::Error>(None);
            };
            let bytes = chunk.as_ref();
            let left = left.checked_sub(bytes.len() as u64).ok_or_else(|| {
                sparkles::Error::invalid("remote archive exceeds outbound byte budget")
            })?;
            let bytes = Bytes::copy_from_slice(bytes);
            drop(chunk);
            Ok(Some((bytes, (download, left))))
        });
    Ok(axum::body::Body::from_stream(chunks))
}

/// Where a clone task gets its archive from.
enum ArchiveSource {
    /// The request's handler receives the upload and hands it over whole.
    Upload(tokio::sync::oneshot::Receiver<sparkles::Result<Spooled>>),
    Remote(RemoteArchive),
}

/// What a clone task reports for a transfer that failed with `e`.
fn transfer_error(what: &str, e: &ApiError) -> sparkles::Error {
    match e.status() {
        StatusCode::REQUEST_TIMEOUT => sparkles::Error::Timeout,
        status => sparkles::Error::invalid(format!("{what} failed ({status})")),
    }
}

/// Wait for `work` on a task's thread until the task is cancelled or its deadline passes.
/// Dropping `work` then closes its connection and removes its temporary file.
fn wait_transfer<T>(
    runtime: &tokio::runtime::Handle,
    ctl: &sparkles::task::Control,
    work: impl Future<Output = sparkles::Result<T>>,
) -> sparkles::Result<T> {
    runtime.block_on(async {
        tokio::pin!(work);
        loop {
            ctl.check()?;
            tokio::select! {
                answer = &mut work => break answer,
                _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
            }
        }
    })
}

/// The clone task that a request uploads an archive for. While the task waits for a slot
/// nothing else would end it when the upload fails, so dropping this before the upload is
/// complete, as a client that disconnects does, takes the task out of the queue and
/// releases the name of the new dataset. A task that has started sees the end of the
/// upload itself.
struct PendingUpload<'a> {
    st: &'a AppState,
    task: Option<&'a str>,
}

impl PendingUpload<'_> {
    /// The task has the whole archive.
    fn delivered(mut self) {
        self.task = None;
    }

    fn failed(mut self, error: sparkles::Error) {
        if let Some(id) = self.task.take() {
            self.st.fail_queued(id, error);
        }
    }
}

impl Drop for PendingUpload<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.task {
            self.st.fail_queued(id, upload_interrupted());
        }
    }
}

fn upload_interrupted() -> sparkles::Error {
    sparkles::Error::invalid("the archive upload was interrupted")
}

/// Import an uploaded or remote archive as a clone task. The task is listed, and can be
/// cancelled, before the first byte of the archive arrives.
async fn transfer(
    st: Arc<AppState>,
    source: String,
    p: Principal,
    name: &str,
    body: Option<axum::body::Body>,
    remote: Option<RemoteArchive>,
) -> ApiResult {
    let name = name.trim_start_matches('/').to_owned();
    if !sparkles_runtime::state::valid_name(&name) {
        return Err(err(StatusCode::BAD_REQUEST, "invalid target name"));
    }
    if p.level(&format!("{name}@main")) != Some(Level::Admin) {
        return Err(err(StatusCode::FORBIDDEN, "target admin access required"));
    }
    if remote.is_some() && !p.has(ServerPerm::Federate) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "remote clone requires the federate permission",
        ));
    }
    task_start_check(&st, None, &source)?;
    let id = st.next_task_id();
    let reservation = st
        .reserve(&name, &id)
        .map_err(sparkles_runtime::http::errors::conflict)?;
    // The handler reads an upload while the task waits for it, so a task that is still
    // queued does not stall the client. Remote downloads run inside the task.
    let (upload, data) = match (body, remote) {
        (Some(body), None) => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (Some((body, tx)), ArchiveSource::Upload(rx))
        }
        (None, Some(r)) => (None, ArchiveSource::Remote(r)),
        _ => return Err(err(StatusCode::BAD_REQUEST, "choose one archive source")),
    };
    let runtime = tokio::runtime::Handle::current();
    let server = st.clone();
    let mut audit = sparkles_runtime::audit::PendingClone::new(
        sparkles_runtime::audit::Actor::request(&p),
        name.clone(),
    );
    let from = source.clone();
    let task = st.start_task_opts(id, "clone", &source, Some(&name), true, move |handle| {
        let ctl = handle.control();
        let (code, data) = match data {
            ArchiveSource::Upload(upload) => {
                ctl.progress.report(0.01, "receiving archive");
                let received = wait_transfer(&runtime, &ctl, async {
                    // The handler goes away with its client.
                    upload.await.unwrap_or_else(|_| Err(upload_interrupted()))
                });
                ("archive-upload", received)
            }
            ArchiveSource::Remote(remote) => {
                ctl.progress.report(0.01, "downloading remote archive");
                let policy = &server.outbound;
                let deadline = std::time::Instant::now()
                    + server
                        .default_timeout
                        .min(policy.timeout)
                        .min(policy.request_timeout);
                let mut limited = ctl.clone();
                limited.deadline = Some(deadline);
                let received = wait_transfer(&runtime, &limited, async {
                    let download = async {
                        let body = remote_archive(&server, remote, deadline).await?;
                        spool(body, &mut BodyBudget::new(&server.limits)).await
                    };
                    download.await.map_err(|e| {
                        // Whichever side noticed first, the shared deadline is the reason.
                        if std::time::Instant::now() >= deadline {
                            sparkles::Error::Timeout
                        } else {
                            transfer_error("remote archive", &e)
                        }
                    })
                });
                ("archive-download", received)
            }
        };
        if data.is_err() {
            audit.failed(code);
        }
        let data = data?;
        ctl.progress.report(0.3,"building archive");
        let mut reader: Box<dyn std::io::Read + '_> = match &data {
            Spooled::Memory(bytes, _) => Box::new(bytes.as_slice()),
            Spooled::File(file) => Box::new(std::io::BufReader::new(file.reopen()?)),
        };
        let result = server.catalog.import_archive_reserved(&mut reader, reservation, &server.store_opts, &ctl, || handle.begin_publication());
        let (created, report) = match result {
            Ok(result) => result,
            Err(e) => { audit.failed(e.code()); return Err(e.into()); }
        };
        audit.completed(created.dataset_id(), &from, &report);
        handle.set_detail(json!({"method":"rebuild","type":"persistent","quads":report.quads,
            "graphs":report.graphs,"bytes":report.bytes,"millis":report.millis,"forkedFrom":report.forked_from}));
        Ok(format!("imported {} quads", report.quads))
    });
    if let Some((body, mut tx)) = upload {
        let pending = PendingUpload {
            st: &st,
            task: Some(&task.id),
        };
        let mut budget = BodyBudget::new(&st.limits);
        let received = tokio::select! {
            received = spool(body, &mut budget) => received,
            // The task drops its receiver when it is cancelled, queued or running.
            () = tx.closed() => Err(sparkles::Error::Cancelled.into()),
        };
        let failure = match received {
            Ok(data) => {
                pending.delivered();
                tx.send(Ok(data))
                    .err()
                    .map(|_| ApiError::from(sparkles::Error::Cancelled))
            }
            Err(e) => {
                // A queued task may start meanwhile, and then takes the error from here.
                let _ = tx.send(Err(transfer_error("archive upload", &e)));
                pending.failed(transfer_error("archive upload", &e));
                Some(e)
            }
        };
        if let Some(e) = failure {
            // The client may retry at once, so answer after a running task releases the
            // name.
            for _ in 0..200 {
                if st.reserved_by(&name).as_deref() != Some(&task.id) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            return Err(e);
        }
    }
    Ok((
        StatusCode::ACCEPTED,
        [(
            header::LOCATION,
            format!("/api/v1/server/tasks/{}", task.id),
        )],
        Json(task),
    )
        .into_response())
}
