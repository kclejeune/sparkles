//! C26 application outbox. Its active index and authoritative delivery records share
//! the publication's control frame. Dispatch performs no I/O under the writer.

use super::ledger::{self, Attempt, Ledger, Run, now_ms};
use super::ops::{Begun, jobs_disabled};
use super::{Caller, Destination, Jobs, Settings, managed};
use crate::managed::ManagedErrorKind;
use crate::store::WriteTxn;
use crate::{Error, Result};
use oxrdf::NamedNode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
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
    /// A graph grant alone cannot establish access to the evidence that
    /// supports every row contributing to a projection count.
    pub fn allows_event(&self, event: &DeliveryEvent) -> bool {
        if event.requires_unrestricted_read {
            matches!(self, Self::All)
        } else {
            self.allows(&event.graphs)
        }
    }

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
    /// More than one claim may have transmitted this event.
    #[serde(default)]
    pub possible_duplicate: bool,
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
    pub payload: Box<RawValue>,
    pub destination: Destination,
    pub graphs: Vec<String>,
    requires_unrestricted_read: bool,
    pub submitter: NamedNode,
    pub sender: NamedNode,
    pub expires_at: std::time::Instant,
}

#[derive(Clone, Copy, Debug)]
pub enum DeliveryOutcome {
    Delivered,
    Retry {
        after_ms: Option<u64>,
    },
    /// The transport confirms nothing was sent. Release the lease without
    /// spending an attempt from the retry budget.
    Release,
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
    // Old delivery headers may have collapsed a scoped credential into its owner.
    #[serde(default)]
    authority_recorded: bool,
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
    value: Box<RawValue>,
}

