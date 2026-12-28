//! Full-text index administration and search HTTP handlers.

use super::*;
#[cfg(feature = "text")]
use sparkles::store::AuxiliaryIndex;
#[cfg(feature = "text")]
use sparkles_runtime::settings::index::TextInput;

#[cfg(feature = "text")]
fn invalid_text(e: impl std::fmt::Display) -> ApiError {
    err(
        StatusCode::BAD_REQUEST,
        format!("invalid text configuration: {e}"),
    )
}

#[cfg(feature = "text")]
pub(super) async fn text_status(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(match ds.dataset.indexes().text().status() {
        Some(s) => serde_json::to_value(s).unwrap(),
        None => {
            let mut doc = json!({ "enabled": false });
            sparkles_runtime::obs::index_health(&mut doc, &ds, &p, Some(AuxiliaryIndex::Text));
            doc
        }
    }))
}

/// `PUT /api/v1/datasets/{ds}/indexes/text`: enable (or reconfigure) full-text search; the body is the
/// configuration (empty: defaults). The index is built in a background task.
#[cfg(feature = "text")]
pub(super) async fn text_enable(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let cfg: sparkles::text::TextConfig = if body.iter().all(u8::is_ascii_whitespace) {
        Default::default()
    } else {
        serde_json::from_slice::<TextInput>(&body)
            .map_err(invalid_text)?
            .into_config()
            .map_err(invalid_text)?
    };
    task_start_check(&st, Some("text-rebuild"), &name)?;
    let task = start_build(&st, &name, &ds.clone(), move |h| {
        let s = build_text(h, &ds, "building the full-text index", |text| {
            text.enable(cfg)
        })?;
        Ok(format!("full-text index: {} documents", s.docs))
    });
    Ok(sparkles_runtime::http::tasks_ctx::accepted(task))
}

/// Start a build task of the index of `ds`, which the grants on its branch cover.
#[cfg(feature = "text")]
fn start_build(
    st: &Arc<AppState>,
    name: &str,
    ds: &sparkles_runtime::state::Dataset,
    work: impl FnOnce(&sparkles_runtime::state::TaskHandle) -> anyhow::Result<String> + Send + 'static,
) -> sparkles_runtime::state::Task {
    let scope = sparkles_runtime::state::BranchScope::of(ds);
    let id = st.next_task_id();
    st.start_task_on(id, "text-rebuild", name, scope, None, false, work)
}

/// Run `build`, whose progress becomes that of task `h` in phase `what`.
#[cfg(feature = "text")]
fn build_text(
    h: &sparkles_runtime::state::TaskHandle,
    ds: &sparkles_runtime::state::Dataset,
    what: &str,
    build: impl FnOnce(&sparkles::handles::TextIndex) -> sparkles::Result<sparkles::text::TextStatus>,
) -> sparkles::Result<sparkles::text::TextStatus> {
    let text = ds.dataset.indexes().text();
    h.progress(0.0, what);
    let sampled = text.clone();
    sparkles::progress::observed(
        || build(&text),
        move || sampled.build_progress(),
        |p| h.measured(p, sparkles::task::TEXT_INDEX_COUNTED, what),
    )
}

#[cfg(feature = "text")]
pub(super) async fn text_disable(State(st): St, Path(name): Path<String>) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        ds.dataset.indexes().text().disable()?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

#[cfg(feature = "text")]
pub(super) async fn text_rebuild(State(st): St, Path(name): Path<String>) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    ds.store
        .snapshot()
        .check_index_config(AuxiliaryIndex::Text)?;
    if !ds.dataset.indexes().text().enabled() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "full-text search is not enabled",
        ));
    }
    task_start_check(&st, Some("text-rebuild"), &name)?;
    let task = start_build(&st, &name, &ds.clone(), move |h| {
        let s = build_text(h, &ds, "rebuilding the full-text index", |text| {
            text.rebuild()
        })?;
        Ok(format!("full-text index: {} documents", s.docs))
    });
    Ok(sparkles_runtime::http::tasks_ctx::accepted(task))
}

