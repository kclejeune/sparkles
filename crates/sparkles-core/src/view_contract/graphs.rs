//! The output graphs of `graph` views (spec F13 §2.3): `view-graphs.json`.
//!
//! A `graph` view keeps its rows as triples of a named graph. The dataset reserves that
//! graph for its view through the managed-graph registry ([`crate::managed`]), whose
//! owner [`OwnerKind::Views`] keeps its settings in this file:
//!
//! ```json
//! {"format": 1, "profile": 1,
//!  "graphs": {"urn:x-sparkles:view:types": {"view": "types", "undeclassified": true}}}
//! ```
//!
//! `view` names the view a graph is reserved for, and only that view's commits change a
//! reserved graph. `undeclassified` marks a graph that a view without `declassify` has
//! written. The triples of such a graph can come from data that some of its readers may
//! not read, so the mark outlives the view, whether or not its graph is dropped. Only
//! an administrator's declassification removes it. The mark names the graph's IRI, so
//! it covers the graph in every branch and in every past commit.
//!
//! `replaces`, absent in the first file, is the digest of the file that this one replaced.
//! The registry records the digest of the current file, so a file that does not match it
//! is the unfinished change of a crash only when it replaces the recorded one. Any other
//! file, such as an older copy, could lack a mark, and the dataset then fails closed. It
//! also fails closed when the registry does not record the file and the file holds marks.
//! The first file that is written holds none, so that a crash before the registry records
//! it does not look like a lost registry.
//!
//! A release that does not know the file would answer reads of a marked graph, so the
//! dataset requires reader [`READER`] before the file is first written.

use crate::error::{Error, Result};
use crate::managed::{ManagedError, ManagedErrorKind, OwnerEntry, OwnerKind};
use crate::store::Store;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The file at the dataset root.
pub const FILE: &str = "view-graphs.json";

/// The format this build reads and writes.
pub const FORMAT: u32 = 1;

/// The profile of the views owner in the managed-graph registry.
pub const PROFILE: u32 = 1;

/// The dataset reader that knows view graphs and enforces their marks.
pub const READER: u32 = 21;

/// The author of a `view` commit.
pub const PRINCIPAL: &str = "urn:x-sparkles:principal:views";

/// How often a change of the file is tried again when the registry moved meanwhile.
const ATTEMPTS: usize = 16;

/// The graph a view writes when its definition names none.
pub fn default_graph(view: &str) -> String {
    format!("urn:x-sparkles:view:{view}")
}

/// What the dataset records about one output graph.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewGraph {
    /// the view the graph is reserved for, absent once the view is gone
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// a view without `declassify` wrote the graph, and nobody declassified it since
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undeclassified: bool,
}

/// The content of `view-graphs.json`, by graph IRI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewGraphs {
    pub graphs: BTreeMap<String, ViewGraph>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(rename = "format")]
    _format: u32,
    profile: u32,
    graphs: BTreeMap<String, ViewGraph>,
    #[serde(default)]
    replaces: Option<String>,
}

impl ViewGraphs {
    /// Parse the file, refusing a format or profile this build does not know.
    pub fn parse(bytes: &[u8]) -> Result<ViewGraphs> {
        Self::parse_file(bytes).map(|(graphs, _)| graphs)
    }

    /// The content of the file, and the digest of the file that it replaced.
    fn parse_file(bytes: &[u8]) -> Result<(ViewGraphs, Option<String>)> {
        let corrupt = |e: serde_json::Error| Error::Corrupt(format!("{FILE}: {e}"));
        let v: serde_json::Value = serde_json::from_slice(bytes).map_err(corrupt)?;
        crate::formats::check_settings(FILE, &v)?;
        let raw: RawFile = serde_json::from_value(v).map_err(corrupt)?;
        if raw.profile != PROFILE {
            return Err(Error::Unsupported(format!(
                "{FILE} has profile {}, which this build does not know",
                raw.profile
            )));
        }
        Ok((ViewGraphs { graphs: raw.graphs }, raw.replaces))
    }

