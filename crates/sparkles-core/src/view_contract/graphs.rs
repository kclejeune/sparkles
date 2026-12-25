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
//! A release that does not know the file would answer reads of a marked graph, so the
//! dataset requires reader [`READER`] before the file is first written.

use crate::error::{Error, Result};
use crate::managed::{OwnerEntry, OwnerKind};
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
}

impl ViewGraphs {
    /// Parse the file, refusing a format or profile this build does not know.
    pub fn parse(bytes: &[u8]) -> Result<ViewGraphs> {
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
        Ok(ViewGraphs { graphs: raw.graphs })
    }

    /// The bytes of the file.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        crate::formats::settings_to_vec(
            FILE,
            &serde_json::json!({ "profile": PROFILE, "graphs": &self.graphs }),
        )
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

    /// Reserve `graph` for `view`, in place of any other graph of that view. Another
    /// view's graph is refused.
    pub fn reserve(&mut self, view: &str, graph: &str) -> Result<()> {
        if let Some(other) = self.view_of(graph)
            && other != view
        {
            return Err(super::error(
                "view-graph",
                format!("graph <{graph}> is the output of the view {other}"),
            ));
        }
        self.release(view);
        self.graphs.entry(graph.to_string()).or_default().view = Some(view.to_string());
        Ok(())
    }

    /// Release the graph of `view`. A mark on the graph stays.
    pub fn release(&mut self, view: &str) {
        self.release_where(|v| v == view);
    }

    /// Release the graph of every view that `gone` names. Marks stay.
    pub fn release_where(&mut self, gone: impl Fn(&str) -> bool) {
        for g in self.graphs.values_mut() {
            if g.view.as_deref().is_some_and(&gone) {
                g.view = None;
            }
        }
        self.tidy();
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
pub fn read(store: &Store) -> Result<(ViewGraphs, u64)> {
    let Some(s) = store.managed_snapshot()? else {
        return Ok((ViewGraphs::default(), 0));
    };
    let graphs = match s.settings.get(&OwnerKind::Views) {
        Some(b) => ViewGraphs::parse(b)?,
        None => ViewGraphs::default(),
    };
    Ok((graphs, s.graphs.revision))
}

/// Change the view graphs of a dataset durably through its main store, and return them
/// as changed. `change` runs again when the registry moved meanwhile. A change that
/// leaves them as they are writes nothing. The caller holds no write transaction of the
/// dataset, since the change waits for the running ones.
pub fn update(
    store: &Store,
    mut change: impl FnMut(&mut ViewGraphs) -> Result<()>,
) -> Result<ViewGraphs> {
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
/// refuses every write of the dataset until then.
pub fn repair(store: &Store) -> Result<()> {
    let Some(s) = store.managed_snapshot()? else {
        return Ok(());
    };
    if s.unavailable.is_none() {
        return Ok(());
    }
    let Some(bytes) = s.settings.get(&OwnerKind::Views) else {
        return Ok(());
    };
    let recorded = s.graphs.owners.get(&OwnerKind::Views);
    if recorded.is_some_and(|e| e.settings_digest == crate::managed::settings_digest(bytes)) {
        // another owner's file is the damaged one
        return Ok(());
    }
    install(store, &ViewGraphs::parse(bytes)?, s.graphs.revision)
}

fn install(store: &Store, graphs: &ViewGraphs, revision: u64) -> Result<()> {
    let bytes = graphs.to_bytes()?;
    let entry = OwnerEntry::for_settings(PROFILE, graphs.reserved(), &bytes);
    store.require_dataset_reader(READER)?;
    store
        .enable_managed_at(OwnerKind::Views, entry, &bytes, revision)
        .map(drop)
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
        assert_eq!(ViewGraphs::parse(&g.to_bytes().unwrap()).unwrap(), g);
        // the view moves to another graph, and the first stays marked
        g.reserve("a", "urn:b").unwrap();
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
