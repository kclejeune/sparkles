//! The job records of a clone that copies them (spec C26 §7.3).
//!
//! The clone's ledger is rewritten from the source's control state at the clone's
//! snapshot and written complete with the clone, so the clone never holds a record that
//! names a run, an attempt, a lease or a publication of its source as its own. Every
//! run, attempt, publication and delivery gets a new id, derived from the clone's random
//! dataset id and the old one, so references between records are rewritten one record at
//! a time. Work that had not ended is paused under a recovery that awaits a decision,
//! as the work of a restored backup is, and waits for [`Jobs::resume`](super::Jobs::resume).
//!
//! The record shapes are those of any ledger, so the clone needs no newer reader than
//! its source. A record this build does not know refuses the clone.

use super::ledger::{
    self, Attempt, AttemptState, Epoch, Ledger, Operation, PublicationRecord, Recovery,
    RecoveryPhase, Run, RunInput, State, now_ms,
};
use super::ops::Submission;
use crate::store::{ClonedJobs, ControlCapture, ControlCopy};
use crate::{Error, Result};
use sparkles_core::control::{ControlState, ORIGIN_KEY};
use sparkles_core::jobs::{OPERATION_RETRY, OPERATION_SUBMIT, new_token, operation_id};
use std::sync::Arc;
use uuid::Uuid;

const RUN_PREFIX: &[u8] = b"jobs/run/";

/// The families of records and indexes a copy reads. Any other key belongs to a newer
/// release, whose records this build must not drop without saying so.
const FAMILIES: [&[u8]; 12] = [
    RUN_PREFIX,
    b"jobs/input/",
    b"jobs/attempt/",
    b"jobs/run-attempt/",
    b"jobs/publication/",
    b"jobs/operation/",
    b"jobs/state/",
    b"jobs/delivery/",
    b"jobs/delivery-payload/",
    b"jobs/delivery-active/",
    b"jobs/schedule/",
    b"jobs/analysis/",
];

/// The records between two checks of the clone's cancellation and deadline.
const CHECK_EVERY: usize = 256;

/// The rewrite a clone runs over its source's captured control state.
pub(crate) fn copier() -> ControlCopy {
    Arc::new(copy)
}

/// Whether a clone leaves `run` out: a maintained analysis is private to the principal
/// that defined it and bound to retained commits of the source, which the clone does not
/// hold.
pub(super) fn skipped(run: &Run) -> bool {
    run.kind == super::KIND_ANALYSIS
}

/// The rewrite in progress.
pub(super) struct Rewrite<'a> {
    capture: &'a ControlCapture<'a>,
    recovery: Uuid,
    entries: Vec<(Box<[u8]>, Arc<[u8]>)>,
    steps: usize,
    pub(super) copied: ClonedJobs,
}

