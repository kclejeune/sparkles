//! Recurring jobs. A schedule and its cursor are one versioned control record.
//! Moving the cursor and admitting a run use the same transaction.

use super::ledger::{self, Ledger, now_ms};
use super::ops::{Begun, Staging, jobs_disabled};
use super::{Caller, Jobs, Submission, managed};
use crate::managed::ManagedErrorKind;
use crate::{Error, Result};
use chrono::{DateTime, Utc};
use croner::Cron;
use croner::parser::{CronParser, Seconds, Year};
use oxrdf::NamedNode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sparkles_core::jobs::{DELIVERY_READER, canonical_json, operation_id, valid_name};
use uuid::Uuid;

use sparkles_core::jobs::SCHEDULE_RECORD_PREFIX as PREFIX;
const MAX_SCHEDULES: usize = 256;
const MAX_ACTIVE: usize = 32;
const MAX_CRON_COUNT: usize = 4096;
const MAX_PAYLOAD_BYTES: usize = 64 << 10;
const OCCURRENCE: &str = "scheduled";

/// A recurring schedule is either a fixed interval in milliseconds or a UTC cron
/// expression of five fields, with an optional leading seconds field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Schedule {
    Interval { every_ms: u64 },
    Cron { expression: String },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Overlap {
    #[default]
    Skip,
    Allow,
}

fn one() -> usize {
    1
}

/// A recurring invocation of a registered jobs.json definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecurringDefinition {
    pub definition: String,
    #[serde(with = "ledger::iri")]
    pub principal: NamedNode,
    pub schedule: Schedule,
    #[serde(default)]
    pub payload: Value,
    /// Latest missed slots to retain. One coalesces all missed slots by default.
    #[serde(default = "one")]
    pub catch_up: usize,
    #[serde(default)]
    pub overlap: Overlap,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecurringJob {
    pub name: String,
    pub revision: Uuid,
    pub definition: RecurringDefinition,
    pub paused: bool,
    pub next_ms: i64,
    pub skipped: u64,
    /// True when the missed cron slots exceed the counting bound. `skipped` is
    /// then a lower bound.
    pub skipped_is_lower_bound: bool,
    /// The administrator who last changed this schedule, if recorded.
    #[serde(default)]
    pub updated_by: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    job: RecurringJob,
    active: Vec<Uuid>,
    seq: u64,
    last_slot_ms: i64,
}

impl Record {
    fn held_by_restore(&self, recovery: Option<&ledger::Recovery>) -> bool {
        recovery.is_some_and(|r| self.seq <= r.checkpoint_seq)
    }
}

enum Plan {
    Interval(i64),
    Cron(Box<Cron>),
}

impl Plan {
    fn parse(schedule: &Schedule) -> Result<Self> {
        let bad = || {
            Error::invalid(
                "a recurring schedule needs a UTC cron expression or an interval from 1 second to 31 days",
            )
        };
        match schedule {
            Schedule::Interval { every_ms } if (1000..=2_678_400_000).contains(every_ms) => {
                Ok(Self::Interval(*every_ms as i64))
            }
            Schedule::Cron { expression }
                if expression.len() <= 128
                    && matches!(expression.split_whitespace().count(), 5 | 6) =>
            {
                let schedule = CronParser::builder()
                    .seconds(Seconds::Optional)
                    .year(Year::Disallowed)
                    .build()
                    .parse(expression)
                    .map_err(|_| bad())?;
                Ok(Self::Cron(Box::new(schedule)))
            }
            _ => Err(bad()),
        }
    }

    fn next(&self, after: i64) -> Result<i64> {
        match self {
            Self::Interval(ms) => after.checked_add(*ms),
            Self::Cron(cron) => DateTime::<Utc>::from_timestamp_millis(after)
                .and_then(|dt| cron.find_next_occurrence(&dt, false).ok())
                .map(|dt| dt.timestamp_millis()),
        }
        .ok_or_else(|| Error::invalid("the schedule has no future occurrence"))
    }

