//! Snapshots held for `atCommit`: the commit id is the handle that makes several
//! stateless calls read one state.
//!
//! Every call records the snapshot it read. A later call that names that commit gets
//! the same snapshot while the server holds it: at most [`PER_DATASET`] commits per
//! dataset and [`TOTAL`] overall (least recently used first out), each for [`IDLE`] after
//! its last use. A pin keeps its generation's files mapped, so these limits bound the
//! disk and memory an agent can keep alive.
//!
//! A commit the table does not hold is read from the dataset's retained history when
//! the dataset keeps that state (its named snapshots and retention window, F06). A call
//! may also select a state by time or by snapshot name (`at`).

use super::errors::ToolError;
use crate::state::Dataset;
use parking_lot::Mutex;
use sparkles::error::Error;
use sparkles::history::{At, HistoryOptions};
use sparkles::store::Snapshot;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub const PER_DATASET: usize = 4;
pub const TOTAL: usize = 32;
pub const IDLE: Duration = Duration::from_secs(600);

/// Retain only fixed-size continuation metadata under the snapshot's own
/// lifetime. No rows, queries, bindings or additional snapshot owners survive.
pub const CURSORS_PER_PIN: usize = 32;

#[derive(Clone, Copy)]
pub(super) struct Cursor {
    pub id: uuid::Uuid,
    pub offset: usize,
    pub options: u64,
    pub prefix: u64,
}

fn expired() -> ToolError {
    ToolError::new(
        "cursor-expired",
        410,
        "the continuation expired or was evicted",
    )
    .hint("restart the query without cursor, offset or atCommit")
}

/// Keep the configuration identity with the in-flight read even if the LRU
/// evicts its entry. An explicit commit can pin different settings at the head.
#[derive(Clone)]
pub(super) struct ReadPin {
    pub snap: Arc<Snapshot>,
    pinned_config: bool,
}

struct Pin {
    cursors: VecDeque<(Instant, Cursor)>,
    read: ReadPin,
    /// the dataset instance the snapshot belongs to: a dataset deleted and recreated
    /// under the same name never serves old pins
    owner: Weak<Dataset>,
    last_used: Instant,
}

#[derive(Default)]
pub struct Pins {
    inner: Mutex<HashMap<String, VecDeque<Pin>>>,
    pub(super) hashes: std::hash::RandomState,
    /// test hook: added to the clock
    offset: Mutex<Duration>,
}

impl Pins {
    fn now(&self) -> Instant {
        Instant::now() + *self.offset.lock()
    }

    /// Test hook: move the pin clock forward.
    #[cfg(test)]
    pub fn advance(&self, d: Duration) {
        *self.offset.lock() += d;
    }

    /// The snapshot a call reads: the head without `at`, else the state `at` selects.
    /// A commit that is the head or still held here is served from memory. Any other
    /// commit is read from the dataset's retained history, when the dataset keeps that
    /// state. The snapshot is recorded (or its pin refreshed), so that the next call
    /// that names its commit is served from memory. `engine` maps the other errors of
    /// reading a past state, such as a timeout or a budget, to tool errors.
    pub fn resolve(
        &self,
        ds: &Arc<Dataset>,
        at: Option<&At>,
        ho: &HistoryOptions,
        engine: &dyn Fn(Error) -> ToolError,
    ) -> Result<Arc<Snapshot>, ToolError> {
        Ok(self.resolve_read(ds, at, ho, engine)?.snap)
    }

