//! History for in-memory stores: named snapshots and the retention window keep past
//! states as snapshots, which share their structure with the live one.

use super::*;
use crate::history::{At, HistoryGone, NamedSnapshot, Pin, Retention};

impl Store {
    /// Store the admitted pair of commit `seq` and show its `snapshot`. This is primary
    /// memory history, not certification from a current settings digest.
    ///
    /// When [`remember_past`](Self::remember_past) has already trimmed history to
    /// `seq`, the configuration head is `seq` and the trim here does no work. When it
    /// returned early, the trim moves the configuration head here. The commit the
    /// store showed keeps its binding until the swap, which runs under the history
    /// lock: a pin deleted after the trim cannot drop the binding of the state that is
    /// still live, and a source hold or evidence read that loads the live snapshot
    /// under the lock sees either the old head while it is bound or the new one. The
    /// replaced snapshot is dropped after the lock is released.
    pub(super) fn publish_configured(
        &self,
        seq: u64,
        binding: crate::history::ConfigurationBinding,
        snapshot: Arc<Snapshot>,
    ) {
        let Some(mem) = &self.mem_history else {
            self.current.store(snapshot);
            return;
        };
        let mut history = mem.lock();
        if binding.configuration().is_some() {
            history.configurations.insert(seq, binding);
        }
        history.trim_configurations(seq);
        let replaced = self.current.swap(snapshot);
        history.show_head(seq);
        drop(history);
        drop(replaced);
    }

    /// The `410` of an in-memory store's commit that no pin or window keeps.
    pub(super) fn mem_gone(
        &self,
        seq: u64,
        head: u64,
        snapshot: Option<String>,
        metadata: Option<CommitInfo>,
    ) -> Error {
        crate::history::uncontrolled(self.mem_gone_with(
            seq,
            head,
            snapshot,
            metadata,
            &crate::budgeted::Unlimited,
        ))
    }

    /// [`mem_gone`](Self::mem_gone) under `limit`. An accounting control locks the
    /// history under its control and charges the ranges and the message.
    pub(super) fn mem_gone_with<C: crate::budgeted::Control>(
        &self,
        seq: u64,
        head: u64,
        snapshot: Option<String>,
        metadata: Option<CommitInfo>,
        limit: &C,
    ) -> Result<Error> {
        let reconstructable = match &self.mem_history {
            Some(history) => limit.lock(history)?.reconstructable_with(head, limit)?,
            None => crate::history::merge_ranges(std::iter::once((head, head)), limit)?,
        };
        if C::ACCOUNTS {
            limit.check(512)?;
        }
        Ok(Error::HistoryGone(Box::new(HistoryGone {
            message: format!(
                "commit {seq} is no longer reconstructable; an in-memory dataset keeps the states its snapshots and retention window hold"
            ),
            seq: Some(seq),
            at: None,
            head,
            snapshot,
            reconstructable,
            metadata,
        })))
    }

    /// Keep the live state as a past one, if the window or an active replay fence wants
    /// it, before commit `head` replaces it. Call with the writer lock held.
    ///
    /// When retention windows are disabled and no replay fence is registered, returns
    /// without loading the ArcSwap fence view or acquiring the clock mutex.
    pub(super) fn remember_past(&self, head: u64, prev_commit: Option<CommitInfo>) {
        let Some(mem) = &self.mem_history else { return };
        let mut m = mem.lock();
        let r = m.retention;
        let windowed = r.keep_commits.is_some_and(|n| n > 0) || r.keep_age_ms.is_some();
        let has_fences = self.replay_fences.has_any();
        if !windowed && !has_fences {
            if !m.window.is_empty() || !m.replay_held.is_empty() {
                m.clear_past(head);
            }
            return;
        }
        let now = self.now_ms();
        let fence_floor = if has_fences {
            m.replay_fences.as_ref().and_then(|view| view.floor_at(now))
        } else {
            None
        };
        if !windowed && fence_floor.is_none() {
            if !m.window.is_empty() || !m.replay_held.is_empty() {
                m.clear_past(head);
            }
            return;
        }
        let prev = self.current.load_full();
        let prev_past = (prev.commit < head).then(|| Arc::new(past(&prev)));
        if let Some(ref snap) = prev_past {
            if windowed && m.window.back().is_none_or(|s| s.commit < prev.commit) {
                m.window.push_back(snap.clone());
            }
            if let Some(floor) = fence_floor
                && prev.commit >= floor
            {
                let info = prev_commit
                    .or_else(|| m.kept_commit(prev.commit))
                    .or_else(|| self.catalog.lock().get(prev.commit));
                if let Some(info) = info {
                    m.replay_held.insert(prev.commit, (info, snap.clone()));
                }
            }
        }
        let cat = self.catalog.lock();
        let ts = |s: u64| match s == head {
            // the new commit is not in the catalog yet: it happens now
            true => Some(now),
            false => cat.get(s).map(|c| c.timestamp_ms),
        };
        m.trim(head, now, &ts);
    }