impl Payload {
    fn check_digest(&self, delivery: &Delivery) -> Result<()> {
        if digest_hex(self.value.get().as_bytes()) != delivery.payload_digest {
            return Err(Error::Corrupt(
                "delivery payload digest does not match".into(),
            ));
        }
        Ok(())
    }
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
    fn needs_payload(&self) -> bool {
        !matches!(
            self.view.state,
            DeliveryState::Delivered | DeliveryState::Discarded
        )
    }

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
            DeliveryOutcome::Release => {
                self.cycle_attempts -= 1;
                self.view.next_eligible_ms = now;
                DeliveryState::Pending
            }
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
        self.authority_recorded
            && settings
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
        || (record.lease.is_some() && record.cycle_attempts == 0)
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

/// Refuse a payload that a claim of its delivery could not read, by its shape or its
/// digest. One without a delivery is checked by its shape.
pub(super) fn validate_payload(base: &ControlState, key_bytes: &[u8], value: &[u8]) -> Result<()> {
    let id = ledger::uuid_at_end(key_bytes, PAYLOAD_PREFIX)?;
    let payload: Payload = ledger::decode(key_bytes, value)?;
    match get(base, id)? {
        Some(record) => payload.check_digest(&record.view),
        None => Ok(()),
    }
}

pub(super) fn validate_records(base: &ControlState) -> Result<()> {
    validate_records_with(base, &mut |_| Ok(()))
}

/// [`validate_records`], stopped by the first error of `step`, which runs for each record
/// with its bytes.
pub(super) fn validate_records_with(
    base: &ControlState,
    step: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<()> {
    for (k, v) in base.prefix(DELIVERY_PREFIX) {
        step(v.len())?;
        let record = read(k, v)?;
        let payload = key(PAYLOAD_PREFIX, record.view.id);
        let payload_valid = match base.get(&payload) {
            Some(bytes) => bytes.first() == Some(&ledger::RECORD_VERSION),
            None => !record.needs_payload(),
        };
        if !payload_valid
            || record.active() != base.get(&key(ACTIVE_PREFIX, record.view.id)).is_some()
        {
            return Err(Error::Corrupt(
                "delivery record has a missing or unsupported payload or index".into(),
            ));
        }
    }
    for record in active(base) {
        record?;
        step(0)?;
    }
    Ok(())
}

fn put(t: &mut WriteTxn<'_>, r: &Record, was_active: bool) -> Result<()> {
    t.control_put(&key(DELIVERY_PREFIX, r.view.id), ledger::encode(r))?;
    if !r.needs_payload() {
        t.control_delete(&key(PAYLOAD_PREFIX, r.view.id))?;
    }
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
        let id = delivery_id(run, operation, ordinal);
        let payload_digest = digest_hex(&payload);
        let payload = String::from_utf8(payload).expect("JSON is UTF-8");
        t.control_put(
            &key(PAYLOAD_PREFIX, id),
            ledger::encode(&Payload {
                value: RawValue::from_string(payload).expect("canonical payload is JSON"),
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
                    payload_digest,
                    state: DeliveryState::Pending,
                    attempts: 0,
                    possible_duplicate: false,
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
                authority_recorded: true,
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

fn delivery_ready(record: &Record, recovery: Option<&ledger::Recovery>, now: i64) -> bool {
    record.held_by(recovery).is_none()
        && matches!(
            record.view.state,
            DeliveryState::Pending | DeliveryState::RetryWait
        )
        && record.view.next_eligible_ms <= now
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
            .take(limit.clamp(1, 256))
            .map(|(k, v)| Ok(read(k, v)?.view))
            .collect()
    }

    /// Whether the outbox has active entries, including held stream heads.
    pub fn has_active_deliveries(&self) -> Result<bool> {
        Ok(self.published()?.prefix(ACTIVE_PREFIX).next().is_some())
    }

    /// Claim the oldest eligible delivery. A send must begin before the lease
    /// expires, and a process restart invalidates its token.
    pub fn claim_delivery(&self, worker: &Caller) -> Result<Option<DeliveryClaim>> {
        self.claim_delivery_with_fence(worker, || true)
    }

    /// Check for shutdown under the writer, immediately before granting a lease.
    pub fn claim_delivery_with_fence(
        &self,
        worker: &Caller,
        running: impl Fn() -> bool,
    ) -> Result<Option<DeliveryClaim>> {
        self.claim_delivery_inner(worker, now_ms(), running)
    }

    #[cfg(test)]
    pub(super) fn claim_delivery_at(
        &self,
        worker: &Caller,
        now: i64,
    ) -> Result<Option<DeliveryClaim>> {
        self.claim_delivery_inner(worker, now, || true)
    }

    fn claim_delivery_inner(
        &self,
        worker: &Caller,
        now: i64,
        running: impl Fn() -> bool,
    ) -> Result<Option<DeliveryClaim>> {
        admin(worker)?;
        if worker.principal.as_str().len() > 512 {
            return Err(Error::invalid("a delivery principal IRI exceeds 512 bytes"));
        }
        if !self.has_active_deliveries()? {
            return Ok(None);
        }
        if !self.ensure_background_epoch()? {
            return Ok(None);
        }
        let Begun {
            mut t,
            settings,
            base,
        } = match self.begin(Uuid::new_v4(), None, None) {
            Err(error) if jobs_disabled(&error) => return Ok(None),
            begun => begun?,
        };
        let mut ledger = Ledger::new(&base);
        self.refuse_while_recovering(&mut ledger, "a delivery claim")?;
        let recovery = ledger.recovery()?;
        let rt = self.runtime();
        let mut streams = BTreeMap::<_, Record>::new();
        let mut candidate: Option<Record> = None;
        let mut interrupted = Vec::new();
        let mut changed = 0;
        let consider = |t: &mut WriteTxn<'_>,
                        mut record: Record,
                        candidate: &mut Option<Record>,
                        changed: &mut usize|
         -> Result<()> {
            if !delivery_ready(&record, recovery.as_ref(), now)
                || candidate
                    .as_ref()
                    .is_some_and(|old| old.order() < record.order())
            {
                return Ok(());
            }
            let destination_current = record.destination_current(&settings);
            if destination_current && record.horizon_ms > now {
                *candidate = Some(record);
            } else if *changed < MAX_EVENTS {
                let outcome = if destination_current {
                    DeliveryOutcome::PermanentFailure
                } else {
                    DeliveryOutcome::Pause
                };
                record.finish(now, outcome);
                put(t, &record, true)?;
                *changed += 1;
            }
            Ok(())
        };
        for record in active(&base) {
            let mut record = record?;
            // Recover expired leases in the same bounded frame as a new claim.
            if changed < MAX_EVENTS
                && let Some(lease) = &record.lease
                && (lease.epoch != rt.epoch()
                    || rt.lease_expired(record.view.id, record.view.attempts))
            {
                record.finish(now, DeliveryOutcome::Retry { after_ms: None });
                put(&mut t, &record, true)?;
                interrupted.push((record.view.id, record.view.attempts));
                changed += 1;
            }
            if let Some(stream) = &record.view.stream {
                let key = (record.view.destination.clone(), stream.clone());
                match streams.entry(key) {
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        slot.insert(record);
                    }
                    std::collections::btree_map::Entry::Occupied(mut slot) => {
                        if record.order() < slot.get().order() {
                            slot.insert(record);
                        }
                    }
                }
            } else {
                consider(&mut t, record, &mut candidate, &mut changed)?;
            }
        }
        for record in streams.into_values() {
            consider(&mut t, record, &mut candidate, &mut changed)?;
        }
        let Some(mut record) = candidate else {
            if changed != 0 {
                t.commit()?;
                for (id, attempts) in interrupted {
                    rt.revoke_through(id, attempts);
                }
            }
            return Ok(None);
        };
        let (token, verifier) = new_token();
        let id = record.view.id;
        record.view.attempts += 1;
        record.view.possible_duplicate |= record.view.attempts > 1;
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
        if !running() {
            return Ok(None);
        }
        t.commit()?;
        grant.keep();
        for (id, attempts) in interrupted {
            rt.revoke_through(id, attempts);
        }
        Ok(Some(DeliveryClaim { id, token }))
    }

    fn delivery_lease(
        &self,
        base: &ControlState,
        claim: &DeliveryClaim,
        worker: &Caller,
        accept_expired: bool,
    ) -> Result<Record> {
        let r = get(base, claim.id)?.ok_or_else(lease_lost)?;
        let rt = self.runtime();
        if r.view.state != DeliveryState::Leased
            || !r.lease.as_ref().is_some_and(|lease| {
                lease.worker == worker.principal
                    && lease.epoch == rt.epoch()
                    && token_matches(&claim.token, &lease.verifier)
                    && (accept_expired || !rt.lease_expired(r.view.id, r.view.attempts))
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
        let mut r = self.delivery_lease(&base, claim, worker, false)?;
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
        let def = &settings.definitions[&r.definition];
        let graphs = def.graphs.clone();
        // The revision checked above binds the kind. A later change of
        // evidence roles must not make an old transition less restricted.
        let requires_unrestricted_read = if def.kind == super::KIND_ANALYSIS {
            let m = super::analysis::manifest(&base, r.view.run)?;
            let evidence = crate::evidence::settings(&self.ds)?;
            evidence.revision != m.registry_revision
                || graphs
                    .iter()
                    .any(|g| evidence.settings.projections.contains(g))
        } else {
            false
        };
        let payload_key = key(PAYLOAD_PREFIX, r.view.id);
        let payload: Payload = ledger::decode(
            &payload_key,
            base.get(&payload_key)
                .ok_or_else(|| Error::Corrupt("delivery payload is missing".into()))?,
        )?;
        payload.check_digest(&r.view)?;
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
            requires_unrestricted_read,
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
        // If recording an acknowledgement or a clean pre-send release waited
        // on the writer, the exact unsuperseded lease can still be settled safely.
        let accept_expired = matches!(
            outcome,
            DeliveryOutcome::Delivered | DeliveryOutcome::Release
        );
        let mut r = self.delivery_lease(&base, claim, worker, accept_expired)?;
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

/// Delivery ids are deterministic and the publication has at most MAX_EVENTS
/// slots. Dead letters without a stream have no active index but still pin a run.
pub(super) fn resolved_keys(
    base: &ControlState,
    run: &Run,
    publication: Uuid,
) -> Result<Option<Vec<Vec<u8>>>> {
    let mut keys = Vec::new();
    for ordinal in 0..MAX_EVENTS {
        let id = delivery_id(run, publication, ordinal);
        let Some(record) = get(base, id)? else {
            continue;
        };
        if record.view.run != run.id || record.ordinal != ordinal {
            return Err(Error::Corrupt(
                "a delivery names a different publication".into(),
            ));
        }
        if record.needs_payload() {
            return Ok(None);
        }
        keys.push(key(DELIVERY_PREFIX, id));
        keys.push(key(PAYLOAD_PREFIX, id));
        keys.push(key(ACTIVE_PREFIX, id));
    }
    Ok(Some(keys))
}

/// The outbox of a clone that copies the job records (spec C26 §7.3). An unresolved
/// delivery waits paused for an administrator, without its lease, and counts as a
/// possible duplicate: the source may have sent it, and the clone sends it under
/// another id. Resolved ones stay as evidence.
pub(super) fn copy_records(c: &mut super::copy::Rewrite<'_>) -> Result<()> {
    let base = c.state();
    for (old_key, value) in base.prefix(DELIVERY_PREFIX) {
        c.check()?;
        let mut r = read(old_key, value)?;
        let run = c.source_run(old_key, r.view.run)?;
        if super::copy::skipped(&run) {
            continue;
        }
        let publication = run
            .publication
            .ok_or_else(|| ledger::corrupt(old_key, "its run has no publication"))?;
        let old = r.view.id;
        r.view.run = c.run_id(run.id);
        r.view.id = delivery_id_in(
            c.clone_id(),
            c.clone_id(),
            c.publication_id(publication),
            r.ordinal,
        );
        r.view.commit = 0;
        r.recovery = None;
        r.released_by = None;
        if r.needs_payload() {
            r.view.possible_duplicate = true;
            if r.view.state != DeliveryState::DeadLetter {
                r.finish(now_ms(), DeliveryOutcome::Pause);
                r.recovery = Some(c.recovery());
            }
            let payload = base
                .get(&key(PAYLOAD_PREFIX, old))
                .ok_or_else(|| ledger::corrupt(old_key, "its payload is missing"))?;
            c.put(key(PAYLOAD_PREFIX, r.view.id), payload.clone())?;
        }
        if r.active() {
            c.put(
                key(ACTIVE_PREFIX, r.view.id),
                std::sync::Arc::from([ledger::RECORD_VERSION]),
            )?;
        }
        c.put(key(DELIVERY_PREFIX, r.view.id), ledger::encode(&r))?;
        c.copied.deliveries += 1;
    }
    Ok(())
}

fn delivery_id(run: &Run, operation: Uuid, ordinal: usize) -> Uuid {
    delivery_id_in(run.dataset_id, run.branch_id, operation, ordinal)
}

fn delivery_id_in(dataset: Uuid, branch: Uuid, operation: Uuid, ordinal: usize) -> Uuid {
    operation_id(
        dataset,
        branch,
        "delivery",
        "",
        "",
        &operation.to_string(),
        &ordinal.to_string(),
    )
}
