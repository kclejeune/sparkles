//! Terminal runs leave in whole families. A control-only frame atomically frees
//! their operation ids, attempts, publications and resolved delivery headers.

use super::Jobs;
use super::ledger::{Changes, Ledger, now_ms};
use super::ops::Begun;
use crate::guard::WriteOptions;
use crate::managed::OwnerKind;
use crate::{Error, Result};
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use uuid::Uuid;

pub const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Keys of runs ending after this horizon remain reserved. Older keys may
/// remain reserved for recovery, unresolved deliveries or the next batch.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Retention {
    pub horizon_ms: i64,
    pub removed: usize,
}

impl Jobs {
    /// Expire overdue retries and reclaim a bounded batch of terminal runs.
    /// Skip the writer when nothing has aged out. Legacy terminal records
    /// start their clock here.
    pub fn collect_terminal(&self) -> Result<Retention> {
        self.collect_at(now_ms(), None)
    }

    pub(super) fn collect_at(&self, now: i64, retry_of: Option<Uuid>) -> Result<Retention> {
        let mut report = Retention {
            horizon_ms: now.saturating_sub(RETENTION_MS),
            removed: 0,
        };
        let state = self.published()?;
        {
            let index = self.index(&state)?;
            if index.overdue(now).next().is_none()
                && index
                    .terminal
                    .first()
                    .is_none_or(|(time, _)| *time > report.horizon_ms)
            {
                return Ok(report);
            }
        }
        self.ensure_epoch()?;
        // The release of an ended run's source hold is repeated from the run's record, so
        // the record stays while the hold does. No ended run gets a new hold, so holds
        // read before the writer can only keep a record for longer.
        let held: Option<HashSet<Uuid>> = match self
            .ds
            .store()
            .hold_ids_with(OwnerKind::Jobs, &WriteOptions::default())
        {
            Ok(ids) => Some(ids.into_iter().collect()),
            Err(e) => {
                tracing::warn!(target: "sparkles::jobs", "no ended run is collected while the source holds cannot be read: {e}");
                None
            }
        };
        let Begun { mut t, base, .. } = self.begin(Uuid::new_v4(), None, None)?;
        let mut ledger = Ledger::new(&base);
        let recovery = ledger.recovery()?;
        self.refuse_while_recovering(&mut ledger, "job collection")?;
        let mut ended_runs = Vec::new();
        let mut changes = Changes::default();
        {
            // Rotate past pinned records. One unresolved prefix must not
            // starve later, collectible runs or make one writer scan forever.
            use std::ops::Bound::{Excluded, Unbounded};
            let mut index = self.index(&base)?;
            let mut bytes =
                self.expire_retries(&index, &mut ledger, now, &mut changes, &mut ended_runs)?;
            let after = index.collection_after.unwrap_or((i64::MIN, Uuid::nil()));
            let candidates = index
                .terminal
                .range((Excluded(after), Unbounded))
                .take_while(|(time, _)| *time <= report.horizon_ms)
                .chain(
                    index
                        .terminal
                        .range(..=after)
                        .take_while(|(time, _)| *time <= report.horizon_ms),
                );
            let mut last = None;
            for &(time, id) in candidates.take(256) {
                if bytes >= sparkles_core::control::MAX_FRAME / 4 || report.removed >= 128 {
                    break;
                }
                last = Some((time, id));
                if retry_of == Some(id) || index.predecessors.contains_key(&id) {
                    continue;
                }
                let run = ledger
                    .run_header(id)?
                    .ok_or_else(|| Error::Corrupt("missing terminal run".into()))?;
                if !run.state.terminal()
                    || recovery.as_ref().is_some_and(|r| {
                        run.submitted_seq <= r.checkpoint_seq || run.recovery == Some(r.id)
                    })
                {
                    continue;
                }
                let Some(ended) = run.terminal_ms else {
                    changes.run(&run).terminal_ms = Some(now);
                    bytes += base.get(&super::ledger::run_key(id)).unwrap().len() + 256;
                    continue;
                };
                if ended > report.horizon_ms {
                    continue;
                }
                if held.as_ref().is_none_or(|held| held.contains(&id)) {
                    // the next operation tries the release again
                    self.runtime().ended_holds.store(true, Ordering::Release);
                    continue;
                }
                if let Some(keys) = ledger.terminal_keys(&run)? {
                    for key in keys {
                        bytes += key.len() + 16;
                        t.control_delete(&key)?;
                    }
                    report.removed += 1;
                }
            }
            if last.is_some() {
                index.collection_after = last;
            }
        }
        if report.removed != 0 || !changes.is_empty() {
            changes.apply(&mut t)?;
            t.commit()?;
            self.release_holds_of(&ended_runs);
        }
        Ok(report)
    }
}
