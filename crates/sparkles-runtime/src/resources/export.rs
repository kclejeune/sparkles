//! Apply C30 redistribution policy before sending an export or publishing an artifact.

use super::license::Policy;
use super::{CatalogFile, Kind, Resources, Version, load, report};
use crate::http::{ApiResult, err_code};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use clap::Args;
use sparkles::access::GraphAccess;
use sparkles::id::Id;
use sparkles::index::Perm;
use sparkles::sparql::ctx::DEFAULT_GRAPH_IRI;
use sparkles::store::{Snapshot, Store};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub const WARNING_HEADER: &str = "sparkles-license-warning";
pub const POLICY_HEADER: &str = "sparkles-license-policy";
pub const WARNING_CODE: &str = "license-policy-warning";
pub const REFUSED_CODE: &str = "license-policy-refused";
pub const MESSAGE: &str = "the licence policy could not clear this data for redistribution";

pub fn requested_policy(configured: Policy, headers: &HeaderMap) -> Policy {
    if headers
        .get_all(POLICY_HEADER)
        .iter()
        .any(|v| v == "enforce")
    {
        Policy::Enforce
    } else {
        configured
    }
}

#[derive(Clone, Copy, Default)]
pub struct Warning(bool);

impl Warning {
    pub fn warned(self) -> bool {
        self.0
    }

    pub fn response(self, mut response: Response) -> Response {
        if self.0 {
            response
                .headers_mut()
                .insert(WARNING_HEADER, HeaderValue::from_static(WARNING_CODE));
        }
        response
    }

    pub fn stderr(self) {
        if self.0 {
            eprintln!("warning [{WARNING_CODE}]: {MESSAGE}");
        }
    }
}

pub fn http(policy: Policy, blocked: bool, surface: &'static str) -> ApiResult<Warning> {
    match (blocked, policy) {
        (true, Policy::Enforce) => Err(err_code(StatusCode::FORBIDDEN, REFUSED_CODE, MESSAGE)),
        (true, Policy::Warn) => {
            tracing::warn!(target: "sparkles::resources", code = WARNING_CODE, surface, "{MESSAGE}");
            Ok(Warning(true))
        }
        (false, _) => Ok(Warning::default()),
    }
}

pub fn read(resources: &Resources) -> Option<Arc<CatalogFile>> {
    export_catalog(resources.read_for_export())
}

/// An offline repository capture must reject linked files even under the
/// warning-only license policy. Decode the checked descriptor without reopening it.
#[cfg(feature = "backup")]
pub fn read_for_backup(resources: &Resources) -> anyhow::Result<Option<Arc<CatalogFile>>> {
    let Some(dir) = resources.data_dir() else {
        return Ok(read(resources));
    };
    sparkles_backup::restore::check_directory(dir)?;
    let path = dir.join(super::FILE);
    let Some(file) = sparkles::store::open_nofollow_read(&path, super::FILE)? else {
        return Ok(Some(Arc::default()));
    };
    Ok(export_catalog(
        Resources::read_file(&path, file).map(Arc::new),
    ))
}

fn export_catalog(result: super::Result<Arc<CatalogFile>>) -> Option<Arc<CatalogFile>> {
    match result {
        Ok(catalog) => Some(catalog),
        Err(error) => {
            tracing::debug!(target: "sparkles::resources", detail = %super::message(&error), "export catalog read failed");
            None
        }
    }
}

/// An offline export can locate the server catalog by the managed database path or
/// by an explicit data directory for an attached database.
#[derive(Args, Clone, Debug, Default)]
pub struct LocalArgs {
    /// What to do when catalog data cannot be cleared for redistribution
    #[arg(long, value_enum, default_value_t = Policy::Warn)]
    pub license_policy: Policy,
    /// Server data directory containing resources.json (inferred for managed databases)
    #[arg(long, value_name = "DIR")]
    license_catalog: Option<PathBuf>,
    /// Name of the dataset in that catalog (defaults to the database directory's name)
    #[arg(long, value_name = "NAME")]
    license_dataset: Option<String>,
}

impl LocalArgs {
    pub fn catalog(&self, loc: &Path) -> anyhow::Result<(Resources, String)> {
        let loc = std::fs::canonicalize(loc)?;
        let dir = self.license_catalog.as_deref().or_else(|| {
            loc.parent()
                .filter(|p| p.ends_with("databases"))
                .and_then(Path::parent)
        });
        let name = self.license_dataset.clone().unwrap_or_else(|| {
            loc.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("db")
                .to_owned()
        });
        Ok((
            Resources::at_dir(dir.unwrap_or_else(|| Path::new(""))),
            name,
        ))
    }