    pub(super) fn mem_snapshots(&self) -> Vec<NamedSnapshot> {
        let Some(mem) = &self.mem_history else {
            return Vec::new();
        };
        let m = mem.lock();
        let mut v: Vec<NamedSnapshot> = m
            .pins
            .iter()
            .map(|(name, (p, _))| self.mem_named(name, p))
            .collect();
        v.sort_by(|a, b| (a.seq, &a.name).cmp(&(b.seq, &b.name)));
        v
    }

    fn mem_named(&self, name: &str, p: &Pin) -> NamedSnapshot {
        NamedSnapshot {
            name: name.to_string(),
            seq: p.seq,
            commit: self.catalog.lock().get(p.seq),
            created_ms: p.created_ms,
            note: p.note.clone(),
            expires_ms: p.expires_ms,
            generation: Some("mem".into()),
            reconstructable: true,
            warm: p.warm,
            text_bytes: 0,
        }
    }

    pub(super) fn mem_create_snapshot_selected(
        &self,
        name: &str,
        at: &At,
        o: &crate::history::SnapshotOptions,
        selected: Option<&crate::history::PinnedConfiguration>,
    ) -> Result<(NamedSnapshot, bool)> {
        let mem = self.mem_history.as_ref().expect("an in-memory store");
        let w = self.admitted_writer()?;
        let r = self.resolve_with(at, w.head)?;
        let seq = r.commit.seq;
        let live = self.snapshot();
        let m = mem.lock();
        if let Some((p, _)) = m.pins.get(name) {
            if p.seq == seq
                && selected.is_none_or(|selected| {
                    p.configuration
                        .as_ref()
                        .is_some_and(|existing| existing.binding == selected.binding)
                })
            {
                return Ok((self.mem_named(name, p), false));
            }
            return Err(Error::Conflict(format!(
                "snapshot '{name}' already pins commit {}",
                p.seq
            )));
        }
        if m.pins.len() >= self.opts.max_snapshots {
            return Err(Error::Conflict(format!(
                "history-limit: at most {} snapshots",
                self.opts.max_snapshots
            )));
        }
        drop(m);
        let preparation = super::managed_history::administrative_preparation()?;
        let configuration = match selected {
            Some(selected) => {
                selected.validate(self.owner_dataset_id())?;
                Some(selected.clone())
            }
            None => self.pin_configuration_at(at, seq, &preparation)?,
        };
        let mut m = mem.lock();
        let snap = if seq == live.commit {
            Arc::new(past(&live))
        } else {
            match m.get(seq) {
                Some(s) => s,
                None => {
                    drop(m);
                    return Err(self.mem_gone(seq, w.head.seq, None, Some(r.commit)));
                }
            }
        };
        let pin = Pin {
            seq,
            created_ms: self.now_ms(),
            note: o.note.clone(),
            expires_ms: o.expires_ms,
            warm: o.warm,
            configuration,
            text_index: None,
            text_bytes: 0,
        };
        m.pins.insert(name.to_string(), (pin.clone(), snap));
        Ok((self.mem_named(name, &pin), true))
    }

    pub(super) fn mem_delete_snapshot(&self, name: &str) -> bool {
        self.mem_history
            .as_ref()
            .is_some_and(|m| m.lock().remove_pin(name).is_some())
    }

    pub(super) fn mem_set_retention(&self, r: Retention) -> Result<()> {
        let Some(mem) = &self.mem_history else {
            return Ok(());
        };
        let w = self.admitted_writer()?;
        let head = w.head.seq;
        let now = self.now_ms();
        let mut m = mem.lock();
        m.retention = r;
        let cat = self.catalog.lock();
        let ts = |s: u64| cat.get(s).map(|c| c.timestamp_ms);
        m.trim(head, now, &ts);
        Ok(())
    }

    /// Drop pins past their expiry; returns their names.
    pub(super) fn mem_expire(&self, now_ms: i64) -> Vec<String> {
        let Some(mem) = &self.mem_history else {
            return Vec::new();
        };
        mem.lock().expire_pins(now_ms)
    }
}

/// A live snapshot kept as a past state.
pub(super) fn past(s: &Snapshot) -> Snapshot {
    Snapshot {
        historical: true,
        derived: None,
        text: None,
        version: 0,
        ..s.clone()
    }
}
