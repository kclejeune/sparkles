//! C26 application outbox. Its active index and authoritative delivery records share
//! the publication's control frame. Dispatch performs no I/O under the writer.

use super::ledger::{self, Attempt, Ledger, Run, now_ms};
use super::ops::Begun;
use super::{Caller, Destination, Jobs, Settings, managed};
use crate::managed::ManagedErrorKind;
use crate::store::WriteTxn;
use crate::{Error, Result};
use oxrdf::NamedNode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sparkles_core::control::ControlState;
use sparkles_core::jobs::{
    backoff_ms, canonical_json, digest_hex, new_token, operation_id, token_matches, valid_name,
};
use std::collections::BTreeMap;
use uuid::Uuid;

use sparkles_core::jobs::DELIVERY_RECORD_PREFIX as DELIVERY_PREFIX;
const PAYLOAD_PREFIX: &[u8] = b"jobs/delivery-payload/";
const ACTIVE_PREFIX: &[u8] = b"jobs/delivery-active/";
const MAX_ACTIVE: usize = 4096;
const MAX_PAYLOAD: usize = 64 << 10;
const MAX_EVENTS: usize = 16;
const MAX_ATTEMPTS: u32 = 8;
const RETRY_HORIZON_MS: i64 = 86_400_000;
const LEASE_MS: u64 = 60_000;

/// Query grants for a publisher or recipient's complete delivery footprint.
#[derive(Clone, Debug)]
pub enum DeliveryReadAccess {
    Denied,
    All,
    Graphs(std::sync::Arc<crate::access::GraphAccess>),
}

impl DeliveryReadAccess {
    pub fn allows(&self, graphs: &[String]) -> bool {
        match self {
            Self::Denied => false,
            Self::All => true,
            Self::Graphs(view) => {
                !view.hides_triples()
                    && graphs.iter().all(|graph| view.read.allows_named_iri(graph))
            }
        }
    }
}

/// A typed application event staged with a publication.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeliveryInput {
    pub destination: String,
    pub event_type: String,
    pub schema_version: u32,
    pub payload: Value,
    /// Events to the same destination and stream are sent in publication order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeliveryState {
    Pending,
    Leased,
    RetryWait,
    Paused,
    Delivered,
    DeadLetter,
    Discarded,
}

/// Redacted delivery status. Inspection never exposes the payload or lease verifier.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delivery {
    pub id: Uuid,
    pub run: Uuid,
    pub destination: String,
    pub event_type: String,
    pub schema_version: u32,
    pub payload_digest: String,
    pub state: DeliveryState,
    pub attempts: u64,
    pub next_eligible_ms: i64,
    pub created_ms: i64,
    pub stream: Option<String>,
    pub commit: u64,
}

#[derive(Clone, Debug)]
pub struct DeliveryClaim {
    pub id: Uuid,
    pub token: String,
}

/// The envelope inputs returned to the trusted transport after rechecking the lease
/// and destination. Sender/recipient access must be rechecked before transmission.
#[derive(Debug)]
pub struct DeliveryEvent {
    pub delivery: Delivery,
    pub payload: Value,
    pub destination: Destination,
    pub graphs: Vec<String>,
    pub submitter: NamedNode,
    pub sender: NamedNode,
    pub expires_at: std::time::Instant,
}

#[derive(Clone, Copy, Debug)]
pub enum DeliveryOutcome {
    Delivered,
    Retry { after_ms: Option<u64> },
    PermanentFailure,
    Pause,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lease {
    epoch: Uuid,
    #[serde(with = "ledger::iri")]
    worker: NamedNode,
    verifier: String,
    expires_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    view: Delivery,
    definition: String,
    revision: String,
    #[serde(with = "ledger::iri")]
    submitter: NamedNode,
    #[serde(with = "ledger::iri")]
    sender: NamedNode,
    destination_revision: String,
    seq: u64,
    ordinal: usize,
    horizon_ms: i64,
    cycle_attempts: u32,
    lease: Option<Lease>,
    recovery: Option<Uuid>,
    released_by: Option<Uuid>,
    decisions: Vec<Decision>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    value: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    time_ms: i64,
    #[serde(with = "ledger::iri")]
    principal: NamedNode,
    discard: bool,
}

fn destination_revision(destination: &Destination) -> String {
    let config = serde_json::to_value(destination).expect("a destination serializes");
    digest_hex(&canonical_json(&config))
}

impl Record {
    fn active(&self) -> bool {
        match self.view.state {
            DeliveryState::Delivered | DeliveryState::Discarded => false,
            DeliveryState::DeadLetter => self.view.stream.is_some(),
            _ => true,
        }
    }

