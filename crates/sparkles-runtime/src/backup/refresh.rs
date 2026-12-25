//! The consecutive failures of each repository's background refresh, and the event
//! `repository.refresh.failed` (spec C21 §3.1).
//!
//! Refreshes of one repository may overlap, so each takes a ticket when it starts and
//! its outcome counts only when no later one has counted. The counts live in the
//! process. The lock is held while the event is raised or cleared, so that a success and
//! a failure that end together leave the condition as the later one says.
//!
//! An outcome belongs to the registry entry it was read from, so one that ends after the
//! entry was replaced counts for nothing. The first refreshes run while the datasets still
//! open, so what fails then is reported once the server is ready ([`Refreshes::started`]).

use super::BackupState;
use crate::notify::events::{self, RefreshFailure};
use crate::obs::Phase;
use crate::state::AppState;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use sparkles_backup::RepoConfig;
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
    /// why the last one failed
    error: String,
    /// a failure during the start, which is not reported yet
    deferred: bool,
    /// where the repository was at the latest outcome
    config: RepoConfig,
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

    /// Count the outcome of the refresh `ticket` of the registry entry `generation` of
    /// repository `name`, and raise or clear the event of the datasets it concerns. Blocks
    /// on the notifier's state file.
    #[doc(hidden)]
    pub fn finish(
        &self,
        b: &BackupState,
        name: &str,
        (generation, ticket): (u64, u64),
        outcome: Outcome,
        now: DateTime<Utc>,
    ) {
        let error = match outcome {
            Outcome::Refreshed => None,
            Outcome::Failed(e) => Some(e),
            Outcome::Void => return,
        };
        let mut repos = self.repos.lock();
        let entry = b.registry.repos.read().get(name).map(|e| {
            let current = e.generation() == generation;
            current.then(|| e.config.clone())
        });
        let config = match entry {
            None => {
                repos.remove(name);
                return;
            }
            // the entry was replaced since the refresh read it
            Some(None) => return,
            Some(Some(config)) => config,
        };
        let r = repos.entry(name.to_string()).or_default();
        if ticket <= r.ticket {
            return;
        }
        let st = self.st.get().and_then(Weak::upgrade);
        if r.ticket > 0 && !r.config.same_location(&config) {
            // another repository took the name: the failures were the old one's
            *r = Repo::default();
            if let Some(st) = &st {
                events::repository_refreshed(st, name);
            }
        }
        r.ticket = ticket;
        r.config = config;
        let Some(error) = error else {
            r.failures = 0;
            r.since = None;
            r.deferred = false;
            if let Some(st) = st {
                events::repository_refreshed(&st, name);
            }
            return;
        };
        r.failures = r.failures.saturating_add(1);
        r.since.get_or_insert(now);
        r.error = error;
        let Some(st) = st else { return };
        // the datasets that do not serve yet would miss the event
        r.deferred = st.phase() == Phase::Starting;
        if !r.deferred {
            report(&st, b, name, r, now);
        }
    }

    /// The datasets are open and the server is ready: report what failed before, unless
    /// another repository has taken the name since. Its own refreshes count from zero.
    pub(crate) fn started(&self, st: &Arc<AppState>, b: &BackupState, now: DateTime<Utc>) {
        for (name, r) in self.repos.lock().iter_mut() {
            if !std::mem::take(&mut r.deferred) {
                continue;
            }
            let same = (b.registry.repos.read().get(name))
                .is_some_and(|e| r.config.same_location(&e.config));
            if same {
                report(st, b, name, r, now);
            } else {
                *r = Repo::default();
                events::repository_refreshed(st, name);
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

/// Raise the event of repository `name` for each dataset whose threshold its consecutive
/// failures have reached.
fn report(st: &Arc<AppState>, b: &BackupState, name: &str, r: &Repo, now: DateTime<Utc>) {
    if r.failures == 0 {
        return;
    }
    for ds in st.datasets().into_keys() {
        let Some(after) = threshold(st, b, name, &ds) else {
            continue;
        };
        if r.failures >= after {
            events::repository_refresh_failed(
                st,
                &RefreshFailure {
                    repository: name,
                    dataset: &ds,
                    error: &r.error,
                    failures: r.failures,
                    notify_after: after,
                    since: r.since.unwrap_or(now),
                },
                now,
            );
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
