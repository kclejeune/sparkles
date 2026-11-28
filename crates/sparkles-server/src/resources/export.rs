//! Apply C30 redistribution policy before sending an export or publishing an artifact.

use super::license::Policy;
use super::{CatalogFile, Kind, Resources, Version, load, report};
use crate::http::{ApiResult, err_code};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use clap::Args;
use sparkles::access::GraphAccess;
use sparkles::commit::{CommitKind, CommitRange};
use sparkles::id::Id;
use sparkles::index::Perm;
use sparkles::sparql::ctx::DEFAULT_GRAPH_IRI;
use sparkles::store::{Snapshot, Store};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(crate) const WARNING_HEADER: &str = "sparkles-license-warning";
pub(crate) const POLICY_HEADER: &str = "sparkles-license-policy";
pub(crate) const WARNING_CODE: &str = "license-policy-warning";
pub(crate) const REFUSED_CODE: &str = "license-policy-refused";
pub(crate) const MESSAGE: &str = "the licence policy could not clear this data for redistribution";

pub(crate) fn requested_policy(configured: Policy, headers: &HeaderMap) -> Policy {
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
pub(crate) struct Warning(bool);

impl Warning {
    pub(crate) fn warned(self) -> bool {
        self.0
    }

    pub(crate) fn response(self, mut response: Response) -> Response {
        if self.0 {
            response
                .headers_mut()
                .insert(WARNING_HEADER, HeaderValue::from_static(WARNING_CODE));
        }
        response
    }

    pub(crate) fn stderr(self) {
        if self.0 {
            eprintln!("warning [{WARNING_CODE}]: {MESSAGE}");
        }
    }
}

pub(crate) fn http(policy: Policy, blocked: bool, surface: &'static str) -> ApiResult<Warning> {
    match (blocked, policy) {
        (true, Policy::Enforce) => Err(err_code(StatusCode::FORBIDDEN, REFUSED_CODE, MESSAGE)),
        (true, Policy::Warn) => {
            tracing::warn!(target: "sparkles::resources", code = WARNING_CODE, surface, "{MESSAGE}");
            Ok(Warning(true))
        }
        (false, _) => Ok(Warning::default()),
    }
}

pub(crate) fn read(resources: &Resources) -> Option<CatalogFile> {
    match resources.read() {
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
pub(crate) struct LocalArgs {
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
    pub(crate) fn catalog(&self, loc: &Path) -> anyhow::Result<(Resources, String)> {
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
    pub(crate) fn local_only(&self) -> bool {
        self.license_catalog.is_some() || self.license_dataset.is_some()
    }

    pub(crate) fn check(&self, blocked: bool) -> sparkles::Result<()> {
        cli(self.license_policy, blocked)
    }
}

pub(crate) fn cli(policy: Policy, blocked: bool) -> sparkles::Result<()> {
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

pub(crate) fn applies(catalog: Option<&CatalogFile>, name: &str, main: &Store) -> bool {
    catalog.is_none_or(|catalog| {
        catalog.resources.iter().any(|r| {
            r.input.dataset.as_deref() == Some(name)
                || r.input.graphs.iter().any(|loc| loc.dataset == name)
        })
    }) || load::has_manifests(main).unwrap_or(true)
}

/// A catalog version explicitly selected by a publication or a historical export.
#[derive(Clone, Copy)]
pub(crate) enum Versions<'a> {
    Current,
    Historical,
    Published(&'a str, Option<&'a Version>),
}

#[derive(Clone, Copy)]
pub(crate) enum Graphs<'a> {
    Any,
    Named(&'a str),
    Unresolved(&'a BTreeSet<String>),
}

pub(crate) type Coverage<'a> = dyn FnMut(Graphs<'_>) -> sparkles::Result<bool> + 'a;

pub(crate) fn declarations(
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
            } else if let Some(version) = version.filter(|v| !v.input.graphs.is_empty()) {
                for graph in &version.input.graphs {
                    if report::blocks(catalog, resource, Some(version), &graph.sources)
                        && includes(Graphs::Named(&graph.graph))?
                    {
                        return Ok(true);
                    }
                }
            } else if report::blocks(catalog, resource, version, &[]) && includes(Graphs::Any)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn graph_id(snapshot: &Snapshot, graph: &str) -> Option<Id> {
    if graph == DEFAULT_GRAPH_IRI {
        Some(Id::DEFAULT_GRAPH)
    } else {
        snapshot.lookup_iri(graph)
    }
}

pub(crate) fn snapshot_coverage<'a>(
    snapshot: &'a Snapshot,
    view: Option<&'a GraphAccess>,
    selected: impl Fn(Id) -> bool + 'a,
) -> impl FnMut(Graphs<'_>) -> sparkles::Result<bool> + 'a {
    let visible = move |id| selected(id) && view.is_none_or(|v| v.readable_id(snapshot, id));
    move |graph| {
        if let Graphs::Named(graph) = graph {
            let Some(id) = graph_id(snapshot, graph).filter(|&id| visible(id)) else {
                return Ok(false);
            };
            return Ok(snapshot.count(Perm::Gspo, &[id.0])? > 0);
        }
        // Dataset-wide terms only matter when there are visible quads in the export.
        let represented = |id| {
            if !visible(id) {
                return false;
            }
            let Graphs::Unresolved(known) = graph else {
                return true;
            };
            match snapshot.term(id) {
                Some(oxrdf::Term::NamedNode(iri)) => !known.contains(iri.as_str()),
                _ => true,
            }
        };
        let mut found = false;
        snapshot.scan(Perm::Gspo, &[], |chunk| {
            use sparkles::store::Chunk;
            found = match chunk {
                Chunk::Row(key) => represented(Id(key[0])),
                Chunk::Block(block, start, end) => {
                    (start..end).any(|row| represented(Id(block.key(row)[0])))
                }
            };
            Ok(!found)
        })?;
        Ok(found)
    }
}

pub(crate) struct DatasetCut<'a> {
    pub name: &'a str,
    pub main: &'a Store,
    pub selected: &'a Store,
    pub commit: u64,
    pub versions: Versions<'a>,
}

impl DatasetCut<'_> {
    pub(crate) fn blocked(
        &self,
        resources: &Resources,
        catalog: Option<&CatalogFile>,
        includes: &mut Coverage<'_>,
    ) -> sparkles::Result<bool> {
        let Some(catalog) = catalog else {
            return includes(Graphs::Any);
        };
        Ok(declarations(catalog, self.name, self.versions, includes)?
            || self.manifests(resources, catalog, includes, false)?)
    }

    /// A repository backup can expose older states, including source manifests that
    /// a later load replaced. It carries the entire store without a caller graph view.
    #[cfg(feature = "backup")]
    pub(crate) fn backup(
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
                    &mut snapshot_coverage(&snapshot, None, |_| true),
                );
            }
        }
        let Some(catalog) = catalog else {
            return Ok(true);
        };
        let mut all = |_: Graphs<'_>| Ok(true);
        Ok(
            declarations(catalog, self.name, Versions::Historical, &mut all)?
                || self.manifests(resources, catalog, &mut all, true)?,
        )
    }

    fn manifests(
        &self,
        resources: &Resources,
        catalog: &CatalogFile,
        includes: &mut Coverage<'_>,
        history: bool,
    ) -> sparkles::Result<bool> {
        let managed = match load::has_manifests(self.main) {
            Ok(managed) => managed,
            Err(_) => return includes(Graphs::Any),
        };
        if !managed {
            return Ok(false);
        }
        let (cut, branch_unresolved) = self.main_cut();
        if branch_unresolved {
            return includes(Graphs::Any);
        }
        let mut through = cut;
        let mut resolved_graphs = BTreeSet::new();
        let mut tracked_bytes = 0usize;
        let latest_discontinuity = if history {
            None
        } else {
            discontinuity(self.main, 0, cut)
        };
        if history && discontinuity(self.main, 0, cut).is_some() {
            return includes(Graphs::Any);
        }
        loop {
            let commits = self.main.source_manifest_commits(through, 128);
            if commits.is_empty() {
                return if latest_discontinuity.is_some() {
                    includes(Graphs::Unresolved(&resolved_graphs))
                } else {
                    Ok(false)
                };
            }
            for seq in commits {
                if latest_discontinuity.is_some_and(|boundary| seq <= boundary) {
                    return includes(Graphs::Unresolved(&resolved_graphs));
                }
                let Ok(manifest) = load::read_manifest(resources, self.main, seq) else {
                    return includes(Graphs::Unresolved(&resolved_graphs));
                };
                // Plans are ordered by target graph. All files in one replacement
                // contribute, even when the first file in that graph is permissive.
                for files in manifest.plan.files.chunk_by(|a, b| a.graph == b.graph) {
                    let graph = &files[0].graph;
                    if resolved_graphs.contains(graph) || !includes(Graphs::Named(graph))? {
                        continue;
                    }
                    if files.iter().any(|file| {
                        report::pinned(catalog, &file.source)
                            .is_none_or(|(r, v)| report::blocks(catalog, r, Some(v), &[]))
                    }) {
                        return Ok(true);
                    }
                    if !history {
                        tracked_bytes += graph.len() + 64;
                        if tracked_bytes > super::MAX_FILE_BYTES {
                            return includes(Graphs::Unresolved(&resolved_graphs));
                        }
                        resolved_graphs.insert(graph.clone());
                    }
                }
                through = seq.saturating_sub(1);
            }
        }
    }

    fn main_cut(&self) -> (u64, bool) {
        let mut cut = self.commit;
        if let Some(from) = self.selected.branch_from() {
            if discontinuity(self.selected, from.seq, cut).is_some() {
                return (cut, true);
            }
            cut = cut.min(from.seq);
            let Ok(mut parent) = self.main.upstream_store(from.branch_id) else {
                return (cut, true);
            };
            while let Some(from) = parent.branch_from() {
                if discontinuity(&parent, from.seq, cut).is_some() {
                    return (cut, true);
                }
                cut = cut.min(from.seq);
                let Ok(upstream) = self.main.upstream_store(from.branch_id) else {
                    return (cut, true);
                };
                parent = upstream;
            }
        }
        (cut, false)
    }
}

/// A retained full-graph load settles provenance after a discontinuity. Until then
/// a pruned prefix or a replay can leave a graph associated with an earlier source.
fn discontinuity(store: &Store, after: u64, cut: u64) -> Option<u64> {
    let mut through = cut;
    while through > after {
        let page = store.commits(CommitRange::Before(through.saturating_add(1)), 128);
        if !page.complete || page.commits.first().is_none_or(|c| c.seq != through) {
            return Some(through);
        }
        for commit in &page.commits {
            if commit.seq <= after {
                return None;
            }
            if commit.reconstructed
                || matches!(
                    commit.kind,
                    CommitKind::Merge | CommitKind::CherryPick | CommitKind::Revert
                )
            {
                return Some(commit.seq);
            }
        }
        let Some(oldest) = page.commits.last() else {
            return Some(through);
        };
        if oldest.seq == 0 {
            return None;
        }
        through = oldest.seq - 1;
    }
    None
}