    fn order(&self) -> (u64, usize) {
        (self.seq, self.ordinal)
    }

    fn finish(&mut self, now: i64, outcome: DeliveryOutcome) {
        self.lease = None;
        self.view.state = match outcome {
            DeliveryOutcome::Delivered => DeliveryState::Delivered,
            DeliveryOutcome::PermanentFailure => DeliveryState::DeadLetter,
            DeliveryOutcome::Pause => DeliveryState::Paused,
            DeliveryOutcome::Retry { after_ms } => {
                let delay = backoff_ms(self.cycle_attempts, 300_000).max(after_ms.unwrap_or(0));
                let next = now.saturating_add(i64::try_from(delay).unwrap_or(i64::MAX));
                if self.cycle_attempts >= MAX_ATTEMPTS || next >= self.horizon_ms {
                    DeliveryState::DeadLetter
                } else {
                    self.view.next_eligible_ms = next;
                    DeliveryState::RetryWait
                }
            }
        };
    }

    fn held_by(&self, recovery: Option<&ledger::Recovery>) -> Option<Uuid> {
        recovery
            .filter(|r| self.seq <= r.checkpoint_seq && self.released_by != Some(r.id))
            .map(|r| r.id)
    }

    fn destination_current(&self, settings: &Settings) -> bool {
        settings
            .destinations
            .get(&self.view.destination)
            .is_some_and(|dest| destination_revision(dest) == self.destination_revision)
            && settings.definitions.get(&self.definition).is_some_and(|d| {
                d.enabled
                    && d.revision() == self.revision
                    && (d.workers.is_empty() || d.workers.iter().any(|w| w == self.sender.as_str()))
                    && (d.submitters.is_empty()
                        || d.submitters.iter().any(|w| w == self.submitter.as_str()))
            })
    }
}

fn key(prefix: &[u8], id: Uuid) -> Vec<u8> {
    let mut buffer = Uuid::encode_buffer();
    [prefix, id.hyphenated().encode_lower(&mut buffer).as_bytes()].concat()
}

fn get(base: &ControlState, id: Uuid) -> Result<Option<Record>> {
    let key = key(DELIVERY_PREFIX, id);
    base.get(&key).map(|v| read(&key, v)).transpose()
}

fn read(key_bytes: &[u8], value: &[u8]) -> Result<Record> {
    let record: Record = ledger::decode(key_bytes, value)?;
    if key(DELIVERY_PREFIX, record.view.id) != key_bytes
        || record.lease.is_some() != (record.view.state == DeliveryState::Leased)
        || record.decisions.len() > 8
    {
        return Err(Error::Corrupt(
            "delivery record has an invalid key or state".into(),
        ));
    }
    Ok(record)
}

fn active(base: &ControlState) -> impl Iterator<Item = Result<Record>> {
    base.prefix(ACTIVE_PREFIX).map(|(key_bytes, value)| {
        let id = std::str::from_utf8(&key_bytes[ACTIVE_PREFIX.len()..])
            .ok()
            .and_then(|v| Uuid::parse_str(v).ok())
            .filter(|id| {
                key(ACTIVE_PREFIX, *id) == key_bytes.as_ref()
                    && value.as_ref() == [ledger::RECORD_VERSION]
            })
            .ok_or_else(|| Error::Corrupt("invalid delivery index entry".into()))?;
        get(base, id)?
            .filter(Record::active)
            .ok_or_else(|| Error::Corrupt("delivery index has a missing or inactive record".into()))
    })
}

pub(super) fn validate_records(base: &ControlState) -> Result<()> {
    for (k, v) in base.prefix(DELIVERY_PREFIX) {
        let record = read(k, v)?;
        let payload = key(PAYLOAD_PREFIX, record.view.id);
        if base.get(&payload).and_then(|bytes| bytes.first()) != Some(&ledger::RECORD_VERSION)
            || record.active() != base.get(&key(ACTIVE_PREFIX, record.view.id)).is_some()
        {
            return Err(Error::Corrupt(
                "delivery record has a missing or unsupported payload or index".into(),
            ));
        }
    }
    for record in active(base) {
        record?;
    }
    Ok(())
}

fn put(t: &mut WriteTxn<'_>, r: &Record, was_active: bool) -> Result<()> {
    t.control_put(&key(DELIVERY_PREFIX, r.view.id), ledger::encode(r))?;
    let index = key(ACTIVE_PREFIX, r.view.id);
    match (was_active, r.active()) {
        (false, true) => t.control_put(&index, std::sync::Arc::from([ledger::RECORD_VERSION])),
        (true, false) => t.control_delete(&index),
        _ => Ok(()),
    }
}

fn overload() -> Error {
    managed(
        ManagedErrorKind::JobsOverloaded,
        "the outbox admission limit was reached",
    )
}

pub(super) fn stage(
    t: &mut WriteTxn<'_>,
    base: &ControlState,
    settings: &Settings,
    run: &Run,
    attempt: &Attempt,
    operation: Uuid,
    inputs: &[DeliveryInput],
) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    if inputs.len() > MAX_EVENTS {
        return Err(Error::invalid(
            "at most 16 deliveries may be staged with a publication",
        ));
    }
    if run.principal.as_str().len() > 512 || attempt.worker.as_str().len() > 512 {
        return Err(Error::invalid("a delivery principal IRI exceeds 512 bytes"));
    }
    if base.prefix(ACTIVE_PREFIX).take(MAX_ACTIVE + 1).count() + inputs.len() > MAX_ACTIVE {
        return Err(overload());
    }
    let stamp = t.control_stamp()?;
    let now = now_ms();
    for (ordinal, input) in inputs.iter().enumerate() {
        let destination = settings
            .destinations
            .get(&input.destination)
            .filter(|d| d.definitions.contains(&run.definition))
            .ok_or_else(|| {
                Error::NotPermitted("the definition may not publish to this destination".into())
            })?;
        if !valid_name(&input.event_type)
            || input.schema_version == 0
            || input.stream.as_ref().is_some_and(|s| !valid_name(s))
        {
            return Err(Error::invalid(
                "invalid delivery event type, schema version or stream",
            ));
        }
        let payload = canonical_json(&input.payload);
        if payload.len() > MAX_PAYLOAD {
            return Err(Error::invalid("a delivery payload exceeds 64 KiB"));
        }
        let id = operation_id(
            run.dataset_id,
            run.branch_id,
            "delivery",
            "",
            "",
            &operation.to_string(),
            &ordinal.to_string(),
        );
        t.control_put(
            &key(PAYLOAD_PREFIX, id),
            ledger::encode(&Payload {
                value: input.payload.clone(),
            }),
        )?;
        put(
            t,
            &Record {
                view: Delivery {
                    id,
                    run: run.id,
                    destination: input.destination.clone(),
                    event_type: input.event_type.clone(),
                    schema_version: input.schema_version,
                    payload_digest: digest_hex(&payload),
                    state: DeliveryState::Pending,
                    attempts: 0,
                    next_eligible_ms: now,
                    created_ms: now,
                    stream: input.stream.clone(),
                    commit: stamp.commit.unwrap_or(stamp.head),
                },
                definition: run.definition.clone(),
                revision: run.revision.clone(),
                submitter: run.principal.clone(),
                sender: attempt.worker.clone(),
                destination_revision: destination_revision(destination),
                seq: stamp.seq,
                ordinal,
                horizon_ms: now.saturating_add(RETRY_HORIZON_MS),
                cycle_attempts: 0,
                lease: None,
                recovery: None,
                released_by: None,
                decisions: Vec::new(),
            },
            false,
        )?;
    }
    if t.control_bytes()? > settings.max_control_bytes {
        return Err(overload());
    }
    Ok(())
}

