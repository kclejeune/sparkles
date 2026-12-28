//! What uses a catalog resource and what its files cost (spec C30, phase 3B).
//!
//! Nothing here is stored. The bindings come from the verified source manifests of the
//! datasets that the caller may read, and the sizes from the source store, so the answer
//! after a restart equals the one before it.

use super::export::{self, Graphs};
use super::grants::View;
use super::{Pin, Resource, find, load, mirror, recipe};
use crate::auth::{Endpoint, Level, Principal};
use crate::http::{ApiResult, blocking};
use crate::state::{AppState, Dataset};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Serialize;
use serde_json::json;
use sparkles::access::GraphAccess;
use sparkles::guard::WriteOptions;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

/// The most graph names that one dataset's walk remembers.
const MAX_GRAPHS: usize = 100_000;

/// A distribution of a version.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct File {
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    /// The raw size, when the catalog or the store knows it.
    logical_bytes: Option<u64>,
    /// `None`: the store does not hold it for this distribution.
    stored_bytes: Option<u64>,
    pinned: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionFiles {
    version: String,
    files: Vec<File>,
}

/// A file that a graph was last loaded from.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Binding {
    dataset: String,
    graph: String,
    commit: u64,
    version: String,
    sha256: String,
    logical_bytes: Option<u64>,
    /// Whether only a promotion writes the graph.
    mirror: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    resource: String,
    versions: Vec<VersionFiles>,
    bindings: Vec<Binding>,
    /// The sum over the bindings whose size is known.
    logical_bytes: u64,
    /// The stored bytes of each distinct digest of the versions, counted in full.
    stored_bytes: u64,
    /// Whether the provenance of every readable dataset was read.
    complete: bool,
}

/// The current bindings of the `wanted` pins in one dataset, for a caller that reads whole
/// graphs. The server reads them without a view.
/// Returns whether the provenance is complete.
fn bindings(
    st: &AppState,
    access: Option<Arc<GraphAccess>>,
    name: &str,
    ds: &Dataset,
    wanted: &dyn Fn(&Pin) -> bool,
    opts: &WriteOptions,
    out: &mut Vec<Binding>,
) -> ApiResult<bool> {
    if access.as_ref().is_some_and(|v| v.hides_triples()) {
        return Ok(true);
    }
    let store = &ds.store;
    match load::has_manifests(store) {
        Ok(true) => {}
        Ok(false) => return Ok(true),
        Err(_) => return Ok(false),
    }
    let mirrored = mirror::settings(store).ok().flatten();
    // a mirror can hold an empty version
    let promoted = |graph: &str, seq: u64| {
        mirrored
            .as_ref()
            .is_some_and(|m| m.graph == graph && seq > m.since)
            && access.as_ref().is_none_or(|v| v.read.allows_iri(graph))
    };
    let snapshot = store.snapshot();
    let mut through = store.head_commit().seq;
    let mut complete = !store.source_provenance_unknown_at(through)
        && store.source_provenance_break(through).is_none();
    let mut current =
        export::snapshot_coverage(&snapshot, access.as_deref(), export::GraphSelection::All);
    // The newest manifest that names a graph is its binding.
    let mut resolved = BTreeSet::new();
    loop {
        let commits = store.source_manifest_commits(through, 128);
        let Some(oldest) = commits.last().copied() else {
            return Ok(complete);
        };
        for seq in commits {
            opts.check()?;
            let Ok(manifest) = load::read_manifest_for_export(&st.resources, store, seq) else {
                complete = false;
                continue;
            };
            let mut matched = BTreeSet::new();
            for (graph, pins) in &manifest.graphs {
                if !resolved.insert(graph.clone()) || !pins.iter().any(wanted) {
                    continue;
                }
                if promoted(graph, seq) || current(Graphs::Named(graph))? {
                    matched.insert(graph.as_str());
                }
            }
            if matched.is_empty() {
                continue;
            }
            let Ok(full) = load::read_manifest(store, seq) else {
                complete = false;
                continue;
            };
            for f in &full.plan.files {
                if wanted(&f.source) && matched.contains(f.graph.as_str()) {
                    out.push(Binding {
                        dataset: name.to_owned(),
                        graph: f.graph.clone(),
                        commit: seq,
                        version: f.source.version.clone(),
                        sha256: f.sha256.to_ascii_lowercase(),
                        logical_bytes: f.byte_size,
                        mirror: mirrored.as_ref().is_some_and(|m| m.graph == f.graph),
                    });
                }
            }
        }
        if resolved.len() > MAX_GRAPHS {
            return Ok(false);
        }
        let Some(next) = oldest.checked_sub(1) else {
            return Ok(complete);
        };
        through = next;
    }
}

