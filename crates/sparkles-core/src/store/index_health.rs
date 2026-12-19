//! An unavailable derived index does not invalidate the RDF store. Configuration
//! failures belong to the snapshot, so queries can distinguish an unreadable index
//! from one the operator never enabled, even across commits and compaction.

use super::{Snapshot, Store};
use crate::error::{ComponentError, Error, Result};
use std::sync::Arc;

/// The reason a configured auxiliary index is unavailable. Reasons can name paths.
#[derive(Clone, Debug)]
pub struct DegradedIndex {
    pub index: &'static str,
    /// The individual vector index, when its configuration could be read.
    pub name: Option<String>,
    pub reason: String,
}

impl DegradedIndex {
    pub(super) fn new(index: &'static str, reason: String) -> Self {
        Self {
            index,
            name: None,
            reason,
        }
    }

    pub(crate) fn error(index: &'static str) -> Error {
        Error::Component(Box::new(ComponentError::new(
            index,
            "index-degraded",
            format!(
                "the {index} index is degraded and unavailable. Check dataset readiness or repair the index"
            ),
        )))
    }
}

impl Snapshot {
    /// Cached and in-flight history shares the RDF state, but a subsequent
    /// read must see repairs published since materialization. Copy only the
    /// snapshot header on change so existing readers keep their original view.
    pub(super) fn refresh_historical_indexes(self: &mut Arc<Self>, live: &Snapshot) {
        let same_geo = match (&self.geo, &live.geo) {
            (Some(a), Some(b)) => a.epoch == b.epoch && Arc::ptr_eq(&a.config, &b.config),
            (None, None) => true,
            _ => false,
        };
        let same_failures = match (&self.index_failures, &live.index_failures) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_geo || !same_failures {
            let snapshot = Arc::make_mut(self);
            snapshot.index_failures = live.index_failures.clone();
            if !same_geo {
                snapshot.geo = live.historical_geo();
            }
        }
    }

    pub(crate) fn index_failure(&self, index: &str) -> Option<&DegradedIndex> {
        self.index_failures
            .as_ref()?
            .iter()
            .find(|f| f.index == index)
    }

    /// Refuse operations that need the configuration instead of silently applying
    /// defaults. Never include a possibly sensitive startup error in a query response.
    pub fn check_index_config(&self, index: &str) -> Result<()> {
        if let Some(failure) = self.index_failure(index) {
            return Err(DegradedIndex::error(failure.index));
        }
        Ok(())
    }

    pub(super) fn clear_index_failure(&mut self, index: &str) {
        if let Some(failures) = &mut self.index_failures {
            Arc::make_mut(failures).retain(|f| f.index != index);
            if failures.is_empty() {
                self.index_failures = None;
            }
        }
    }
}

impl Store {
    /// Called only during open, before background snapshot publishers start.
    pub(super) fn index_open_failed(&self, index: &'static str, error: Error) {
        tracing::error!(target: "sparkles::store", root = ?self.root, index, %error, "opening without auxiliary index");
        let mut snap = (*self.snapshot()).clone();
        Arc::make_mut(snap.index_failures.get_or_insert_with(Default::default))
            .push(DegradedIndex::new(index, error.to_string()));
        self.current.store(Arc::new(snap));
    }

    /// Configuration failures and live build failures. Avoid the full status
    /// reports, which can walk the filesystem or scan the delta.
    pub fn degraded_indexes(&self) -> Vec<DegradedIndex> {
        let snap = self.current.load();
        let mut failures = snap.index_failures.as_deref().cloned().unwrap_or_default();
        #[cfg(feature = "text")]
        if self.text_enabled()
            && snap
                .text
                .as_ref()
                .is_none_or(|view| !view.is_available() || view.seq != snap.commit)
            && snap.index_failure("text").is_none()
        {
            let reason = self
                .text_recovery
                .load()
                .as_ref()
                .and_then(|job| job.message())
                .unwrap_or_else(|| {
                    if self.text.load().is_some() {
                        "full-text index is stale".into()
                    } else {
                        "full-text index is recovering".into()
                    }
                });
            failures.push(DegradedIndex::new("text", reason));
        }
        #[cfg(feature = "geo")]
        if let Some(view) = &snap.geo
            && let Some(idx) = self.geo.load().as_ref()
        {
            use crate::geo::IndexState;
            let state = view.state();
            if matches!(
                state,
                IndexState::Failed | IndexState::OverBudget | IndexState::Building(_)
            ) {
                let info = idx.info.lock();
                if !matches!(state, IndexState::Building(_))
                    || (info.finished >= idx.epoch() && info.message.is_some())
                {
                    failures.push(DegradedIndex::new(
                        "geo",
                        info.message
                            .clone()
                            .unwrap_or_else(|| format!("spatial index is {state}")),
                    ));
                }
            }
        }
        self.vector.append_failures(&mut failures);
        failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{RdfFormat, Source};

    #[test]
    fn simultaneous_configuration_failures_survive_generation_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        drop(Store::open(root, Default::default()).unwrap());
        std::fs::create_dir(root.join("text.json")).unwrap();
        std::fs::write(root.join("vector.json"), br#"{"formatVersion":777}"#).unwrap();
        std::fs::write(root.join("geo.json"), b"invalid").unwrap();
        let store = Store::open(root, Default::default()).unwrap();
        let check = || {
            let failures = store.degraded_indexes();
            assert_eq!(failures.len(), 3, "{failures:?}");
            for index in ["text", "vector", "geo"] {
                assert!(
                    failures
                        .iter()
                        .any(|f| f.index == index && !f.reason.is_empty())
                );
                assert_eq!(
                    store
                        .snapshot()
                        .check_index_config(index)
                        .unwrap_err()
                        .code(),
                    "index-degraded"
                );
            }
        };
        check();
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> <urn:o> .".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        assert_eq!(store.snapshot().len(), 1);
        check();
        let held = store.snapshot();
        store.disable_geo().unwrap();
        assert!(store.snapshot().check_index_config("geo").is_ok());
        assert!(held.check_index_config("geo").is_err());
        assert_eq!(store.degraded_indexes().len(), 2);
        assert_eq!(
            store.rebuild_vector_index("items").unwrap_err().code(),
            "index-degraded"
        );
        assert_eq!(
            std::fs::read(root.join("vector.json")).unwrap(),
            br#"{"formatVersion":777}"#
        );
    }

    #[cfg(feature = "text")]
    #[test]
    fn unreadable_pending_text_intent_is_preserved_until_explicit_repair() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        drop(Store::open(root, Default::default()).unwrap());
        let path = root.join("text.pending.json");
        std::fs::write(&path, br#"{"format":888}"#).unwrap();
        let store = Store::open(root, Default::default()).unwrap();
        let failures = store.degraded_indexes();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].index, "text");
        assert!(failures[0].reason.contains("888"));
        assert!(crate::formats::check_dataset_dir(root).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"format":888}"#);
        store.disable_text().unwrap();
        assert!(store.degraded_indexes().is_empty());
    }
}