impl<'a> Rewrite<'a> {
    pub(super) fn state(&self) -> &'a ControlState {
        self.capture.state
    }

    pub(super) fn clone_id(&self) -> Uuid {
        self.capture.clone
    }

    /// The recovery the clone's paused work waits under.
    pub(super) fn recovery(&self) -> Uuid {
        self.recovery
    }

    pub(super) fn put(&mut self, key: Vec<u8>, value: Arc<[u8]>) {
        self.entries.push((key.into(), value));
    }

    /// Count one record, and stop a cancelled clone.
    pub(super) fn check(&mut self) -> Result<()> {
        self.steps += 1;
        if self.steps.is_multiple_of(CHECK_EVERY) {
            (self.capture.check)()?;
        }
        Ok(())
    }

    /// The clone's id for the source's `old` of the given kind.
    fn fresh(&self, kind: &str, old: Uuid) -> Uuid {
        operation_id(
            self.capture.clone,
            self.capture.source,
            "clone",
            kind,
            "",
            "",
            &old.to_string(),
        )
    }

    pub(super) fn run_id(&self, old: Uuid) -> Uuid {
        self.fresh("run", old)
    }

    pub(super) fn publication_id(&self, old: Uuid) -> Uuid {
        self.fresh("publication", old)
    }

    fn attempt_id(&self, old: Uuid) -> Uuid {
        self.fresh("attempt", old)
    }

    /// The header of the source's run `id`, which the record under `key` names.
    pub(super) fn source_run(&self, key: &[u8], id: Uuid) -> Result<Run> {
        Ledger::new(self.state())
            .run_header(id)?
            .ok_or_else(|| ledger::corrupt(key, "the run it names is missing"))
    }

    fn run(&mut self, old: &Run) -> Result<()> {
        let id = self.run_id(old.id);
        let clone = self.clone_id();
        let key = ledger::run_key(old.id);
        let state = self.state();
        let input_key = ledger::input_key(old.id);
        let recorded = state
            .get(&input_key)
            .ok_or_else(|| ledger::corrupt(&input_key, "the run's input record is missing"))?;
        let mut input: RunInput = ledger::decode(&input_key, recorded)?;
        // The clone's root commit is the captured one, so a pin of it stays a pin. Any
        // other names a commit the clone does not hold, and keeps the source's branch id,
        // under which nothing in the clone resolves it.
        let mut repinned = false;
        for pin in &mut input.inputs {
            if pin.branch_id == self.capture.source && pin.seq == self.capture.commit {
                pin.branch_id = clone;
                pin.seq = 0;
                repinned = true;
            }
        }
        let recorded = if repinned {
            ledger::encode(&input)
        } else {
            recorded.clone()
        };
        self.put(ledger::input_key(id), recorded);

        let retry_of = old.retry_of.map(|r| self.run_id(r));
        let operation = self.operation(old, id, input, repinned, retry_of)?;
        self.attempts(old, id)?;
        if let Some(publication) = old.publication {
            self.publication(old, id, publication)?;
        }

        let mut run = old.clone();
        run.id = id;
        run.dataset_id = clone;
        run.branch_id = clone;
        run.submitted_commit = 0;
        run.current_attempt = old.current_attempt.map(|a| self.attempt_id(a));
        run.publication = old.publication.map(|p| self.publication_id(p));
        run.retry_of = retry_of;
        run.operation = operation;
        run.recovery = None;
        if !old.state.terminal() {
            run.state = State::Paused;
            run.version = old
                .version
                .checked_add(1)
                .ok_or_else(|| ledger::corrupt(&key, "the version is out of range"))?;
            run.next_eligible_ms = None;
            run.reason = Some(ledger::redacted(&format!(
                "paused by the clone that copied run {} of dataset {}",
                old.id, self.capture.source
            )));
            run.recovery = Some(self.recovery);
            self.copied.paused += 1;
        }
        self.put(
            ledger::state_key(run.state, id),
            ledger::INDEX_VALUE.as_slice().into(),
        );
        self.put(ledger::run_key(id), ledger::encode_version(&run, 2));
        self.copied.runs += 1;
        Ok(())
    }

    /// Copy the submission operation of `old` for the clone's run `id`, so that a
    /// repeated idempotency key still finds its run. Returns the operation's new id.
    fn operation(
        &mut self,
        old: &Run,
        id: Uuid,
        input: RunInput,
        repinned: bool,
        retry_of: Option<Uuid>,
    ) -> Result<Uuid> {
        let key = ledger::operation_key(old.operation);
        let recorded = self
            .state()
            .get(&key)
            .ok_or_else(|| ledger::corrupt(&key, "the run's submission operation is missing"))?;
        let mut op: Operation = ledger::decode(&key, recorded)?;
        if op.run != old.id {
            return Err(ledger::corrupt(&key, "the operation names another run"));
        }
        op.run = id;
        // the digest covers the pins and the retried run
        if repinned || retry_of.is_some() {
            op.request_digest = Submission {
                definition: op.definition.clone(),
                payload: serde_json::from_str(&input.payload)
                    .map_err(|e| ledger::corrupt(&key, &format!("the run's payload: {e}")))?,
                idempotency_key: op.idempotency_key.clone(),
                checkpoint: input.checkpoint,
                inputs: input.inputs,
                message: None,
                retry_of,
            }
            .digest();
        }
        // The id of an occurrence covers the recurring job's revision, which the clone
        // renews, so no later occurrence of the clone can meet this one.
        let new = if matches!(
            op.operation_kind.as_str(),
            OPERATION_SUBMIT | OPERATION_RETRY
        ) {
            operation_id(
                self.clone_id(),
                self.clone_id(),
                &op.operation_kind,
                op.principal.as_str(),
                &op.definition,
                &op.revision,
                &op.idempotency_key,
            )
        } else {
            self.fresh("operation", old.operation)
        };
        self.put(ledger::operation_key(new), ledger::encode(&op));
        Ok(new)
    }

    /// Copy the attempts of `old` for the clone's run `id`. None of them stays a lease:
    /// each gets the verifier of a token nobody was given, and an active one is
    /// interrupted.
    fn attempts(&mut self, old: &Run, id: Uuid) -> Result<()> {
        let state = self.state();
        let prefix = ledger::run_attempts_prefix(old.id);
        let mut current = old.current_attempt.is_none();
        for (index, value) in state.prefix(&prefix) {
            self.check()?;
            let attempt = ledger::indexed(index, value, &prefix)?;
            let mut a: Attempt = Ledger::new(state)
                .attempt(attempt)?
                .filter(|a| a.run == old.id)
                .ok_or_else(|| ledger::corrupt(index, "the run's attempt is missing"))?;
            current |= old.current_attempt == Some(attempt);
            a.id = self.attempt_id(attempt);
            a.run = id;
            a.epoch = self.fresh("epoch", a.epoch);
            a.verifier = new_token().1;
            if a.state == AttemptState::Active {
                a.state = AttemptState::Interrupted;
                a.diagnostic = Some("interrupted by the clone that copied its run".into());
            }
            self.put(
                ledger::run_attempt_key(id, a.id),
                ledger::INDEX_VALUE.as_slice().into(),
            );
            self.put(ledger::attempt_key(a.id), ledger::encode(&a));
        }
        if !current {
            return Err(ledger::corrupt(
                &ledger::run_key(old.id),
                "the run's current attempt is missing",
            ));
        }
        Ok(())
    }

    fn publication(&mut self, old: &Run, id: Uuid, publication: Uuid) -> Result<()> {
        let mut p: PublicationRecord = Ledger::new(self.state())
            .publication(publication)?
            .filter(|p| p.run == old.id)
            .ok_or_else(|| {
                ledger::corrupt(
                    &ledger::publication_key(publication),
                    "the run's publication is missing",
                )
            })?;
        p.id = self.publication_id(publication);
        p.run = id;
        p.attempt = self.attempt_id(p.attempt);
        // what it published is part of the clone's root commit
        p.commit = 0;
        if old.kind == super::KIND_CLASSIFY {
            // it names the source's commit, which would pass for one of the clone's
            p.checkpoint = None;
        }
        self.put(ledger::publication_key(p.id), ledger::encode(&p));
        Ok(())
    }
}