/// The digests that the store keeps for the server itself: those of the version that each
/// mirror holds, and those of a retired version while a graph or a schedule depends on it.
/// When the provenance of a dataset is not known, every retired version keeps its files.
pub(super) fn retained(st: &AppState, opts: &WriteOptions) -> ApiResult<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let datasets = st.datasets();
    for ds in datasets.values() {
        opts.check()?;
        let Ok(Some(mirrored)) = mirror::settings(&ds.store) else {
            continue;
        };
        match mirror::current(st, &ds.store, &mirrored, opts) {
            Ok(Some((_, plan))) => {
                out.extend(plan.files.iter().map(|f| f.sha256.to_ascii_lowercase()));
            }
            Ok(None) => {}
            // the manifest is unreadable, unless the request ended
            Err(_) => opts.check()?,
        }
    }

    // without a readable catalog nothing is fetched, so nothing is evicted
    let Ok(catalog) = st.resources.read_for_export() else {
        return Ok(out);
    };
    let mut retired: BTreeMap<Pin, Vec<String>> = BTreeMap::new();
    for r in &catalog.resources {
        for v in r.versions.iter().filter(|v| v.retired.is_some()) {
            let digests = v.input.distributions.iter();
            let digests: Vec<_> = digests
                .filter_map(|d| Some(d.sha256.as_ref()?.to_ascii_lowercase()))
                .collect();
            let checked = r
                .current()
                .is_some_and(|c| c.input.version == v.input.version)
                && st.resources.monitor.scheduled(r);
            if checked {
                out.extend(digests);
                continue;
            }
            let pin = Pin {
                resource: r.id.clone(),
                version: v.input.version.clone(),
            };
            retired.insert(pin, digests);
        }
    }
    if retired.is_empty() {
        return Ok(out);
    }
    let mut found = Vec::new();
    let mut complete = st.unavailable_datasets().is_empty();
    let wanted = |pin: &Pin| retired.contains_key(pin);
    for (name, ds) in &datasets {
        complete &= bindings(st, None, name, ds, &wanted, opts, &mut found)?;
    }
    if complete {
        out.extend(found.into_iter().map(|b| b.sha256));
    } else {
        out.extend(retired.into_values().flatten());
    }
    Ok(out)
}

/// The usage of a resource that the caller sees, over the datasets that it may read.
pub fn usage(
    st: &AppState,
    p: &Principal,
    view: &View,
    id: &str,
    opts: &WriteOptions,
) -> ApiResult<Usage> {
    view.reads(id)?;
    let catalog = st.resources.read()?;
    let resource: &Resource = find(&catalog, id).ok_or_else(|| super::no_such(id))?;
    let mut found = Vec::new();
    let mut complete = true;
    for info in st.catalog.list() {
        opts.check()?;
        if !p.can_at(&info.name, Endpoint::Query, Level::Read) {
            continue;
        }
        complete &= match st.get(&info.name) {
            Some(ds) => {
                let access = p.view(&info.name, Endpoint::Query);
                let wanted = |pin: &Pin| pin.resource == id;
                bindings(st, access, &info.name, &ds, &wanted, opts, &mut found)?
            }
            None => false,
        };
    }
    found.sort_by(|a, b| {
        (&a.dataset, &a.graph, &a.version, &a.sha256)
            .cmp(&(&b.dataset, &b.graph, &b.version, &b.sha256))
    });

    let mut wanted: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for d in resource
        .versions
        .iter()
        .flat_map(|v| &v.input.distributions)
    {
        if let Some(digest) = &d.sha256 {
            wanted
                .entry(digest.to_ascii_lowercase())
                .or_default()
                .insert(recipe::hash(d.url.as_bytes()));
        }
    }
    let sizes = load::measure(st, &wanted, opts)?;
    let pins = load::pins(st, opts)?;
    let logical = |digest: &str| sizes.get(digest).map(|s| s.logical);
    let versions = resource
        .versions
        .iter()
        .map(|v| VersionFiles {
            version: v.input.version.clone(),
            files: v
                .input
                .distributions
                .iter()
                .map(|d| {
                    let sha256 = d.sha256.as_ref().map(|s| s.to_ascii_lowercase());
                    let digest = sha256.as_deref().unwrap_or_default();
                    File {
                        url: d.url.clone(),
                        logical_bytes: d.byte_size.or_else(|| logical(digest)),
                        stored_bytes: sizes.get(digest).map(|s| s.stored),
                        pinned: pins.contains(digest),
                        sha256,
                    }
                })
                .collect(),
        })
        .collect();
    for b in &mut found {
        b.logical_bytes = b.logical_bytes.or_else(|| logical(&b.sha256));
    }
    Ok(Usage {
        resource: id.to_owned(),
        versions,
        logical_bytes: found.iter().filter_map(|b| b.logical_bytes).sum(),
        bindings: found,
        stored_bytes: sizes.values().map(|s| s.stored).sum(),
        complete,
    })
}

/// The options of a read that walks manifests: the query timeout, and the end of the
/// request.
fn read_options(st: &AppState) -> (WriteOptions, crate::obs::CancelOnDrop) {
    let (cancel, guard) = crate::http::params::cancel_on_drop();
    let opts = WriteOptions {
        cancel: Some(cancel),
        deadline: Instant::now().checked_add(st.default_timeout),
        ..Default::default()
    };
    (opts, guard)
}

/// `GET /api/v1/server/catalog/resources/{id}/usage`
pub(super) async fn read(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Response> {
    let view = super::manager::view(&st, &p);
    view.reads(&id)?;
    let (opts, _cancel) = read_options(&st);
    blocking(move || Ok(Json(usage(&st, &p, &view, &id, &opts)?).into_response())).await
}

/// `GET /api/v1/server/catalog/sources/storage`: totals that count what is hidden from other callers, so the
/// route table admits only server administrators.
pub(super) async fn storage(State(st): State<Arc<AppState>>) -> ApiResult<Response> {
    let (opts, _cancel) = read_options(&st);
    blocking(move || {
        let (store, partials) = load::totals(&st, &opts)?;
        Ok(Json(json!({
            "store": store,
            "storeLimitBytes": st.source_store.source_store_bytes,
            "partials": partials,
            "partialsLimitBytes": st.source_store.source_partial_bytes,
        }))
        .into_response())
    })
    .await
}
