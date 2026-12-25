//! Freshness of materialized inferences.
//!
//! A materialization records the commit (`seq`) it wrote, or the unchanged head it read
//! when it changed nothing, together with the dataset id and the graphs it read. The
//! inferences are fresh while no later commit changed one of those graphs (the default
//! graph alone, unless the run read others or followed imports). Commits to other
//! graphs, the inferred graph included, leave them fresh; `commits_since` still counts
//! every commit. A router version change never marks an existing materialization stale:
//! the record still describes a valid closure for its resolved profile, and the next run
//! re-resolves under the new router version.

use super::ReasoningRecord;
use crate::error::Result;
use crate::store::{Snapshot, Store};
use serde::Serialize;

#[cfg(all(test, feature = "ontology"))]
thread_local! {
    static TEST_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Test-only observation of entry into the generic legacy freshness path.
#[cfg(all(test, feature = "ontology"))]
pub(crate) fn take_test_calls() -> usize {
    TEST_CALLS.with(|calls| calls.replace(0))
}

/// How the recorded inferences relate to a commit of the dataset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Freshness {
    /// `None`: unknown (no recorded position, or one from another dataset)
    pub stale: Option<bool>,
    /// the commits since the materialization, when they can be counted
    pub commits_since: Option<u64>,
    /// why the inferences are stale, or why their freshness is unknown
    pub reason: Option<String>,
}

impl ReasoningRecord {
    /// Whether the run ended at or before commit `at` of `store`, or `None` when the
    /// record holds no position among that store's commits.
    #[doc(hidden)]
    pub fn ended_by(&self, store: &Store, at: u64) -> Option<bool> {
        let commit = self.commit?;
        let placed = self.position_source.as_deref() == Some("commit")
            && self.dataset_id.as_deref() == Some(store.dataset_id().to_string().as_str());
        placed.then_some(commit <= at)
    }
}

/// The freshness of the inferences `record` describes at commit `at` of `store`.
pub fn freshness(record: &ReasoningRecord, store: &Store, at: u64) -> Freshness {
    checked_freshness(record, store, at, &|| Ok(())).expect("unconditional freshness check")
}

#[cfg(feature = "reasoning")]
pub(crate) fn checked_snapshot_freshness(
    record: &ReasoningRecord,
    store: &Store,
    snapshot: &Snapshot,
    check: &dyn Fn() -> Result<()>,
) -> Result<Freshness> {
    check_at(record, store, snapshot.commit, Some(snapshot), check)
}