    /// Return the earliest slot among the latest catch-up slots and the missed
    /// count before it. A cron count is bounded even after a long outage.
    fn due(&self, first: i64, now: i64, keep: usize) -> Result<(i64, u64, bool)> {
        if let Self::Interval(ms) = self {
            let due = (now - first) / ms + 1;
            let skipped = (due - keep as i64).max(0);
            return Ok((first + skipped * ms, skipped as u64, false));
        }
        let Self::Cron(cron) = self else {
            unreachable!()
        };
        let mut dt = DateTime::<Utc>::from_timestamp_millis(now)
            .ok_or_else(|| Error::invalid("the current time is outside the cron range"))?;
        let mut slot = first;
        let mut count = 0;
        for index in 0..MAX_CRON_COUNT {
            let Ok(previous) = cron.find_previous_occurrence(&dt, index == 0) else {
                return Ok((slot, count, false));
            };
            let previous_ms = previous.timestamp_millis();
            if previous_ms < first {
                return Ok((slot, count, false));
            }
            if index < keep {
                slot = previous_ms;
            } else {
                count += 1;
            }
            if previous_ms == first {
                return Ok((slot, count, false));
            }
            dt = previous;
        }
        Ok((slot, count, true))
    }
}

fn key(name: &str) -> Vec<u8> {
    [PREFIX, name.as_bytes()].concat()
}

fn read(k: &[u8], value: &[u8]) -> Result<Record> {
    let r: Record = ledger::decode(k, value)?;
    if !valid_name(&r.job.name)
        || key(&r.job.name) != k
        || r.active.len() > MAX_ACTIVE
        || !(1..=MAX_ACTIVE).contains(&r.job.definition.catch_up)
        || r.last_slot_ms < 0
        || r.job.next_ms <= r.last_slot_ms
    {
        return Err(Error::Corrupt(
            "recurring job record has an invalid key, cursor or active set".into(),
        ));
    }
    Ok(r)
}

fn records(state: &sparkles_core::control::ControlState) -> impl Iterator<Item = Result<Record>> {
    state.prefix(PREFIX).map(|(k, v)| read(k, v))
}

pub(super) fn validate_records(base: &sparkles_core::control::ControlState) -> Result<()> {
    validate_records_with(base, &mut |_| Ok(()))
}