/// Apply retry policy to leases from an earlier process before installing the epoch.
pub(super) fn interrupt_leases(
    t: &mut WriteTxn<'_>,
    base: &ControlState,
    epoch: Uuid,
    now: i64,
) -> Result<bool> {
    let mut interrupted = 0;
    for record in active(base) {
        let mut record = record?;
        if record
            .lease
            .as_ref()
            .is_none_or(|lease| lease.epoch == epoch)
        {
            continue;
        }
        if interrupted == MAX_EVENTS {
            return Ok(true);
        }
        record.finish(now, DeliveryOutcome::Retry { after_ms: None });
        put(t, &record, true)?;
        interrupted += 1;
    }
    Ok(false)
}

/// Pause a bounded batch before the recovery installs its new boot epoch. The recovery
/// ID also adopts entries that were already paused at capture time.
pub(super) fn pause_restored(
    t: &mut WriteTxn<'_>,
    base: &ControlState,
    recovery: Uuid,
) -> Result<bool> {
    let mut paused = 0;
    for record in active(base) {
        let mut record = record?;
        if record.view.state == DeliveryState::DeadLetter || record.recovery == Some(recovery) {
            continue;
        }
        if paused == MAX_EVENTS {
            return Ok(true);
        }
        record.finish(now_ms(), DeliveryOutcome::Pause);
        record.recovery = Some(recovery);
        put(t, &record, true)?;
        paused += 1;
    }
    Ok(false)
}