/// `GET` or `POST /api/v1/datasets/{ds}/search/text?q=&predicate=&lang=&graph=&limit=&highlight=`: the best hits
/// of a `text:query`, each with its subject, score, literal, predicate and graph, and,
/// unless `highlight=false`, an HTML snippet of the literal with the matches in `<mark>`.
#[cfg(feature = "text")]
pub(super) async fn text_search(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    method: Method,
    uri: Uri,
    QueryBody(body): QueryBody,
) -> ApiResult {
    use oxrdf::NamedNode;
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    if method == Method::POST {
        params.extend_form(&body);
    }
    let bad = |m: String| err(StatusCode::BAD_REQUEST, m);
    let q = params
        .get("q")
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| bad("q: required".into()))?
        .to_string();
    let limit = match params.get("limit") {
        None => 20,
        Some(l) => match l.parse::<usize>() {
            Ok(n) if (1..=1000).contains(&n) => n,
            _ => return Err(bad("limit: between 1 and 1000".into())),
        },
    };
    let iri =
        |k: &str, v: &str| NamedNode::new(v).map_err(|_| bad(format!("{k}: {v:?} is not an IRI")));
    let predicates = params
        .all("predicate")
        .iter()
        .map(|v| iri("predicate", v))
        .collect::<ApiResult<Vec<NamedNode>>>()?;
    let lang = params.get("lang").map(str::to_string);
    if let Some(l) = &lang
        && (l.is_empty() || !l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
    {
        return Err(bad(format!("lang: {l:?} is not a language tag")));
    }
    let graph = params.get("graph").map(|g| iri("graph", g)).transpose()?;
    let options = CallerContext::for_caller(&st, &ds, &p)
        .options(&params, sparkles_runtime::auth::Endpoint::Query);
    let search = sparkles::handles::TextSearch {
        query: q,
        predicates,
        lang,
        graph,
        limit,
        highlight: params.get("highlight").is_none_or(truthy),
        options,
    };
    blocking(move || {
        let hits = ds.dataset.indexes().text().search(&search)?;
        let mut body = serde_json::to_value(&hits).unwrap_or_default();
        body["dataset"] = ds.name.clone().into();
        Ok(with_commit(Json(body).into_response(), &ds, hits.commit))
    })
    .await
}

/// The `text` option of `POST /$/datasets`: `true` (the defaults), a `TextConfig`, or
/// absent / `false` / `null` for none.
#[cfg(feature = "text")]
pub(super) fn text_create_option(v: &J) -> ApiResult<Option<sparkles::text::TextConfig>> {
    match v {
        J::Null | J::Bool(false) => Ok(None),
        J::Bool(true) => Ok(Some(Default::default())),
        J::Object(_) => serde_json::from_value::<TextInput>(v.clone())
            .map_err(invalid_text)?
            .into_config()
            .map(Some)
            .map_err(invalid_text),
        _ => Err(err(
            StatusCode::BAD_REQUEST,
            "text must be true, false or a configuration object",
        )),
    }
}

/// Without the `text` feature, any request for full-text search is `501`.
#[cfg(not(feature = "text"))]
pub(super) fn text_create_option(v: &J) -> ApiResult<Option<()>> {
    match v {
        J::Null | J::Bool(false) => Ok(None),
        J::Bool(true) | J::Object(_) => Err(sparkles::text::not_built().into()),
        _ => Err(err(
            StatusCode::BAD_REQUEST,
            "text must be true, false or a configuration object",
        )),
    }
}

#[cfg(not(feature = "text"))]
pub(super) async fn text_search() -> ApiResult {
    Err(sparkles::text::not_built().into())
}

#[cfg(not(feature = "text"))]
pub(super) async fn text_status() -> ApiResult<Json<J>> {
    Err(sparkles::text::not_built().into())
}
#[cfg(not(feature = "text"))]
pub(super) async fn text_enable() -> ApiResult {
    Err(sparkles::text::not_built().into())
}
#[cfg(not(feature = "text"))]
pub(super) async fn text_disable() -> ApiResult {
    Err(sparkles::text::not_built().into())
}
#[cfg(not(feature = "text"))]
pub(super) async fn text_rebuild() -> ApiResult {
    Err(sparkles::text::not_built().into())
}
