//! The marks of `graph` views as a policy enforces them (spec F13 §6.1).
//!
//! A view without `declassify` writes its result into a graph that can restate what a
//! rule hides from some readers. The dataset marks such a graph, and the mark outlives
//! the view. Under a policy that restricts reads of the dataset, only its administrators
//! read a marked graph, at the head and in the past, until one of them declassifies it.

use sparkles::access::{GraphAccess, Graphs};
use sparkles::dataset::StateReference;
use std::collections::HashMap;
use std::sync::Arc;

/// The open datasets of a server by name, whose marks and views the policy decides over.
#[derive(Default)]
pub struct ViewMarks {
    datasets: parking_lot::RwLock<HashMap<String, StateReference>>,
}

impl ViewMarks {
    /// Follow the main store of dataset `name`, before anyone can read it.
    pub(crate) fn register(&self, name: &str, state: StateReference) {
        let mut open = self.datasets.write();
        open.retain(|_, s| s.upgrade().is_some());
        open.insert(name.to_string(), state);
    }

    /// `view` of dataset `ds` without its marked graphs, or without any graph when the
    /// marks cannot be read. A dataset that is not open has nothing to read.
    fn hide(&self, ds: &str, view: Option<GraphAccess>) -> Option<GraphAccess> {
        let state = self.datasets.read().get(ds).cloned();
        let marks = match state.map(|s| s.try_upgrade()) {
            None | Some(Ok(None)) => return view,
            Some(Ok(Some(s))) => s.store.undeclassified_view_graphs(),
            Some(Err(e)) => Err(e),
        };
        let marks = match marks {
            Ok(marks) if marks.is_empty() => return view,
            Ok(marks) => marks,
            Err(e) => {
                tracing::warn!("the view graphs of /{ds} cannot be read, so nothing is shown: {e}");
                return Some(GraphAccess::graphs(Graphs::none(), Graphs::none()));
            }
        };
        let mut view = view.unwrap_or_else(GraphAccess::all);
        for graph in marks.iter() {
            view.read = view.read.without_pattern(graph);
            view.write = view.write.without_pattern(graph);
        }
        Some(view)
    }

    /// Suspend every graph view without `declassify` of the open datasets that
    /// `restricts` names.
    pub(super) fn suspend(&self, restricts: impl Fn(&str) -> bool) {
        let states: Vec<_> = self
            .datasets
            .read()
            .iter()
            .filter(|(name, _)| restricts(name))
            .filter_map(|(name, s)| Some((name.clone(), s.upgrade()?)))
            .collect();
        for (dataset, state) in states {
            for view in state.views.suspend_undeclassified() {
                tracing::warn!(
                    target: "sparkles::audit",
                    event = "view_suspended",
                    dataset = dataset.as_str(),
                    view = view.as_str(),
                    reason = "declassify-required",
                );
            }
        }
    }
}

/// The datasets whose reads a policy restricts, carried by the grants of its principals.
#[derive(Clone)]
pub struct Restricting {
    /// dataset names and `*` patterns
    pub(super) datasets: Arc<[String]>,
    pub(super) marks: Arc<ViewMarks>,
}

impl Restricting {
    pub(super) fn covers(&self, ds: &str) -> bool {
        let name = super::split_branch(ds).0;
        self.datasets.iter().any(|p| super::glob(p, name))
    }

    /// The view of dataset `ds` that a caller below `admin` gets.
    pub(super) fn hide(&self, ds: &str, view: Option<GraphAccess>) -> Option<GraphAccess> {
        if !self.covers(ds) {
            return view;
        }
        self.marks.hide(super::split_branch(ds).0, view)
    }
}

impl PartialEq for Restricting {
    fn eq(&self, other: &Self) -> bool {
        self.datasets == other.datasets && Arc::ptr_eq(&self.marks, &other.marks)
    }
}

impl Eq for Restricting {}

impl std::fmt::Debug for Restricting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Restricting")
            .field("datasets", &self.datasets)
            .finish_non_exhaustive()
    }
}