    pub(super) fn resolve_read(
        &self,
        ds: &Arc<Dataset>,
        at: Option<&At>,
        ho: &HistoryOptions,
        engine: &dyn Fn(Error) -> ToolError,
    ) -> Result<ReadPin, ToolError> {
        let head = ds.store.snapshot();
        let now = self.now();
        let cfg_active = ds.store.configuration_history_activated();
        // Named snapshots may carry their own PinnedConfiguration distinct from the RDF
        // commit's binding, and may expire or be replaced: always resolve directly through
        // `snapshot_at` without reducing to `At::Commit` or serving commit-keyed pins.
        if let Some(sel @ At::Snapshot(_)) = at {
            return match ds.store.snapshot_at(sel, ho) {
                Ok((snap, _)) => Ok(ReadPin {
                    snap,
                    pinned_config: true,
                }),
                Err(e) => Err(history_error(ds, sel, head.commit, e, engine)),
            };
        }
        let c = match at {
            None | Some(At::Head) => None,
            Some(At::Commit(c)) => Some(*c),
            Some(sel) => match ds.store.resolve(sel) {
                Ok(r) => Some(r.commit.seq),
                Err(e) => return Err(history_error(ds, sel, head.commit, e, engine)),
            },
        };
        let c = {
            let mut inner = self.inner.lock();
            expire(&mut inner, now);
            // The live head never replaces the historical configuration of
            // an explicit commit, even when their sequence numbers agree.
            let Some(c) = c.filter(|&c| cfg_active || c != head.commit) else {
                let read = ReadPin {
                    snap: head,
                    pinned_config: false,
                };
                touch(&mut inner, ds, read.clone(), now);
                return Ok(read);
            };
            if let Some(p) = inner.get_mut(&ds.key()).and_then(|pins| {
                pins.iter_mut().find(|p| {
                    p.read.snap.commit == c
                        && (!cfg_active || p.read.pinned_config)
                        && p.owner.ptr_eq(&Arc::downgrade(ds))
                })
            }) {
                p.last_used = now;
                return Ok(p.read.clone());
            }
            if c > head.commit {
                return Err(ToolError::new(
                    "unknown-commit",
                    404,
                    format!(
                        "commit {c} does not exist in dataset {} (head is {})",
                        ds.name, head.commit
                    ),
                )
                .hint("use the commit of an earlier result, or omit atCommit to read the head"));
            }
            c
        };
        // Not held here (or needs historical configuration pinning): resolve from the
        // dataset's retained history. The table's lock is not held while materializing.
        let sel = At::Commit(c);
        let snap = match ds.store.snapshot_at(&sel, ho) {
            Ok((snap, _)) => snap,
            Err(e) => return Err(history_error(ds, &sel, head.commit, e, engine)),
        };
        let mut inner = self.inner.lock();
        let read = ReadPin {
            snap,
            pinned_config: cfg_active,
        };
        touch(&mut inner, ds, read.clone(), self.now());
        Ok(read)
    }

    pub(super) fn resume(
        &self,
        ds: &Arc<Dataset>,
        token: &str,
    ) -> Result<(ReadPin, Cursor), ToolError> {
        let id =
            uuid::Uuid::parse_str(token).map_err(|_| ToolError::bad_argument("invalid cursor"))?;
        let now = self.now();
        let mut inner = self.inner.lock();
        expire(&mut inner, now);
        for pin in inner.get_mut(&ds.key()).into_iter().flatten() {
            if pin.owner.ptr_eq(&Arc::downgrade(ds))
                && let Some((_, cursor)) = pin.cursors.iter().find(|(issued, cursor)| {
                    cursor.id == id && now.saturating_duration_since(*issued) < IDLE
                })
            {
                pin.last_used = now;
                return Ok((pin.read.clone(), *cursor));
            }
        }
        Err(expired())
    }

    pub(super) fn remember(&self, ds: &Arc<Dataset>, read: ReadPin, cursor: Cursor) {
        // The query owns the snapshot until it publishes the next page. Restore
        // an evicted pin and attach the new cursor under the same lock. Older
        // cursors that expired during execution stay expired.
        let mut inner = self.inner.lock();
        let now = self.now();
        expire(&mut inner, now);
        let pin = touch(&mut inner, ds, read, now);
        if pin.cursors.len() >= CURSORS_PER_PIN {
            pin.cursors.pop_front();
        }
        pin.cursors.push_back((now, cursor));
    }

    /// Whether commit `c` of `ds` is held (for tests).
    #[cfg(any(test, feature = "failpoints"))]
    pub fn holds(&self, ds: &Arc<Dataset>, c: u64) -> bool {
        self.inner.lock().get(&ds.key()).is_some_and(|pins| {
            pins.iter()
                .any(|p| p.read.snap.commit == c && p.owner.ptr_eq(&Arc::downgrade(ds)))
        })
    }
}