fn checked_freshness(
    record: &ReasoningRecord,
    store: &Store,
    at: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<Freshness> {
    check_at(record, store, at, None, check)
}

fn check_at(
    record: &ReasoningRecord,
    store: &Store,
    at: u64,
    pinned: Option<&Snapshot>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Freshness> {
    check()?;
    #[cfg(all(test, feature = "ontology"))]
    TEST_CALLS.with(|calls| calls.set(calls.get() + 1));
    let unknown = |why: &str| Freshness {
        stale: None,
        commits_since: None,
        reason: Some(why.to_string()),
    };
    if record.inherited_stale {
        return Ok(Freshness {
            stale: Some(true),
            commits_since: None,
            reason: Some("inherited from source at clone time".into()),
        });
    }
    let Some(commit) = record.commit else {
        return Ok(unknown(
            "no recorded store position (materialized by an older version)",
        ));
    };
    if record.position_source.as_deref() != Some("commit") {
        return Ok(unknown("recorded position is not a commit"));
    }
    let dataset = store.dataset_id();
    if record.dataset_id.as_deref() != Some(dataset.to_string().as_str()) {
        return Ok(unknown("recorded for another dataset"));
    }
    if record.storage.is_some() {
        let current = store.snapshot();
        let snap = pinned.unwrap_or(&current);
        if record.storage.as_deref() != Some("layer")
            || snap.commit != at
            || at != commit
            || snap.derived_layer().is_none()
        {
            return Ok(Freshness {
                stale: Some(true),
                commits_since: at.checked_sub(commit),
                reason: Some("the derived layer is unavailable for this snapshot".into()),
            });
        }
    }
    Ok(match at.cmp(&commit) {
        std::cmp::Ordering::Equal if pinned.is_none() => Freshness {
            stale: Some(false),
            commits_since: Some(0),
            reason: None,
        },
        std::cmp::Ordering::Equal | std::cmp::Ordering::Greater => {
            let n = at - commit;
            // Equal commits skip the graph scan but still authenticate a retained view.
            let watched = if n == 0 {
                Vec::new()
            } else {
                watched_graphs(record)
            };
            let changed = if pinned.is_none() && watched.iter().all(|g| g == "default") {
                // Preserve the commit-only status API's direct catalog semantics.
                Some(!watched.is_empty() && store.default_graph_changed(commit, at))
            } else {
                store.reasoning_inputs_changed_at(dataset, commit, at, pinned, watched, check)?
            };
            match changed {
                Some(false) => Freshness {
                    stale: Some(false),
                    commits_since: Some(n),
                    reason: None,
                },
                Some(true) => Freshness {
                    stale: Some(true),
                    commits_since: Some(n),
                    reason: Some(format!(
                        "{n} commit{} since materialization",
                        if n == 1 { "" } else { "s" }
                    )),
                },
                None => Freshness {
                    stale: Some(true),
                    commits_since: Some(n),
                    reason: Some(
                        "the changes since the materialization can no longer be read".into(),
                    ),
                },
            }
        }
        std::cmp::Ordering::Less => Freshness {
            stale: Some(true),
            commits_since: None,
            reason: Some("store position moved backwards".into()),
        },
    })
}

/// The graphs whose changes make `record`'s inferences stale: `default` or IRIs.
pub fn watched_graphs(record: &ReasoningRecord) -> Vec<String> {
    record
        .watched_graphs
        .clone()
        .unwrap_or_else(|| vec!["default".to_string()])
}

/// The reasoning record of a dataset with the freshness of its inferences at the head.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ReasoningStatus {
    pub record: ReasoningRecord,
    /// the head commit
    pub head: u64,
    pub freshness: Freshness,
}

impl ReasoningStatus {
    /// The status of `record` at the head of `store`.
    pub fn of(record: ReasoningRecord, store: &Store) -> ReasoningStatus {
        let head = store.head_commit().seq;
        let freshness = freshness(&record, store, head);
        ReasoningStatus {
            record,
            head,
            freshness,
        }
    }
}

#[cfg(all(test, feature = "failpoints"))]
mod tests {
    use super::*;
    use crate::store::ChangeLogSettings;
    use crate::store::{ChangeLogReadEvent, set_changelog_read_observer};
    use crate::{Dataset, Error};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    const WINDOW: u64 = 1024;

    fn record(ds: &Dataset) -> ReasoningRecord {
        ReasoningRecord {
            commit: Some(ds.snapshot().commit),
            dataset_id: Some(ds.store().dataset_id().to_string()),
            position_source: Some("commit".into()),
            watched_graphs: Some(vec!["urn:watch".into()]),
            ..Default::default()
        }
    }

    #[test]
    fn stop_between_windows_does_not_publish_a_complete_answer() {
        let ds = Dataset::memory();
        let r = record(&ds);
        for i in 0..WINDOW {
            let op = if i % 2 == 0 { "INSERT" } else { "DELETE" };
            ds.update(&format!(
                "{op} DATA {{ GRAPH <urn:other> {{ <urn:x> a <urn:C> }} }}"
            ))
            .unwrap();
        }
        ds.update("INSERT DATA { GRAPH <urn:watch> { <urn:x> a <urn:C> } }")
            .unwrap();
        ds.update("DELETE DATA { GRAPH <urn:watch> { <urn:x> a <urn:C> } }")
            .unwrap();
        let head = ds.snapshot().commit;
        assert_eq!(head, WINDOW + 2);
        ds.store().flush_change_log().unwrap();
        // Only the second window has a candidate for this graph.
        let stop = Arc::new(AtomicBool::new(false));
        let seen = stop.clone();
        set_changelog_read_observer(Some(Arc::new(move |event| {
            if event == ChangeLogReadEvent::CandidateCheck {
                seen.store(true, Ordering::Relaxed);
            }
        })));
        let result = checked_freshness(&r, ds.store(), head, &|| {
            if stop.load(Ordering::Relaxed) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        set_changelog_read_observer(None);
        assert!(matches!(result, Err(Error::Cancelled)));
        let f = freshness(&r, ds.store(), head);
        assert_eq!(f.stale, Some(true));
        assert!(f.reason.unwrap().ends_with("since materialization"));
        assert_eq!(freshness(&r, ds.store(), WINDOW).stale, Some(false));
        assert_eq!(freshness(&r, ds.store(), WINDOW + 1).stale, Some(true));
    }

    #[test]
    fn a_reset_while_extending_a_clean_prefix_rechecks_the_whole_range() {
        let ds = Dataset::memory();
        let r = record(&ds);
        ds.update("INSERT DATA { GRAPH <urn:other> { <urn:x> a <urn:C> } }")
            .unwrap();
        assert_eq!(freshness(&r, ds.store(), 1).stale, Some(false));
        ds.update("INSERT DATA { GRAPH <urn:watch> { <urn:x> a <urn:C> } }")
            .unwrap();
        ds.store().flush_change_log().unwrap();
        let read = Arc::new(AtomicBool::new(false));
        let seen = read.clone();
        set_changelog_read_observer(Some(Arc::new(move |event| {
            if event == ChangeLogReadEvent::RecordDecode {
                seen.store(true, Ordering::Relaxed);
            }
        })));
        let reset = std::cell::Cell::new(false);
        let f = checked_freshness(&r, ds.store(), 2, &|| {
            // An empty, nonblocking scan detects release of the log lock.
            // Never try to reset the log from inside the locked visitor.
            if read.load(Ordering::Relaxed)
                && !reset.get()
                && ds
                    .store()
                    .try_published_history_changes(
                        &crate::store::HistoryQuery {
                            from: Some(crate::store::HistoryBound::Commit(3)),
                            ..Default::default()
                        },
                        1 << 20,
                    )
                    .is_ok()
            {
                reset.set(true);
                ds.store().set_change_log_settings(ChangeLogSettings {
                    enabled: Some(false),
                    ..Default::default()
                })?;
            }
            Ok(())
        })
        .unwrap();
        set_changelog_read_observer(None);
        assert!(reset.get());
        assert_eq!(f.stale, Some(true));
        assert_eq!(
            f.reason.as_deref(),
            Some("the changes since the materialization can no longer be read")
        );
    }
}
