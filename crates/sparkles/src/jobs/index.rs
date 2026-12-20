//! Derived from committed run headers only. No payload, bearer or wall-clock
//! approximation of a lease deadline belongs in the dispatch index.

use super::Jobs;
use super::ledger::{Ledger, Run, State};
use crate::{Error, Result};
use oxrdf::NamedNode;
use sparkles_core::control::ControlState;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};
use uuid::Uuid;

const RUN: &[u8] = b"jobs/run/";
const RECONCILE: Duration = Duration::from_secs(60);
type Order = (u64, Uuid);

struct Entry {
    principal: NamedNode,
    seq: u64,
    definition: String,
    state: State,
    due: i64,
    retry_horizon: i64,
    deadline: Option<Instant>,
    retry_of: Option<Uuid>,
}

#[derive(Default)]
pub(super) struct Counts {
    pub waiting: usize,
    pub retained: usize,
}

#[derive(Default)]
pub(super) struct Index {
    seq: Option<u64>,
    reconciled: Option<Instant>,
    entries: HashMap<Uuid, Entry>,
    pub newest: BTreeSet<Order>,
    // Queued-only scans (notably webhook coalescing) must not walk
    // retained terminal runs, retry waits or active leases.
    pub queued: BTreeSet<Order>,
    ready: HashMap<String, BTreeSet<Order>>,
    delayed: BTreeSet<(i64, Uuid)>,
    retry_deadlines: BTreeSet<(i64, Uuid)>,
    leased: BTreeSet<(Option<Instant>, Uuid)>,
    pub concurrency: HashMap<String, u32>,
    pub terminal: BTreeSet<(i64, Uuid)>,
    pub collection_after: Option<(i64, Uuid)>,
    pub predecessors: HashMap<Uuid, usize>,
    pub waiting: usize,
    pub counts: HashMap<NamedNode, Counts>,
}

impl Index {
    fn remove(&mut self, id: Uuid) {
        let Some(old) = self.entries.remove(&id) else {
            return;
        };
        if let Some(parent) = old.retry_of {
            let children = self.predecessors.get_mut(&parent).unwrap();
            *children -= 1;
            if *children == 0 {
                self.predecessors.remove(&parent);
            }
        }
        let order = (old.seq, id);
        self.newest.remove(&order);
        if old.state == State::Queued {
            self.queued.remove(&order);
        }
        let counts = self.counts.get_mut(&old.principal).unwrap();
        counts.retained -= 1;
        match old.state {
            State::Queued | State::RetryWait => {
                self.waiting -= 1;
                counts.waiting -= 1;
                self.delayed.remove(&(old.due, id));
                if old.state == State::RetryWait {
                    self.retry_deadlines.remove(&(old.retry_horizon, id));
                }
                if let Some(queue) = self.ready.get_mut(&old.definition) {
                    queue.remove(&order);
                    if queue.is_empty() {
                        self.ready.remove(&old.definition);
                    }
                }
            }
            State::Leased => {
                self.leased.remove(&(old.deadline, id));
                let count = self.concurrency.get_mut(&old.definition).unwrap();
                *count -= 1;
                if *count == 0 {
                    self.concurrency.remove(&old.definition);
                }
            }
            State::Paused => {}
            _ => {
                self.terminal.remove(&(old.due, id));
            }
        }
        if counts.retained == 0 {
            self.counts.remove(&old.principal);
        }
    }

    fn insert(&mut self, rt: &super::Runtime, run: Run) {
        let mut deadline = None;
        let id = run.id;
        if let Some(parent) = run.retry_of {
            *self.predecessors.entry(parent).or_default() += 1;
        }
        let order = (run.submitted_seq, id);
        self.newest.insert(order);
        if run.state == State::Queued {
            self.queued.insert(order);
        }
        let counts = self.counts.entry(run.principal.clone()).or_default();
        counts.retained += 1;
        let due = run.terminal_ms.or(run.next_eligible_ms).unwrap_or(i64::MIN);
        let retry_horizon = run.retry_horizon();
        match run.state {
            State::Queued | State::RetryWait => {
                self.waiting += 1;
                counts.waiting += 1;
                self.delayed.insert((due, id));
                if run.state == State::RetryWait {
                    self.retry_deadlines.insert((retry_horizon, id));
                }
            }
            State::Leased => {
                deadline = rt.lease_deadline(id, run.version);
                self.leased.insert((deadline, id));
                *self.concurrency.entry(run.definition.clone()).or_default() += 1;
            }
            State::Paused => {}
            _ => {
                self.terminal.insert((due, id));
            }
        }
        self.entries.insert(
            id,
            Entry {
                principal: run.principal,
                seq: order.0,
                definition: run.definition,
                state: run.state,
                due,
                retry_horizon,
                deadline,
                retry_of: run.retry_of,
            },
        );
    }