fn admin(caller: &Caller) -> Result<()> {
    if !caller.admin {
        return Err(Error::NotPermitted(
            "delivery administration requires dataset admin".into(),
        ));
    }
    Ok(())
}

fn lease_lost() -> Error {
    managed(
        ManagedErrorKind::LeaseLost,
        "the delivery lease is no longer current",
    )
}

impl Jobs {
    /// Inspect up to 256 redacted delivery records in UUID order.
    pub fn deliveries(
        &self,
        after: Option<Uuid>,
        limit: usize,
        caller: &Caller,
    ) -> Result<Vec<Delivery>> {
        admin(caller)?;
        let base = self.published()?;
        let after = after.map(|id| key(DELIVERY_PREFIX, id));
        base.prefix(DELIVERY_PREFIX)
            .filter(|(key, _)| after.as_ref().is_none_or(|a| key.as_ref() > a.as_slice()))
            .take(limit.min(256))
            .map(|(k, v)| Ok(read(k, v)?.view))
            .collect()
    }

    /// Claim the oldest eligible delivery. The token must be used before the lease
    /// expires, and a process restart invalidates it.
    pub fn claim_delivery(&self, worker: &Caller) -> Result<Option<DeliveryClaim>> {
        self.claim_delivery_at(worker, now_ms())
    }