    /// The bytes of the file that replaces the one with the digest `replaces`.
    fn to_bytes(&self, replaces: Option<&str>) -> Result<Vec<u8>> {
        let mut file = serde_json::json!({ "profile": PROFILE, "graphs": &self.graphs });
        if let Some(digest) = replaces {
            file["replaces"] = digest.into();
        }
        crate::formats::settings_to_vec(FILE, &file)
    }

    /// The graph reserved for `view`.
    pub fn graph_of(&self, view: &str) -> Option<&str> {
        self.graphs
            .iter()
            .find(|(_, g)| g.view.as_deref() == Some(view))
            .map(|(iri, _)| iri.as_str())
    }

    /// The view that `graph` is reserved for.
    pub fn view_of(&self, graph: &str) -> Option<&str> {
        self.graphs.get(graph)?.view.as_deref()
    }

    /// Whether `graph` carries the mark.
    pub fn marked(&self, graph: &str) -> bool {
        self.graphs.get(graph).is_some_and(|g| g.undeclassified)
    }

    /// The marked graphs.
    pub fn undeclassified(&self) -> impl Iterator<Item = &str> {
        self.graphs
            .iter()
            .filter(|(_, g)| g.undeclassified)
            .map(|(iri, _)| iri.as_str())
    }

    /// Reserve `graph` for `view`, which keeps the graphs that it already has until
    /// [`keep`](Self::keep) releases them. Another view's graph is refused.
    pub fn reserve(&mut self, view: &str, graph: &str) -> Result<()> {
        if let Some(other) = self.view_of(graph)
            && other != view
        {
            return Err(super::error(
                "view-graph",
                format!("graph <{graph}> is the output of the view {other}"),
            ));
        }
        self.graphs.entry(graph.to_string()).or_default().view = Some(view.to_string());
        Ok(())
    }

    /// Release the graph of `view`. A mark on the graph stays.
    pub fn release(&mut self, view: &str) {
        self.keep(view, None);
    }

    /// Release every graph of `view` but `graph`, which its definition names. Marks stay.
    pub fn keep(&mut self, view: &str, graph: Option<&str>) {
        self.release_where(|v, g| v == view && Some(g) != graph);
    }

    /// Release every graph whose view and IRI `gone` accepts. Marks stay.
    pub fn release_where(&mut self, gone: impl Fn(&str, &str) -> bool) {
        for (iri, g) in &mut self.graphs {
            if g.view.as_deref().is_some_and(|v| gone(v, iri)) {
                g.view = None;
            }
        }
        self.tidy();
    }

    /// Record `graph` again as `before` did, for a change that did not happen.
    pub fn restore(&mut self, graph: &str, before: &ViewGraphs) {
        match before.graphs.get(graph) {
            Some(g) => self.graphs.insert(graph.to_string(), g.clone()),
            None => self.graphs.remove(graph),
        };
    }

    /// Mark `graph` as holding data nobody declassified.
    pub fn mark(&mut self, graph: &str) {
        self.graphs
            .entry(graph.to_string())
            .or_default()
            .undeclassified = true;
    }

    /// Remove the mark of `graph`, and say whether it had one.
    pub fn declassify(&mut self, graph: &str) -> bool {
        let had = self
            .graphs
            .get_mut(graph)
            .is_some_and(|g| std::mem::take(&mut g.undeclassified));
        self.tidy();
        had
    }

    /// Forget the graphs that are neither reserved nor marked.
    fn tidy(&mut self) {
        self.graphs
            .retain(|_, g| g.view.is_some() || g.undeclassified);
    }

    /// The graphs that only their view may change, which the registry protects.
    pub fn reserved(&self) -> Vec<String> {
        self.graphs
            .iter()
            .filter(|(_, g)| g.view.is_some())
            .map(|(iri, _)| iri.clone())
            .collect()
    }
}