    #[cfg(feature = "auth")]
    pub fn local_only(&self) -> bool {
        self.license_catalog.is_some() || self.license_dataset.is_some()
    }

    pub fn check(&self, blocked: bool) -> sparkles::Result<()> {
        cli(self.license_policy, blocked)
    }
}

pub fn cli(policy: Policy, blocked: bool) -> sparkles::Result<()> {
    match (blocked, policy) {
        (true, Policy::Enforce) => Err(sparkles::Error::invalid(format!(
            "{REFUSED_CODE}: {MESSAGE}"
        ))),
        (true, Policy::Warn) => {
            Warning(true).stderr();
            Ok(())
        }
        (false, _) => Ok(()),
    }
}

pub fn applies(
    catalog: Option<&CatalogFile>,
    name: &str,
    main: &Store,
    selected: &Store,
    through: u64,
) -> bool {
    let (cut, branch_unresolved) = main_cut_for(main, selected, through);
    let walk_through = main_walk_through(main, cut, branch_unresolved);
    catalog.is_none_or(|catalog| {
        catalog.resources.iter().any(|r| {
            r.input.dataset.as_deref() == Some(name)
                || r.input.graphs.iter().any(|loc| loc.dataset == name)
        })
    }) || main.has_source_manifest(walk_through)
}

/// A catalog version explicitly selected by a publication or a historical export.
#[derive(Clone, Copy)]
pub enum Versions<'a> {
    Current,
    Historical,
    Published(&'a str, Option<&'a Version>),
}

#[derive(Clone, Copy)]
pub enum Graphs<'a> {
    Any,
    Named(&'a str),
}

pub type Coverage<'a> = dyn FnMut(Graphs<'_>) -> sparkles::Result<bool> + 'a;