    pub(super) fn claim_delivery_at(
        &self,
        worker: &Caller,
        now: i64,
    ) -> Result<Option<DeliveryClaim>> {
        admin(worker)?;
        if worker.principal.as_str().len() > 512 {
            return Err(Error::invalid("a delivery principal IRI exceeds 512 bytes"));
        }
        if self.published()?.prefix(ACTIVE_PREFIX).next().is_none() {
            return Ok(None);
        }
        self.ensure_epoch()?;
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, None)?;
        let mut ledger = Ledger::new(&base);
        self.refuse_while_recovering(&mut ledger, "a delivery claim")?;
        let recovery = ledger.recovery()?;
        let rt = self.runtime();
        let mut streams = BTreeMap::new();
        let mut candidate: Option<Record> = None;
        for record in active(&base) {
            let record = record?;
            if let Some(s) = &record.view.stream {
                let first = streams
                    .entry((record.view.destination.clone(), s.clone()))
                    .or_insert(record.order());
                *first = (*first).min(record.order());
            }
            // An uncertain attempt survives as leased in the ledger. Interrupt it
            // before any new claim, accounting for the attempt in the retry policy.
            if let Some(lease) = &record.lease
                && (lease.epoch != rt.epoch()
                    || rt.lease_expired(record.view.id, record.view.attempts))
            {
                let mut record = record;
                record.finish(now, DeliveryOutcome::Retry { after_ms: None });
                put(&mut t, &record, true)?;
                t.commit()?;
                rt.revoke_through(record.view.id, record.view.attempts);
                return Ok(None);
            }
        }
        for record in active(&base) {
            let record = record?;
            if record.held_by(recovery.as_ref()).is_some()
                || !matches!(
                    record.view.state,
                    DeliveryState::Pending | DeliveryState::RetryWait
                )
                || record.view.next_eligible_ms > now
                || record.view.stream.as_ref().is_some_and(|s| {
                    streams.get(&(record.view.destination.clone(), s.clone()))
                        != Some(&record.order())
                })
            {
                continue;
            }
            if candidate
                .as_ref()
                .is_none_or(|c| record.order() < c.order())
            {
                candidate = Some(record);
            }
        }
        let Some(mut record) = candidate else {
            return Ok(None);
        };
        if !record.destination_current(&settings) {
            record.finish(now, DeliveryOutcome::Pause);
            put(&mut t, &record, true)?;
            t.commit()?;
            return Ok(None);
        }
        if record.horizon_ms <= now {
            record.finish(now, DeliveryOutcome::PermanentFailure);
            put(&mut t, &record, true)?;
            t.commit()?;
            return Ok(None);
        }
        let (token, verifier) = new_token();
        let id = record.view.id;
        record.view.attempts += 1;
        record.cycle_attempts += 1;
        record.view.state = DeliveryState::Leased;
        record.lease = Some(Lease {
            epoch: rt.epoch(),
            worker: worker.principal.clone(),
            verifier,
            expires_ms: now.saturating_add(LEASE_MS as i64),
        });
        let grant = rt.grant(id, record.view.attempts, LEASE_MS);
        put(&mut t, &record, true)?;
        t.commit()?;
        grant.keep();
        Ok(Some(DeliveryClaim { id, token }))
    }

    fn delivery_lease(
        &self,
        base: &ControlState,
        claim: &DeliveryClaim,
        worker: &Caller,
    ) -> Result<Record> {
        let r = get(base, claim.id)?.ok_or_else(lease_lost)?;
        let rt = self.runtime();
        if r.view.state != DeliveryState::Leased
            || !r.lease.as_ref().is_some_and(|lease| {
                lease.worker == worker.principal
                    && lease.epoch == rt.epoch()
                    && token_matches(&claim.token, &lease.verifier)
                    && !rt.lease_expired(r.view.id, r.view.attempts)
            })
        {
            return Err(lease_lost());
        }
        Ok(r)
    }

    /// Recheck a claimed delivery immediately before transmission. Configuration
    /// revocation pauses it without exposing the payload to the transport.
    pub fn delivery_event(
        &self,
        claim: &DeliveryClaim,
        worker: &Caller,
    ) -> Result<Option<DeliveryEvent>> {
        admin(worker)?;
        self.ensure_epoch()?;
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, None)?;
        let mut ledger = Ledger::new(&base);
        self.refuse_while_recovering(&mut ledger, "a delivery send")?;
        let mut r = self.delivery_lease(&base, claim, worker)?;
        if r.held_by(ledger.recovery()?.as_ref()).is_some() {
            return Err(lease_lost());
        }
        if !r.destination_current(&settings) {
            r.finish(now_ms(), DeliveryOutcome::Pause);
            put(&mut t, &r, true)?;
            t.commit()?;
            self.runtime().revoke_through(r.view.id, r.view.attempts);
            return Ok(None);
        }
        let graphs = settings.definitions[&r.definition].graphs.clone();
        let payload_key = key(PAYLOAD_PREFIX, r.view.id);
        let payload: Payload = ledger::decode(
            &payload_key,
            base.get(&payload_key)
                .ok_or_else(|| Error::Corrupt("delivery payload is missing".into()))?,
        )?;
        if digest_hex(&canonical_json(&payload.value)) != r.view.payload_digest {
            return Err(Error::Corrupt(
                "delivery payload digest does not match".into(),
            ));
        }
        let destination = settings.destinations[&r.view.destination].clone();
        let expires_at = self
            .runtime()
            .lease_deadline(r.view.id, r.view.attempts)
            .ok_or_else(lease_lost)?;
        Ok(Some(DeliveryEvent {
            delivery: r.view,
            payload: payload.value,
            destination,
            graphs,
            submitter: r.submitter,
            sender: r.sender,
            expires_at,
        }))
    }

    /// Record the outcome of a send after the transport returns.
    pub fn finish_delivery(
        &self,
        claim: &DeliveryClaim,
        worker: &Caller,
        outcome: DeliveryOutcome,
    ) -> Result<Delivery> {
        admin(worker)?;
        self.ensure_epoch()?;
        let Begun { mut t, base, .. } = self.begin(Uuid::new_v4(), None, None)?;
        let mut r = self.delivery_lease(&base, claim, worker)?;
        r.finish(now_ms(), outcome);
        put(&mut t, &r, true)?;
        t.commit()?;
        self.runtime().revoke_through(r.view.id, r.view.attempts);
        Ok(r.view)
    }

    /// Resume restored work or retry a dead-lettered or paused delivery. The event
    /// identity and its cumulative attempt count are retained. Discard releases an
    /// unresolved stream without sending the event.
    pub fn resolve_delivery(&self, id: Uuid, discard: bool, caller: &Caller) -> Result<Delivery> {
        admin(caller)?;
        self.ensure_epoch()?;
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, None)?;
        let mut ledger = Ledger::new(&base);
        self.refuse_while_recovering(&mut ledger, "a delivery decision")?;
        let mut r = get(&base, id)?.ok_or_else(|| Error::NotFound(format!("no delivery {id}")))?;
        if !matches!(
            r.view.state,
            DeliveryState::Paused | DeliveryState::DeadLetter
        ) {
            return Err(Error::Conflict(
                "the delivery is not paused or dead-lettered".into(),
            ));
        }
        let was_active = r.active();
        if caller.principal.as_str().len() > 512 {
            return Err(Error::invalid("a delivery principal IRI exceeds 512 bytes"));
        }
        if r.decisions.len() == 8 {
            r.decisions.remove(0);
        }
        r.decisions.push(Decision {
            time_ms: now_ms(),
            principal: caller.principal.clone(),
            discard,
        });
        if discard {
            r.view.state = DeliveryState::Discarded;
        } else {
            if !r.destination_current(&settings) {
                return Err(Error::Conflict(
                    "the original delivery authorization is no longer configured".into(),
                ));
            }
            if !was_active && base.prefix(ACTIVE_PREFIX).take(MAX_ACTIVE).count() == MAX_ACTIVE {
                return Err(overload());
            }
            let now = now_ms();
            r.view.state = DeliveryState::Pending;
            r.view.next_eligible_ms = now;
            r.horizon_ms = now.saturating_add(RETRY_HORIZON_MS);
            r.cycle_attempts = 0;
        }
        if let Some(recovery) = r.held_by(ledger.recovery()?.as_ref()) {
            r.released_by = Some(recovery);
        }
        r.recovery = None;
        put(&mut t, &r, was_active)?;
        t.commit()?;
        Ok(r.view)
    }
}