/// Why this build cannot enforce the settings `bytes`, if it cannot.
pub(crate) fn check_settings(bytes: &[u8], profile: u32) -> Option<String> {
    if profile != PROFILE {
        return Some(format!("{FILE} has the managed profile {profile}"));
    }
    ViewGraphs::parse(bytes).err().map(|e| e.to_string())
}

/// The reader that the managed files `files` need, by file name.
pub(crate) fn capture_reader<'a>(files: impl IntoIterator<Item = &'a str>) -> u32 {
    if files.into_iter().any(|f| f == FILE) {
        READER
    } else {
        crate::managed::READER
    }
}

/// The marked graphs that the owner settings `settings` name.
pub(crate) fn marks(settings: &BTreeMap<OwnerKind, Arc<[u8]>>) -> Arc<[Box<str>]> {
    settings
        .get(&OwnerKind::Views)
        .and_then(|b| ViewGraphs::parse(b).ok())
        .map(|g| g.undeclassified().map(Box::from).collect())
        .unwrap_or_default()
}

/// The view graphs of the store's dataset, and the registry revision they were read at.
/// Fails when the registry records them and their file is missing or does not match.
pub fn read(store: &Store) -> Result<(ViewGraphs, u64)> {
    let Some(s) = store.managed_snapshot()? else {
        return Ok((ViewGraphs::default(), 0));
    };
    if let Some(reason) = &s.unavailable
        && let Some(recorded) = s.graphs.owners.get(&OwnerKind::Views)
        && s.settings
            .get(&OwnerKind::Views)
            .is_none_or(|b| crate::managed::settings_digest(b) != recorded.settings_digest)
    {
        return Err(unverified(reason));
    }
    let graphs = match s.settings.get(&OwnerKind::Views) {
        Some(b) => ViewGraphs::parse(b)?,
        None => ViewGraphs::default(),
    };
    Ok((graphs, s.graphs.revision))
}

/// Change the view graphs of a dataset durably through its main store, and return them
/// as changed. `change` runs again when the registry moved meanwhile. A change that
/// leaves them as they are writes nothing. An interrupted earlier change is finished
/// first. The caller holds no write transaction of the dataset, since the change waits
/// for the running ones.
pub fn update(
    store: &Store,
    mut change: impl FnMut(&mut ViewGraphs) -> Result<()>,
) -> Result<ViewGraphs> {
    repair(store)?;
    let mut tries = 0;
    loop {
        let (before, revision) = read(store)?;
        let mut after = before.clone();
        change(&mut after)?;
        if after == before {
            return Ok(after);
        }
        match install(store, &after, revision) {
            Err(Error::Conflict(_)) if tries < ATTEMPTS => tries += 1,
            r => return r.map(|()| after),
        }
    }
}

/// Finish a change that a crash left between the settings file and the registry, which
/// refuses every write of the dataset until then. With configuration history the
/// verified settings of the recorded generation are written again, which undoes the
/// change. Without it the file on disk is completed when it replaces the recorded one. Any
/// other file, or none, cannot be repaired.
pub fn repair(store: &Store) -> Result<()> {
    let Some(s) = store.managed_snapshot()? else {
        return Ok(());
    };
    let (Some(reason), Some(recorded)) = (&s.unavailable, s.graphs.owners.get(&OwnerKind::Views))
    else {
        return Ok(());
    };
    // from the verified history when the dataset keeps one, else from the disk
    let Some(bytes) = s.settings.get(&OwnerKind::Views) else {
        return Err(unverified(reason));
    };
    if recorded.settings_digest == crate::managed::settings_digest(bytes)
        && store.managed_settings_on_disk_are(OwnerKind::Views, bytes)
    {
        // another owner's file is the damaged one
        return Ok(());
    }
    let (graphs, replaces) = ViewGraphs::parse_file(bytes)?;
    if recorded.settings_digest != crate::managed::settings_digest(bytes)
        && replaces.as_ref() != Some(&recorded.settings_digest)
    {
        return Err(unverified(reason));
    }
    install(store, &graphs, s.graphs.revision)
}