/// [`validate_records`], stopped by the first error of `step`, which runs for each record
/// with its bytes.
pub(super) fn validate_records_with(
    base: &sparkles_core::control::ControlState,
    step: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<()> {
    for (k, v) in base.prefix(PREFIX) {
        step(v.len())?;
        let record = read(k, v);
        Plan::parse(&record?.job.definition.schedule)
            .map_err(|e| Error::Corrupt(format!("invalid stored recurring schedule: {e}")))?;
    }
    Ok(())
}

/// The recurring jobs of a clone that copies the job records (spec C26 §7.3): each waits
/// paused under a revision of its own, so its occurrences never share an operation with
/// the source's.
pub(super) fn copy_records(c: &mut super::copy::Rewrite<'_>) -> Result<()> {
    for (k, v) in c.state().prefix(PREFIX) {
        c.check()?;
        let mut r = read(k, v)?;
        r.job.paused = true;
        r.job.revision = Uuid::new_v4();
        for run in &mut r.active {
            *run = c.run_id(*run);
        }
        c.put(k.to_vec(), ledger::encode(&r))?;
        c.copied.schedules += 1;
    }
    Ok(())
}

fn admin(caller: &Caller) -> Result<()> {
    if !caller.admin {
        return Err(Error::NotPermitted(
            "recurring jobs require dataset admin".into(),
        ));
    }
    Ok(())
}

fn missing(name: &str) -> Error {
    Error::NotFound(format!("no recurring job {name:?}"))
}

impl Jobs {
    pub fn recurring(&self, caller: &Caller) -> Result<Vec<RecurringJob>> {
        admin(caller)?;
        let base = self.published()?;
        let recovery = Ledger::new(&base).recovery()?;
        records(&base)
            .map(|r| {
                let mut r = r?;
                r.job.paused |= base.origin()?.is_some() || r.held_by_restore(recovery.as_ref());
                Ok(r.job)
            })
            .collect()
    }

    pub fn put_recurring(
        &self,
        name: &str,
        definition: &RecurringDefinition,
        caller: &Caller,
    ) -> Result<RecurringJob> {
        admin(caller)?;
        if !valid_name(name)
            || !(1..=MAX_ACTIVE).contains(&definition.catch_up)
            || definition.principal.as_str().len() > 512
            || caller.principal.as_str().len() > 512
        {
            return Err(Error::invalid(
                "invalid recurring name, principal or catch-up bound",
            ));
        }
        let plan = Plan::parse(&definition.schedule)?;
        let payload = canonical_json(&definition.payload);
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::invalid("a recurring job payload exceeds 64 KiB"));
        }
        self.ensure_epoch()?;
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, None)?;
        let mut ledger = Ledger::new(&base);
        self.refuse_while_recovering(&mut ledger, "a recurring job change")?;
        let def = settings
            .definitions
            .get(&definition.definition)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "no registered definition {:?}",
                    definition.definition
                ))
            })?;
        if def.kind == super::KIND_ANALYSIS {
            return Err(Error::invalid(
                "an analysis uses its own pinned refresh policy",
            ));
        }
        if crate::jobs::reserved_kind(&def.kind) {
            return Err(Error::invalid(format!(
                "runs of kind {} are submitted only by the server's own routes, not by a schedule",
                def.kind
            )));
        }
        if payload.len() as u64 > def.max_input_bytes
            || (!def.submitters.is_empty()
                && !def
                    .submitters
                    .iter()
                    .any(|p| p == definition.principal.as_str()))
        {
            return Err(Error::invalid(
                "the recurring invocation exceeds the definition's payload or principal scope",
            ));
        }
        Self::check_kind(def, &definition.payload)?;
        let key = key(name);
        let previous = base.get(&key).map(|v| read(&key, v)).transpose()?;
        if previous.is_none() && base.prefix(PREFIX).take(MAX_SCHEDULES).count() == MAX_SCHEDULES {
            return Err(managed(
                ManagedErrorKind::JobsOverloaded,
                "the recurring job limit was reached",
            ));
        }
        if let Some(previous) = &previous
            && previous.job.definition == *definition
        {
            let mut job = previous.job.clone();
            job.paused |= previous.held_by_restore(ledger.recovery()?.as_ref());
            return Ok(job);
        }
        let stamp = t.control_stamp()?;
        let now = now_ms();
        let baseline = previous.as_ref().map_or(now, |r| r.last_slot_ms.max(now));
        let next_ms = plan.next(baseline)?;
        let mut r = previous.unwrap_or_else(|| Record {
            job: RecurringJob {
                name: name.to_string(),
                revision: Uuid::nil(),
                definition: definition.clone(),
                paused: false,
                next_ms,
                skipped: 0,
                skipped_is_lower_bound: false,
                updated_by: None,
            },
            active: Vec::new(),
            seq: stamp.seq,
            last_slot_ms: baseline,
        });
        r.job.paused |= r.held_by_restore(ledger.recovery()?.as_ref());
        r.job.revision = Uuid::new_v4();
        r.job.definition = definition.clone();
        r.job.updated_by = Some(caller.principal.as_str().to_owned());
        r.job.next_ms = next_ms;
        self.main()?
            .store()
            .require_dataset_reader(DELIVERY_READER)?;
        t.control_put(&key, ledger::encode(&r))?;
        if t.control_bytes()? > settings.max_control_bytes {
            return Err(managed(
                ManagedErrorKind::JobsOverloaded,
                "the recurring job exceeds the ledger admission limit",
            ));
        }
        t.commit()?;
        Ok(r.job)
    }

    pub fn pause_recurring(
        &self,
        name: &str,
        paused: bool,
        caller: &Caller,
    ) -> Result<RecurringJob> {
        admin(caller)?;
        self.ensure_epoch()?;
        let Begun { mut t, base, .. } = self.begin(Uuid::new_v4(), None, None)?;
        self.refuse_while_recovering(&mut Ledger::new(&base), "a recurring job decision")?;
        let key = key(name);
        let value = base.get(&key).ok_or_else(|| missing(name))?;
        let mut r = read(&key, value)?;
        let held = r.held_by_restore(Ledger::new(&base).recovery()?.as_ref());
        if r.job.paused == paused && !held {
            return Ok(r.job);
        }
        if caller.principal.as_str().len() > 512 {
            return Err(Error::invalid(
                "a recurring job actor IRI exceeds 512 bytes",
            ));
        }
        if !paused {
            // Resume from the next future slot, including after explicit restore approval.
            r.job.next_ms =
                Plan::parse(&r.job.definition.schedule)?.next(now_ms().max(r.last_slot_ms))?;
        }
        r.job.paused = paused;
        r.job.updated_by = Some(caller.principal.as_str().to_owned());
        r.seq = t.control_stamp()?.seq;
        t.control_put(&key, ledger::encode(&r))?;
        t.commit()?;
        Ok(r.job)
    }

    pub fn delete_recurring(&self, name: &str, caller: &Caller) -> Result<()> {
        admin(caller)?;
        self.ensure_epoch()?;
        let Begun { mut t, base, .. } = self.begin(Uuid::new_v4(), None, None)?;
        self.refuse_while_recovering(&mut Ledger::new(&base), "a recurring job deletion")?;
        let key = key(name);
        if base.get(&key).is_none() {
            return Err(missing(name));
        }
        t.control_delete(&key)?;
        t.commit()?;
        Ok(())
    }

    /// Admit due occurrences as the current effective principals supplied by the
    /// caller. Resolve grants before taking the dataset writer.
    pub fn schedule_due(
        &self,
        resolve: impl FnMut(&NamedNode) -> Option<Caller>,
    ) -> Result<Vec<Uuid>> {
        self.schedule_due_with_fence(resolve, || true)
    }

    /// Recheck authorization freshness under the writer. The fence may read the
    /// caller's access epoch and shutdown state and must not acquire the writer.
    pub fn schedule_due_with_fence(
        &self,
        resolve: impl FnMut(&NamedNode) -> Option<Caller>,
        current: impl Fn() -> bool,
    ) -> Result<Vec<Uuid>> {
        self.schedule_with(now_ms(), resolve, current)
    }

    #[cfg(test)]
    pub(super) fn schedule_at(
        &self,
        now: i64,
        resolve: impl FnMut(&NamedNode) -> Option<Caller>,
    ) -> Result<Vec<Uuid>> {
        self.schedule_with(now, resolve, || true)
    }

    fn schedule_with(
        &self,
        now: i64,
        mut resolve: impl FnMut(&NamedNode) -> Option<Caller>,
        current: impl Fn() -> bool,
    ) -> Result<Vec<Uuid>> {
        let snapshot = self.published()?;
        if snapshot.prefix(PREFIX).next().is_none() {
            return Ok(Vec::new());
        }
        if !self.ensure_background_epoch()? {
            return Ok(Vec::new());
        }
        self.collect_terminal()?;
        let snapshot = self.published()?;
        let recovery = Ledger::new(&snapshot).recovery()?;
        let mut submitted = Vec::new();
        for (key, value) in snapshot.prefix(PREFIX) {
            if !current() {
                break;
            }
            let item = match read(key, value) {
                Ok(item) => item,
                Err(error) => {
                    tracing::warn!(schedule = %String::from_utf8_lossy(key), %error, "recurring job record could not be read");
                    continue;
                }
            };
            if item.job.paused || item.held_by_restore(recovery.as_ref()) || item.job.next_ms > now
            {
                continue;
            }
            let caller = resolve(&item.job.definition.principal)
                .filter(|c| c.principal == item.job.definition.principal);
            for _ in 0..item.job.definition.catch_up {
                match self.schedule_one(&item.job, now, caller.as_ref(), &current) {
                    Ok(Some(id)) => submitted.push(id),
                    Ok(None) => break,
                    Err(error) if jobs_disabled(&error) => return Ok(submitted),
                    Err(error) => {
                        tracing::warn!(schedule = %item.job.name, %error, "recurring job admission failed");
                        break;
                    }
                }
            }
        }
        Ok(submitted)
    }

    fn schedule_one(
        &self,
        observed: &RecurringJob,
        now: i64,
        caller: Option<&Caller>,
        current: &impl Fn() -> bool,
    ) -> Result<Option<Uuid>> {
        let Begun {
            mut t,
            base,
            settings,
        } = self.begin(Uuid::new_v4(), None, None)?;
        let mut ledger = Ledger::new(&base);
        self.refuse_while_recovering(&mut ledger, "a recurring occurrence")?;
        let key = key(&observed.name);
        let Some(original) = base.get(&key) else {
            return Ok(None);
        };
        let mut r = read(&key, original)?;
        if !current()
            || r.job.revision != observed.revision
            || r.job.paused
            || r.held_by_restore(ledger.recovery()?.as_ref())
            || r.job.next_ms > now
        {
            return Ok(None);
        }
        let d = &r.job.definition;
        let plan = Plan::parse(&d.schedule)?;
        let (slot, missed, lower_bound) = plan.due(r.job.next_ms, now, d.catch_up)?;
        r.job.next_ms = plan.next(slot)?;
        r.last_slot_ms = slot;
        r.job.skipped = r.job.skipped.saturating_add(missed);
        r.job.skipped_is_lower_bound |= lower_bound;
        let mut live = Vec::new();
        for run in &r.active {
            if ledger
                .run_header(*run)?
                .is_some_and(|r| !r.state.terminal())
            {
                live.push(*run);
            }
        }
        r.active = live;
        let allow = match d.overlap {
            Overlap::Skip => r.active.is_empty(),
            Overlap::Allow => r.active.len() < MAX_ACTIVE,
        };
        // a schedule never stages a run of a reserved kind, even one recorded before the refusal
        let authority = caller
            .zip(settings.definitions.get(&d.definition))
            .filter(|(_, def)| !crate::jobs::reserved_kind(&def.kind))
            .filter(|(c, def)| {
                Self::may_submit(def, &d.definition, c).is_ok()
                    && Self::check_kind(def, &d.payload).is_ok()
            });
        let mut result = None;
        if let Some((caller, def)) = authority.filter(|_| allow) {
            let payload = String::from_utf8(canonical_json(&d.payload)).expect("JSON is UTF-8");
            if payload.len() as u64 <= def.max_input_bytes {
                let ds = self.main()?;
                let s = Submission::new(&d.definition, d.payload.clone(), &slot.to_string());
                let revision = def.revision();
                let op = operation_id(
                    ds.dataset_id(),
                    ds.store().branch_id(),
                    OCCURRENCE,
                    caller.principal.as_str(),
                    &r.job.name,
                    &r.job.revision.to_string(),
                    &s.idempotency_key,
                );
                if ledger.operation(op)?.is_some() {
                    return Err(Error::Corrupt(
                        "scheduled operation already exists ahead of its cursor".into(),
                    ));
                }
                let run = Uuid::new_v4();
                let digest = s.digest();
                r.active.push(run);
                t.control_put(&key, ledger::encode(&r))?;
                let stage = self.stage_new_run(
                    &mut t,
                    &settings,
                    &mut ledger,
                    Staging {
                        refresh: None,
                        predecessor: None,
                        timing: None,
                        s: &s,
                        caller,
                        durable_submitter: true,
                        def,
                        payload: &payload,
                        inputs: &[],
                        digest: &digest,
                        revision: &revision,
                        op,
                        run,
                        operation_kind: OCCURRENCE,
                    },
                );
                match stage {
                    Ok(_) => result = Some(run),
                    Err(Error::Managed(error))
                        if error.kind == ManagedErrorKind::JobsOverloaded =>
                    {
                        r.active.pop();
                        drop(t);
                        let Begun {
                            t: retry,
                            base: current,
                            ..
                        } = self.begin(Uuid::new_v4(), None, None)?;
                        if current.get(&key) != Some(original) {
                            return Ok(None);
                        }
                        t = retry;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if result.is_none() {
            r.job.skipped = r.job.skipped.saturating_add(1);
            t.control_put(&key, ledger::encode(&r))?;
        }
        if !current() {
            return Ok(None);
        }
        self.main()?
            .store()
            .failpoint("jobs-before-scheduled-commit");
        t.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cron(expression: &str) -> Result<Plan> {
        Plan::parse(&Schedule::Cron {
            expression: expression.into(),
        })
    }

    fn millis(time: &str) -> i64 {
        DateTime::parse_from_rfc3339(time)
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn utc_cron_finds_leap_day_and_refuses_year_fields() {
        let leap = cron("0 0 29 2 *").unwrap();
        let feb_2024 = millis("2024-02-29T00:00:00Z");
        let feb_2028 = millis("2028-02-29T00:00:00Z");
        assert_eq!(leap.next(feb_2024).unwrap(), feb_2028);
        assert_eq!(
            leap.due(feb_2024, feb_2028, 2).unwrap(),
            (feb_2024, 0, false)
        );
        assert!(cron("0 0 29 2 * 2028").is_err());
        assert!(cron("0 0 0 29 2 * 2028").is_err());
    }

    #[test]
    fn cron_count_reports_a_lower_bound() {
        let plan = cron("* * * * * *").unwrap();
        let first = millis("2024-01-01T00:00:00Z");
        let now = first + MAX_CRON_COUNT as i64 * 1_000;
        assert_eq!(
            plan.due(first, now, 2).unwrap(),
            (now - 1_000, (MAX_CRON_COUNT - 2) as u64, true)
        );
    }
}