fn expire(inner: &mut HashMap<String, VecDeque<Pin>>, now: Instant) {
    for pins in inner.values_mut() {
        pins.retain(|p| {
            now.saturating_duration_since(p.last_used) < IDLE && p.owner.strong_count() > 0
        });
    }
    inner.retain(|_, pins| !pins.is_empty());
}

fn touch<'a>(
    inner: &'a mut HashMap<String, VecDeque<Pin>>,
    ds: &Arc<Dataset>,
    read: ReadPin,
    now: Instant,
) -> &'a mut Pin {
    let owner = Arc::downgrade(ds);
    let key = ds.key();
    let pins = inner.entry(key.clone()).or_default();
    pins.retain(|p| p.owner.ptr_eq(&owner));
    // Live and historical views of one RDF commit can carry different
    // configurations. Do not move a cursor between those views.
    if let Some(i) = pins.iter().position(|p| {
        p.read.snap.commit == read.snap.commit
            && p.read.snap.branch_id == read.snap.branch_id
            && p.read.pinned_config == read.pinned_config
            && p.read.snap.historical == read.snap.historical
    }) {
        let pin = &mut inner.get_mut(&key).expect("existing pin")[i];
        pin.last_used = now;
        pin.read = read;
        return pin;
    }
    // Make room before inserting so timestamp ties cannot evict the new page.
    if pins.len() >= PER_DATASET {
        pins.remove(lru(pins.iter()));
    }
    // the overall limit: drop the least recently used pin of any dataset
    while inner.values().map(VecDeque::len).sum::<usize>() >= TOTAL {
        let Some((name, i)) = inner
            .iter()
            .flat_map(|(n, pins)| {
                pins.iter()
                    .enumerate()
                    .map(move |(i, p)| (n, i, p.last_used))
            })
            .min_by_key(|(_, _, t)| *t)
            .map(|(n, i, _)| (n.clone(), i))
        else {
            break;
        };
        if let Some(pins) = inner.get_mut(&name) {
            pins.remove(i);
        }
        inner.retain(|_, pins| !pins.is_empty());
    }
    let pins = inner.entry(key).or_default();
    pins.push_back(Pin {
        cursors: VecDeque::new(),
        read,
        owner,
        last_used: now,
    });
    pins.back_mut().expect("just inserted")
}

fn lru<'a>(pins: impl Iterator<Item = &'a Pin>) -> usize {
    pins.enumerate()
        .min_by_key(|(_, p)| p.last_used)
        .map_or(0, |(i, _)| i)
}

/// The tool error for a state that cannot be read: a commit, time or snapshot that does
/// not exist, or a state the dataset no longer keeps.
fn history_error(
    ds: &Dataset,
    at: &At,
    head: u64,
    e: Error,
    engine: &dyn Fn(Error) -> ToolError,
) -> ToolError {
    match e {
        Error::NotFound(m) => {
            ToolError::new("unknown-commit", 404, format!("{m} in dataset {}", ds.name)).hint(
                "list the commits with list_commits, or omit at and atCommit to read the head",
            )
        }
        Error::HistoryGone(_) | Error::HistoryUnsupported(_) => {
            let what = match at {
                At::Commit(c) => format!("commit {c}"),
                other => other.to_string(),
            };
            let t = ToolError::new(
                "unknown-commit",
                410,
                format!(
                    "{what} is no longer held (head is {head}); rerun without atCommit — results may differ from earlier pages"
                ),
            );
            let readable: Vec<String> = ds
                .store
                .history()
                .reconstructable
                .iter()
                .filter(|r| r.0 < head)
                .map(|&(a, b)| match b.min(head) {
                    b if b == a => a.to_string(),
                    b => format!("{a} to {b}"),
                })
                .collect();
            if readable.is_empty() {
                t.hint("this dataset keeps no past states; an administrator can keep them with a retention window or a named snapshot")
            } else {
                t.hint(format!(
                    "this dataset still keeps commits {}",
                    readable.join(", ")
                ))
            }
        }
        e => engine(e),
    }
}
