//! Graph overview (spec U06 Phase 2): `POST /api/v1/datasets/{ds}/graph/groups` answers with
//! [`sparkles::overview`], which groups the instances of
//! a class, or of a group from an earlier answer, by community, by a property's values or
//! into the members themselves, and counts the edges between the groups, to the sibling
//! groups and to the other classes. With `by: {reports}` it groups the whole dataset by
//! the GraphRAG community hierarchy of spec C22 instead, reading the reports graph that
//! the dataset's GraphRAG settings name, on main only. The library reads that graph only
//! when the caller's view proves it by C22 §6.3, as the GraphRAG routes do, and otherwise
//! answers that the grouping is unavailable with nothing from the reports.
//!
//! Every count comes from SPARQL queries run under the caller's view through the query
//! endpoint, with the request's memory grant, its deadline and the cancellation of a
//! client that goes away, so an answer never holds a class, a count or a member that a
//! SPARQL query of the same caller could not read. A group id encodes the class and the
//! partitions that lead to the group, so a later request can name it without server
//! state. Answers are cached per branch, commit, view and request in a small bounded
//! cache.
//!
//! `POST /api/v1/datasets/{ds}/graph/facets` answers with [`sparkles::overview::facets_at`] in the same
//! way, under the same view, budgets and cache.
//!
//! Authorization (the route table in `auth/routes.rs`): `read` on `{ds}` through the
//! query endpoint, for both routes.

use super::{ApiResult, Params, QueryBody, St, blocking, dataset, err};
use axum::Extension;
use axum::Json;
use axum::extract::Path;
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use serde_json::Value as J;
use sparkles_runtime::auth::{Endpoint, Principal};
use std::sync::Arc;
use std::time::Instant;

pub(super) mod cache;

use sparkles::overview::{FacetsRequest, GroupsRequest};