pub fn declarations(
    catalog: &CatalogFile,
    dataset: &str,
    versions: Versions<'_>,
    includes: &mut Coverage<'_>,
) -> sparkles::Result<bool> {
    for resource in &catalog.resources {
        let dataset_resource = resource.input.dataset.as_deref() == Some(dataset);
        if !dataset_resource
            && !resource
                .input
                .graphs
                .iter()
                .any(|loc| loc.dataset == dataset)
        {
            continue;
        }
        let candidates = match versions {
            Versions::Historical if !resource.versions.is_empty() => resource.versions.as_slice(),
            _ => &[],
        };
        let default = match versions {
            Versions::Published(id, version) if id == resource.id => version,
            _ => resource.current(),
        };
        for version in candidates
            .iter()
            .map(Some)
            .chain(candidates.is_empty().then_some(default))
        {
            if resource.input.kind == Kind::Vocabulary {
                if report::blocks(catalog, resource, version, &[]) {
                    for loc in resource
                        .input
                        .graphs
                        .iter()
                        .filter(|loc| loc.dataset == dataset)
                    {
                        if includes(Graphs::Named(&loc.graph))? {
                            return Ok(true);
                        }
                    }
                }
            } else {
                if report::blocks(catalog, resource, version, &[]) && includes(Graphs::Any)? {
                    return Ok(true);
                }
                let Some(version) = version else { continue };
                for graph in &version.input.graphs {
                    if report::blocks(catalog, resource, Some(version), &graph.sources)
                        && includes(Graphs::Named(&graph.graph))?
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

pub fn graph_id(snapshot: &Snapshot, graph: &str) -> Option<Id> {
    if graph == DEFAULT_GRAPH_IRI {
        Some(Id::DEFAULT_GRAPH)
    } else {
        snapshot.lookup_iri(graph)
    }
}

#[derive(Clone, Copy)]
pub enum GraphSelection<'a> {
    All,
    Named,
    Only(&'a [Id]),
}

pub fn snapshot_coverage<'a>(
    snapshot: &'a Snapshot,
    view: Option<&'a GraphAccess>,
    selected: GraphSelection<'a>,
) -> impl FnMut(Graphs<'_>) -> sparkles::Result<bool> + 'a {
    let visible = move |id| view.is_none_or(|v| v.readable_id(snapshot, id));
    let represented = move |id: Id| {
        if !visible(id) {
            return Ok(false);
        }
        Ok(snapshot.count(Perm::Gspo, &[id.0])? > 0)
    };
    move |graph| {
        if let Graphs::Named(graph) = graph {
            let Some(id) = graph_id(snapshot, graph) else {
                return Ok(false);
            };
            let selected = match selected {
                GraphSelection::All => true,
                GraphSelection::Named => id != Id::DEFAULT_GRAPH,
                GraphSelection::Only(ids) => ids.contains(&id),
            };
            return if selected { represented(id) } else { Ok(false) };
        }
        match selected {
            GraphSelection::Only(ids) => {
                for &id in ids {
                    if represented(id)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            GraphSelection::All if view.is_none() => Ok(!snapshot.is_empty()),
            GraphSelection::All if represented(Id::DEFAULT_GRAPH)? => Ok(true),
            GraphSelection::All | GraphSelection::Named => match view {
                Some(view) => Ok(!view.visible_named(snapshot)?.is_empty()),
                None => Ok(!snapshot.graph_ids()?.is_empty()),
            },
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct CheckControl<'a> {
    pub cancel: Option<&'a AtomicBool>,
    pub deadline: Option<Instant>,
}

impl CheckControl<'_> {
    fn check(&self, stop: &AtomicBool) -> sparkles::Result<()> {
        if stop.load(Ordering::Relaxed)
            || self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(sparkles::Error::Cancelled);
        }
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            return Err(sparkles::Error::Timeout);
        }
        Ok(())
    }
}

pub fn selection_graph_count(
    snapshot: &Snapshot,
    view: Option<&GraphAccess>,
    selected: GraphSelection<'_>,
) -> sparkles::Result<Option<usize>> {
    let GraphSelection::Only(ids) = selected else {
        return Ok(None);
    };
    let visible = |id: Id| view.is_none_or(|v| v.readable_id(snapshot, id));
    if let &[id] = ids {
        let represented = visible(id) && snapshot.count(Perm::Gspo, &[id.0])? > 0;
        return Ok(Some(usize::from(represented)));
    }
    let mut seen = BTreeSet::new();
    let mut count = 0usize;
    for &id in ids {
        if !seen.insert(id) {
            continue;
        }
        if visible(id) && snapshot.count(Perm::Gspo, &[id.0])? > 0 {
            count += 1;
        }
    }
    Ok(Some(count))
}

pub struct DatasetCut<'a> {
    pub name: &'a str,
    pub main: &'a Store,
    pub selected: &'a Store,
    pub commit: u64,
    pub versions: Versions<'a>,
}

impl DatasetCut<'_> {
    pub fn blocked(
        &self,
        resources: &Resources,
        catalog: Option<&CatalogFile>,
        includes: &mut Coverage<'_>,
    ) -> sparkles::Result<bool> {
        self.blocked_with(resources, catalog, includes, None, CheckControl::default())
    }

    pub fn blocked_with(
        &self,
        resources: &Resources,
        catalog: Option<&CatalogFile>,
        includes: &mut Coverage<'_>,
        target_graphs: Option<usize>,
        control: CheckControl<'_>,
    ) -> sparkles::Result<bool> {
        let Some(catalog) = catalog else {
            return includes(Graphs::Any);
        };
        Ok(declarations(catalog, self.name, self.versions, includes)?
            || self.manifests(resources, catalog, includes, false, target_graphs, control)?)
    }

    /// A repository backup can expose older states, including source manifests that
    /// a later load replaced. It carries the entire store without a caller graph view.
    #[cfg(feature = "backup")]
    pub fn backup(
        &self,
        resources: &Resources,
        catalog: Option<&CatalogFile>,
    ) -> sparkles::Result<bool> {
        // A memory capture materializes one snapshot, without the earlier source
        // records. If that snapshot is still readable, use its exact graph set.
        if self.selected.root().is_none() {
            let at = sparkles::history::At::Commit(self.commit);
            if let Ok((snapshot, _)) = self.selected.snapshot_at(&at, &Default::default()) {
                return self.blocked(
                    resources,
                    catalog,
                    &mut snapshot_coverage(&snapshot, None, GraphSelection::All),
                );
            }
        }
        let Some(catalog) = catalog else {
            return Ok(true);
        };
        let mut all = |_: Graphs<'_>| Ok(true);
        Ok(
            declarations(catalog, self.name, Versions::Historical, &mut all)?
                || self.manifests(
                    resources,
                    catalog,
                    &mut all,
                    true,
                    None,
                    CheckControl::default(),
                )?,
        )
    }

    fn manifests(
        &self,
        resources: &Resources,
        catalog: &CatalogFile,
        includes: &mut Coverage<'_>,
        history: bool,
        target_graphs: Option<usize>,
        control: CheckControl<'_>,
    ) -> sparkles::Result<bool> {
        let (cut, branch_unresolved) = self.main_cut();
        let walk_through = main_walk_through(self.main, cut, branch_unresolved);
        if history {
            match load::has_manifests(self.main) {
                Ok(false) => return Ok(false),
                Ok(true) => {}
                Err(_) => return includes(Graphs::Any),
            }
        } else if target_graphs == Some(0) || !self.main.has_source_manifest(walk_through) {
            // The annotation index is cut-aware in main's sequence space. A later
            // load beyond the cut, an empty sidecar directory or a sticky bit left
            // after pruning cannot enable a read gate.
            return Ok(false);
        }
        if self.main.source_provenance_unknown_at(walk_through) {
            return includes(Graphs::Any);
        }
        let latest_break = self.main.source_provenance_break(walk_through);
        if history && (branch_unresolved || latest_break.is_some()) {
            return includes(Graphs::Any);
        }
        let mut through = walk_through;
        let mut resolved_graphs = BTreeSet::new();
        let mut tracked_bytes = 0usize;
        loop {
            control.check(&resources.stop)?;
            let commits = self.main.source_manifest_commits(through, 128);
            // Ring eviction can drop a binding between the initial check
            // and a page read. Recheck the original cut after listing.
            if self.main.root().is_none() && self.main.source_provenance_unknown_at(walk_through) {
                return includes(Graphs::Any);
            }
            if commits.is_empty() {
                return Ok(false);
            }
            for seq in commits {
                control.check(&resources.stop)?;
                let next = seq.checked_sub(1);
                let Ok(manifest) = load::read_manifest_for_export(resources, self.main, seq) else {
                    if !history && self.main.root().is_none() && self.main.commit(seq).is_none() {
                        // Concurrent in-memory commit-ring eviction dropped the manifest
                        // record between listing source manifests and reading it. Fail
                        // closed on unresolved visible data without logging a warning.
                        return includes(Graphs::Any);
                    }
                    tracing::warn!(
                        target: "sparkles::resources",
                        dataset = self.name,
                        seq,
                        "source manifest unreadable during export check"
                    );
                    return includes(Graphs::Any);
                };
                for (graph, pins) in &manifest.graphs {
                    if resolved_graphs.contains(graph) || !includes(Graphs::Named(graph))? {
                        continue;
                    }
                    if branch_unresolved
                        || latest_break.is_some_and(|boundary| seq <= boundary)
                        || pins.iter().any(|pin| {
                            report::pinned(catalog, pin)
                                .is_none_or(|(r, v)| report::blocks(catalog, r, Some(v), &[]))
                        })
                    {
                        return Ok(true);
                    }
                    if !history {
                        tracked_bytes += graph.len() + 64;
                        if tracked_bytes > super::MAX_FILE_BYTES {
                            return Ok(true);
                        }
                        resolved_graphs.insert(graph.clone());
                        if target_graphs.is_some_and(|target| resolved_graphs.len() >= target) {
                            return Ok(false);
                        }
                    }
                }
                let Some(next) = next else {
                    return Ok(false);
                };
                through = next;
            }
        }
    }

    fn main_cut(&self) -> (u64, bool) {
        main_cut_for(self.main, self.selected, self.commit)
    }
}

fn main_walk_through(main: &Store, cut: u64, branch_unresolved: bool) -> u64 {
    if branch_unresolved {
        cut.max(main.head_commit().seq)
    } else {
        cut
    }
}

fn main_cut_for(main: &Store, selected: &Store, commit: u64) -> (u64, bool) {
    let mut cut = commit;
    let mut unresolved = false;
    if let Some(from) = selected.branch_from() {
        unresolved = selected.latest_provenance_break(from.seq, cut).is_some();
        cut = cut.min(from.seq);
        let Ok(mut parent) = main.upstream_store(from.branch_id) else {
            return (cut, true);
        };
        while let Some(from) = parent.branch_from() {
            unresolved |= parent.latest_provenance_break(from.seq, cut).is_some();
            cut = cut.min(from.seq);
            let Ok(upstream) = main.upstream_store(from.branch_id) else {
                return (cut, true);
            };
            parent = upstream;
        }
    }
    (cut, unresolved)
}