    #[cfg(test)]
    pub(super) fn force_reconcile(&mut self) {
        self.reconciled = None;
    }

    fn refresh(&mut self, rt: &super::Runtime, state: &ControlState) -> Result<()> {
        let current = self.reconciled.is_some_and(|t| t.elapsed() < RECONCILE);
        if current && self.seq == Some(state.seq) {
            return Ok(());
        }
        let delta = current && self.seq.and_then(|s| s.checked_add(1)) == Some(state.seq);
        // Any error or unwind while applying a delta invalidates the whole cache.
        self.seq = None;
        let mut ledger = Ledger::new(state);
        if let Some(keys) = state.changed_keys().filter(|_| delta) {
            for key in keys.iter().filter(|key| key.starts_with(RUN)) {
                let id = run_id(key)?;
                self.remove(id);
                if let Some(run) = ledger.run_header(id)? {
                    self.insert(rt, run);
                }
            }
        } else {
            // Collection progress belongs to the sweep, even when the index
            // is rebuilt between every pair of scheduled sweeps.
            *self = Self {
                collection_after: self.collection_after,
                ..Self::default()
            };
            for (key, _) in state.prefix(RUN) {
                let id = run_id(key)?;
                self.insert(
                    rt,
                    ledger.run_header(id)?.ok_or_else(|| {
                        Error::Corrupt(format!("missing job run {id} during reconciliation"))
                    })?,
                );
            }
            self.reconciled = Some(Instant::now());
        }
        self.seq = Some(state.seq);
        Ok(())
    }

    pub fn promote(&mut self, now: i64) {
        while let Some(&(due, id)) = self.delayed.first() {
            if due > now {
                break;
            }
            self.delayed.pop_first();
            let e = &self.entries[&id];
            self.ready
                .entry(e.definition.clone())
                .or_default()
                .insert((e.seq, id));
        }
    }

    pub fn ready<'a>(&'a self, name: &str, now: i64) -> impl Iterator<Item = Order> + 'a {
        self.ready
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            // A probe with a later clock must not make a retry eligible early.
            .filter(move |(_, id)| self.entries[id].due <= now)
    }

    pub fn overdue(&self, now: i64) -> impl Iterator<Item = Uuid> + '_ {
        self.retry_deadlines
            .range(..(now, Uuid::nil()))
            .map(|&(_, id)| id)
    }

    pub fn expired(&self) -> impl Iterator<Item = (Uuid, &str)> {
        let now = Instant::now();
        self.leased
            .iter()
            .take_while(move |(deadline, _)| deadline.is_none_or(|d| d <= now))
            .map(|(_, id)| (*id, self.entries[id].definition.as_str()))
    }

    pub fn active(&self, name: &str) -> impl Iterator<Item = Uuid> + '_ {
        let name = name.to_owned();
        self.entries.iter().filter_map(move |(&id, e)| {
            (e.definition == name
                && matches!(e.state, State::Queued | State::RetryWait | State::Leased))
            .then_some(id)
        })
    }
}

fn run_id(key: &[u8]) -> Result<Uuid> {
    Uuid::try_parse_ascii(&key[RUN.len()..])
        .map_err(|_| Error::Corrupt("invalid job run key".into()))
}

impl Jobs {
    pub(super) fn index(&self, state: &ControlState) -> Result<parking_lot::MutexGuard<'_, Index>> {
        let mut index = self.runtime().index.lock();
        index.refresh(self.runtime(), state)?;
        Ok(index)
    }
}