fn unverified(reason: &str) -> Error {
    ManagedError::error(
        ManagedErrorKind::Unavailable,
        format!("{reason}; the record of view graphs in {FILE} cannot be verified"),
    )
}

fn install(store: &Store, graphs: &ViewGraphs, mut revision: u64) -> Result<()> {
    let mut recorded = store
        .managed_snapshot()?
        .and_then(|s| s.graphs.owners.get(&OwnerKind::Views).cloned())
        .map(|e| e.settings_digest);
    store.require_dataset_reader(READER)?;
    let mut record = |graphs: &ViewGraphs, replaces: Option<&str>| -> Result<String> {
        let bytes = graphs.to_bytes(replaces)?;
        let entry = OwnerEntry::for_settings(PROFILE, graphs.reserved(), &bytes);
        let digest = entry.settings_digest.clone();
        revision = store
            .enable_managed_at(OwnerKind::Views, entry, &bytes, revision)?
            .revision;
        Ok(digest)
    };
    // The first record has no marks. A file with marks that the registry does not know is
    // then never an interrupted first change, and the dataset fails closed on it.
    if recorded.is_none() && graphs.undeclassified().next().is_some() {
        recorded = Some(record(&ViewGraphs::default(), None)?);
    }
    record(graphs, recorded.as_deref()).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_outlive_reservations() {
        let mut g = ViewGraphs::default();
        g.reserve("a", "urn:a").unwrap();
        g.mark("urn:a");
        assert_eq!(
            g.reserve("b", "urn:a").unwrap_err().to_string(),
            "graph <urn:a> is the output of the view a"
        );
        assert_eq!(
            (g.graph_of("a"), g.view_of("urn:a")),
            (Some("urn:a"), Some("a"))
        );
        for replaces in [None, Some("sha256:00")] {
            let bytes = g.to_bytes(replaces).unwrap();
            assert_eq!(
                ViewGraphs::parse_file(&bytes).unwrap(),
                (g.clone(), replaces.map(str::to_string))
            );
        }
        // the view moves to another graph, and the first stays marked
        let before = g.clone();
        g.reserve("a", "urn:b").unwrap();
        assert_eq!(
            g.reserved(),
            ["urn:a", "urn:b"],
            "both until the view moved"
        );
        g.restore("urn:b", &before);
        assert_eq!(g, before);
        g.reserve("a", "urn:b").unwrap();
        g.keep("a", Some("urn:b"));
        assert_eq!(g.reserved(), ["urn:b"]);
        assert!(g.marked("urn:a") && !g.marked("urn:b"));
        g.release("a");
        assert_eq!(g.undeclassified().collect::<Vec<_>>(), ["urn:a"]);
        assert!(g.declassify("urn:a"));
        assert!(!g.declassify("urn:a"));
        assert_eq!(g, ViewGraphs::default());
    }

    #[test]
    fn unknown_versions_are_refused() {
        for (bytes, unsupported) in [
            (&br#"{"format":2,"profile":1,"graphs":{}}"#[..], true),
            (&br#"{"format":1,"profile":2,"graphs":{}}"#[..], true),
            (&br#"{"format":1,"profile":1,"graphs":{},"x":1}"#[..], false),
            (
                &br#"{"format":1,"profile":1,"graphs":{"urn:a":{"hidden":true}}}"#[..],
                false,
            ),
        ] {
            let e = ViewGraphs::parse(bytes).unwrap_err();
            assert_eq!(matches!(e, Error::Unsupported(_)), unsupported, "{e}");
            assert!(check_settings(bytes, PROFILE).is_some());
        }
        assert!(check_settings(br#"{"format":1,"profile":1,"graphs":{}}"#, PROFILE).is_none());
    }
}