fn copy(capture: &ControlCapture<'_>) -> Result<(ControlState, ClonedJobs)> {
    let state = capture.state;
    let mut c = Rewrite {
        capture,
        recovery: Uuid::new_v4(),
        entries: Vec::new(),
        steps: 0,
        copied: ClonedJobs::default(),
    };
    for (key, value) in state.prefix(b"") {
        c.check()?;
        if FAMILIES.iter().any(|f| key.starts_with(f)) || **key == *ORIGIN_KEY {
            continue;
        }
        // The source's epoch and its own recovery stay behind. They are read all the
        // same, so a record of another version is refused.
        match &**key {
            ledger::EPOCH_KEY => {
                let _: Epoch = ledger::decode(key, value)?;
            }
            ledger::RECOVERY_KEY => {
                let _: Recovery = ledger::decode(key, value)?;
            }
            _ => {
                return Err(Error::unsupported(format!(
                    "this release cannot copy the control record {}; clone without the job records",
                    String::from_utf8_lossy(key)
                )));
            }
        }
    }
    super::outbox::validate_records(state)?;
    super::schedule::validate_records(state)?;

    for (key, _) in state.prefix(RUN_PREFIX) {
        c.check()?;
        let id = Uuid::try_parse_ascii(&key[RUN_PREFIX.len()..])
            .map_err(|_| ledger::corrupt(key, "the key does not end in a UUID"))?;
        let run = c.source_run(key, id)?;
        if skipped(&run) {
            c.copied.skipped += 1;
        } else {
            c.run(&run)?;
        }
    }
    super::outbox::copy_records(&mut c)?;
    super::schedule::copy_records(&mut c)?;

    // Every copied record was submitted at or before the captured sequence number, which
    // makes it a member of this recovery.
    if !c.entries.is_empty() {
        let now = now_ms();
        let recovery = Recovery {
            id: c.recovery,
            source_dataset: capture.source,
            capture_commit: capture.commit,
            capture_label: Some(ledger::redacted(capture.label)).filter(|l| !l.is_empty()),
            capture_ms: now,
            checkpoint_seq: state.seq,
            phase: RecoveryPhase::AwaitingDecision,
            started_ms: now,
            paused: c.copied.paused,
            resumed: 0,
            cancelled: 0,
            adopted_through: None,
            adopted: true,
        };
        c.put(ledger::RECOVERY_KEY.to_vec(), ledger::encode(&recovery));
    }
    (capture.check)()?;
    Ok((ControlState::from_entries(state.seq, c.entries)?, c.copied))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_copy(
        entries: Vec<(&str, &[u8])>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<(ControlState, ClonedJobs)> {
        let entries = entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().into(), v.into()))
            .collect();
        copy(&ControlCapture {
            state: &ControlState::from_entries(7, entries)?,
            source: Uuid::new_v4(),
            commit: 3,
            clone: Uuid::new_v4(),
            label: "copy",
            check,
        })
    }

    #[test]
    fn an_empty_ledger_copies_without_a_recovery() {
        let (state, copied) = run_copy(Vec::new(), &|| Ok(())).unwrap();
        assert!(state.is_empty());
        assert_eq!((state.seq, state.follows), (7, 0));
        assert_eq!(copied, ClonedJobs::default());
    }

    #[test]
    fn records_of_a_newer_release_refuse_the_copy() {
        let unknown = run_copy(vec![("jobs/lock/x", &[1][..])], &|| Ok(()));
        assert_eq!(unknown.unwrap_err().code(), "unsupported");
        // a known family in a version this build does not read
        let key = format!("jobs/run/{}", Uuid::new_v4());
        assert!(run_copy(vec![(&key, &[9, b'{', b'}'][..])], &|| Ok(())).is_err());
        assert!(run_copy(vec![("jobs/epoch", &[9][..])], &|| Ok(())).is_err());
    }

    #[test]
    fn a_cancelled_copy_stops() {
        let stopped = run_copy(Vec::new(), &|| Err(Error::Cancelled));
        assert!(matches!(stopped, Err(Error::Cancelled)));
    }
}
