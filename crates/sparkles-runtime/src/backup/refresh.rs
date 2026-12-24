//! The consecutive failures of each repository's background refresh, and the event
//! `repository.refresh.failed` (spec C21 §3.1).
//!
//! Refreshes of one repository may overlap, so each takes a ticket when it starts and
//! its outcome counts only when no later one has counted. The counts live in the
//! process. The lock is held while the event is raised or cleared, so that a success and
//! a failure that end together leave the condition as the later one says.

use super::BackupState;
use crate::notify::events::{self, RefreshFailure};
use crate::state::AppState;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

/// How a refresh ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Refreshed,
    Failed(String),
    /// cancelled, or overtaken by a change of the repository's configuration
    Void,
}

#[derive(Default)]
struct Repo {
    /// the ticket of the latest refresh counted
    ticket: u64,
    failures: u32,
    /// the first of the consecutive failures
    since: Option<DateTime<Utc>>,
}

/// The refreshes of this process (`BackupState::refreshes`).
#[derive(Default)]
pub struct Refreshes {
    next: AtomicU64,
    repos: Mutex<BTreeMap<String, Repo>>,
    st: OnceLock<Weak<AppState>>,
}

impl Refreshes {
    /// The ticket of a refresh that starts now.
    pub(super) fn start(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Report failures through the notifier of `st` from now on.
    #[doc(hidden)]
    pub fn report_to(&self, st: &Arc<AppState>) {
        let _ = self.st.set(Arc::downgrade(st));
    }

    /// Count the outcome of the refresh `ticket` of repository `name`, and raise or clear
    /// the event of the datasets it concerns. Blocks on the notifier's state file.
    #[doc(hidden)]
    pub fn finish(
        &self,
        b: &BackupState,
        name: &str,
        ticket: u64,
        outcome: Outcome,
        now: DateTime<Utc>,
    ) {
        let error = match outcome {
            Outcome::Refreshed => None,
            Outcome::Failed(e) => Some(e),
            Outcome::Void => return,
        };
        let mut repos = self.repos.lock();
        if !b.registry.repos.read().contains_key(name) {
            repos.remove(name);
            return;
        }
        let r = repos.entry(name.to_string()).or_default();
        if ticket <= r.ticket {
            return;
        }
        r.ticket = ticket;
        let st = self.st.get().and_then(Weak::upgrade);
        let Some(error) = error else {
            r.failures = 0;
            r.since = None;
            if let Some(st) = st {
                events::repository_refreshed(&st, name);
            }
            return;
        };
        r.failures = r.failures.saturating_add(1);
        let since = *r.since.get_or_insert(now);
        let Some(st) = st else { return };
        for ds in st.datasets().into_keys() {
            let Some(after) = threshold(&st, b, name, &ds) else {
                continue;
            };
            if r.failures >= after {
                events::repository_refresh_failed(
                    &st,
                    &RefreshFailure {
                        repository: name,
                        dataset: &ds,
                        error: &error,
                        failures: r.failures,
                        notify_after: after,
                        since,
                    },
                    now,
                );
            }
        }
    }

    /// Forget the repositories that are gone, and clear the event of each dataset that
    /// its repository no longer concerns.
    pub(crate) fn sweep(&self, st: &AppState, b: &BackupState) {
        let mut repos = self.repos.lock();
        {
            let registered = b.registry.repos.read();
            repos.retain(|name, _| registered.contains_key(name));
        }
        for (key, repository, dataset) in events::refresh_conditions(st) {
            // a dataset that is registered but not served now, as during the start, keeps it
            if st.get(&dataset).is_none() && st.catalog.list().iter().any(|d| d.name == dataset) {
                continue;
            }
            if threshold(st, b, &repository, &dataset).is_none() {
                crate::notify::clear(st, &key);
            }
        }
    }
}

/// `backup.refresh.notifyAfterFailures` of the dataset `ds`, when an enabled policy backs
/// it up into the registered repository `repository`.
fn threshold(st: &AppState, b: &BackupState, repository: &str, ds: &str) -> Option<u32> {
    if !b.registry.repos.read().contains_key(repository) {
        return None;
    }
    let concerned = b.registry.policies.read().values().any(|p| {
        p.config.enabled
            && p.config.repository == repository
            && p.config
                .datasets
                .iter()
                .any(|g| sparkles::backup::policy::matches_dataset(g, ds))
    });
    if !concerned {
        return None;
    }
    let ds = st.get(ds)?;
    let settings: crate::settings::backup::BackupSettings =
        crate::settings::effective(st, &ds, &crate::settings::BACKUP);
    settings.notify_after_failures()
}