/// The RDFS on read the queries use, for the cache key: a setting can change without a
/// commit. A fixed schema is named by a hash of its content, a graph source by its graph,
/// whose content the commit already names.
pub(crate) fn rdfs_key(rdfs: Option<&sparkles::sparql::rdfs::RdfsOnRead>) -> String {
    use sparkles::sparql::rdfs::RdfsSchema;
    use std::hash::{Hash, Hasher};
    match rdfs.map(|r| &r.source) {
        None => String::new(),
        Some(sparkles::sparql::rdfs::SchemaSource::Graph(g)) => format!("rdfs:graph:{g:?}"),
        Some(sparkles::sparql::rdfs::SchemaSource::Fixed(schema)) => {
            // the hash of a schema is computed once: a schema is immutable, and the weak
            // reference keeps its allocation, so an equal pointer is the same schema
            static MEMO: parking_lot::Mutex<Vec<(std::sync::Weak<RdfsSchema>, String)>> =
                parking_lot::const_mutex(Vec::new());
            let mut memo = MEMO.lock();
            memo.retain(|(w, _)| w.strong_count() > 0);
            if let Some((_, k)) = memo
                .iter()
                .find(|(w, _)| std::ptr::eq(w.as_ptr(), Arc::as_ptr(schema)))
            {
                return k.clone();
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{schema:?}").hash(&mut h);
            let key = format!("rdfs:fixed:{:016x}", h.finish());
            if memo.len() >= 16 {
                memo.remove(0);
            }
            memo.push((Arc::downgrade(schema), key.clone()));
            key
        }
    }
}

/// `POST /api/v1/datasets/{ds}/graph/groups`
pub(super) async fn groups(
    st: St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let j: J = serde_json::from_slice(&body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    let mut req = GroupsRequest::from_json(&j)?;
    if req.reads_reports() {
        // the reports belong to main (spec C22 §6.5), and the settings name their graph
        req.check_branch(&ds.store.branch_name())?;
    }
    let params = Params::from_query(&uri);
    let mut opts = super::CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    super::query_reasoning(&st, &ds, &params, &mut opts)?;
    // Profiles and rule sources can change independently of a data commit.
    let cacheable = opts.reasoning.is_none();
    // one deadline for every query of the answer
    let timeout = opts.timeout.unwrap_or(st.default_timeout);
    opts.deadline = Some(Instant::now() + timeout);
    // a client that disconnects drops this future: the flag stops the query running
    let (cancel, _cancel_on_drop) = super::cancel_on_drop();
    opts.cancel = Some(cancel);
    blocking(move || {
        let started = Instant::now();
        let (snap, _) = super::history::snapshot_for(&ds, req.at.as_ref(), &opts)?;
        if req.reads_reports() {
            use sparkles_runtime::graphrag::configurations;
            // the graph that the request or the default report configuration names (spec
            // C22b), judged in the snapshot that is read. This comes before the cache, whose
            // key does not hold the settings, and a withheld graph is not queried at all.
            let named = req.named_reports_graph()?;
            let reports = configurations::reports_graph_at(&st, &ds, &snap, named.as_deref());
            // also for a withheld graph, whose coverage decides on the reason that is given
            req.default_reports_graph(&reports.graph);
            if !reports.available {
                let answer = sparkles::overview::withheld_groups(&snap, &req, &opts)?;
                return Ok(Json(answer).into_response());
            }
        }
        let ev_key = snap.evidence_visibility_key();
        let key = cache::Key {
            branch: ds.store.branch_id(),
            commit: snap.commit,
            view: cache::view_key(opts.graphs.as_ref()),
            // the dataset a request names with default-graph-uri and named-graph-uri,
            // the inferred overlay, and any active evidence projection visibility config
            extra: format!(
                "{:?}|{:?}|{:?}|{}|{}|{}",
                opts.default_graph_uris,
                opts.named_graph_uris,
                opts.default_graph_extra,
                opts.exclude_inferred_from_union,
                rdfs_key(opts.rdfs.as_deref()),
                ev_key.as_deref().unwrap_or("")
            ),
            request: req.key(),
        };
        if cacheable && let Some(hit) = cache::get(&key) {
            return Ok(Json((*hit).clone()).into_response());
        }
        let answer = sparkles::overview::groups_at(snap, &req, &opts)
            .map_err(|e| super::with_timeout(e.into(), Some(timeout)))?;
        tracing::debug!(target: "sparkles::http::graph", "/{}: groups answered in {:?}", ds.name, started.elapsed());
        if cacheable {
            cache::put(key, Arc::new(answer.clone()));
        }
        Ok(Json(answer).into_response())
    })
    .await
}

/// `POST /api/v1/datasets/{ds}/graph/facets` (spec U11 §3.2): the facet histograms of a class, of a
/// list of IRIs or of the values of a query's variable, with brushes that filter each
/// other, from [`sparkles::overview::facets_at`]. It runs as the groups route does, under
/// the caller's view through the query endpoint, with one deadline, the request's memory
/// grant and the cancellation of a client that goes away, and it shares that route's
/// answer cache.
pub(super) async fn facets(
    st: St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    uri: Uri,
    QueryBody(body): QueryBody,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let j: J = serde_json::from_slice(&body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    let req = FacetsRequest::from_json(&j)?;
    let params = Params::from_query(&uri);
    let mut opts = super::CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    super::query_reasoning(&st, &ds, &params, &mut opts)?;
    // Profiles and rule sources can change independently of a data commit.
    let cacheable = opts.reasoning.is_none();
    let timeout = opts.timeout.unwrap_or(st.default_timeout);
    opts.deadline = Some(Instant::now() + timeout);
    let (cancel, _cancel_on_drop) = super::cancel_on_drop();
    opts.cancel = Some(cancel);
    blocking(move || {
        let started = Instant::now();
        let (snap, _) = super::history::snapshot_for(&ds, req.at.as_ref(), &opts)?;
        let ev_key = snap.evidence_visibility_key();
        let key = cache::Key {
            branch: ds.store.branch_id(),
            commit: snap.commit,
            view: cache::view_key(opts.graphs.as_ref()),
            // a query set reads the prefixes and base the request's options give it,
            // plus any active evidence projection visibility config
            extra: format!(
                "{:?}|{:?}|{:?}|{}|{}|{:?}|{:?}|{}",
                opts.default_graph_uris,
                opts.named_graph_uris,
                opts.default_graph_extra,
                opts.exclude_inferred_from_union,
                rdfs_key(opts.rdfs.as_deref()),
                opts.base_iri,
                opts.prefixes,
                ev_key.as_deref().unwrap_or("")
            ),
            request: req.key(),
        };
        if cacheable && let Some(hit) = cache::get(&key) {
            return Ok(Json((*hit).clone()).into_response());
        }
        let answer = sparkles::overview::facets_at(snap, &req, &opts)
            .map_err(|e| super::with_timeout(e.into(), Some(timeout)))?;
        tracing::debug!(target: "sparkles::http::graph", "/{}: facets answered in {:?}", ds.name, started.elapsed());
        if cacheable {
            cache::put(key, Arc::new(answer.clone()));
        }
        Ok(Json(answer).into_response())
    })
    .await
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod facets_tests;
