//! The typed transitions of the ledger: submission, claim, renewal, publication,
//! failure, cancellation, retry, inspection and the boot-epoch recovery.
//!
//! Each transition opens one transaction under the jobs owner's capability, reads its
//! preconditions from the transaction's base snapshot, stages its changes and commits.
//! See C26 §7.1 for why this ordering gives the acceptance cases.

use super::ledger::{
    self, Attempt, AttemptState, Changes, Epoch, Ledger, Operation, PublicationRecord, Recovery,
    RecoveryPhase, Run, RunInput, RunView, State, now_ms,
};
use super::{Caller, Jobs, managed};
use crate::access::{Preparation, Reservation, preparation::Buffer};
use crate::branch::CommitRef;
use crate::guard::WriteOptions;
use crate::id::Id;
use crate::managed::{ManagedErrorKind, OwnerKind};
use crate::store::{ControlOwner, HoldPublication, Snapshot, WriteTxn};
use crate::{Error, Result};
use oxrdf::{GraphName, NamedNode, Quad, Term};
use sparkles_core::control::{ControlState, ORIGIN_KEY};
use sparkles_core::jobs::{
    Definition, MAX_IDEMPOTENCY_KEY_BYTES, MAX_INPUTS, OPERATION_RETRY, OPERATION_SUBMIT, Settings,
    backoff_ms, canonical_json, digest_hex, new_token, operation_id, token_matches,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use uuid::Uuid;

/// The most runs one recovery frame pauses and one recovery request resumes.
const PAUSE_BATCH: usize = 256;

/// The bytes of records after which a recovery frame takes no further run. A run adds
/// at most its record and its attempt's, each at most `MAX_VALUE` with a key of at most
/// `MAX_KEY`, and two index operations, and the frame's last record is the epoch or
/// the recovery, so a frame stays below `MAX_FRAME` whatever the principals' IRIs.
const FRAME_BUDGET: usize = sparkles_core::control::MAX_FRAME / 4;

/// What one run can add to a frame beyond [`FRAME_BUDGET`], with the frame's header and
/// the operation headers. The epoch and recovery records that end a frame have fixed
/// fields and a label of at most `ledger::MAX_DIAGNOSTIC_CHARS` characters, far below
/// the 1 MiB the assertion keeps for them.
const RUN_BOUND: usize =
    2 * (sparkles_core::control::MAX_VALUE + sparkles_core::control::MAX_KEY) + (64 << 10);

const _: () = assert!(
    FRAME_BUDGET + RUN_BOUND + (1 << 20) < sparkles_core::control::MAX_FRAME,
    "a recovery frame must fit its last run and its epoch or recovery record"
);

/// The bytes run `run`'s record and attempt `attempt`'s record take in a frame, with
/// their keys and the run's index operations.
fn staged_bytes(ch: &mut Changes, run: &Run, attempt: Option<&Attempt>) -> usize {
    let mut bytes = ledger::encode(ch.run(run)).len() + 256;
    if let Some(a) = attempt {
        bytes += ledger::encode(ch.attempt(a)).len() + 128;
    }
    bytes
}

/// The recovery of restored work, as [`Jobs::resume`] reports it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryView {
    pub id: Uuid,
    /// The dataset the restored capture was taken of.
    pub source_dataset: Uuid,
    pub capture_commit: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_label: Option<String>,
    pub capture_ms: i64,
    pub phase: RecoveryPhase,
    pub started_ms: i64,
    /// The restored runs that are still paused.
    pub paused: u64,
    pub resumed: u64,
    pub cancelled: u64,
    /// Whether no paused run of the restored set is left, which ends the recovery.
    pub ended: bool,
}

/// What a recovery request did.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryStatus {
    /// The dataset's recovery of restored work, `None` when it has none.
    pub recovery: Option<RecoveryView>,
    /// The runs this request resumed.
    pub resumed: Vec<Uuid>,
}

impl RecoveryStatus {
    fn of(rec: &Recovery, left: u64, resumed: Vec<Uuid>) -> RecoveryStatus {
        RecoveryStatus {
            recovery: Some(RecoveryView {
                id: rec.id,
                source_dataset: rec.source_dataset,
                capture_commit: rec.capture_commit,
                capture_label: rec.capture_label.clone(),
                capture_ms: rec.capture_ms,
                phase: rec.phase,
                started_ms: rec.started_ms,
                paused: left,
                resumed: rec.resumed,
                cancelled: rec.cancelled,
                ended: left == 0,
            }),
            resumed,
        }
    }
}

/// The longest retry delay, one hour.
const MAX_BACKOFF_MS: u64 = 3_600_000;

/// The default and largest page of [`Jobs::list`].
pub const DEFAULT_LIST_LIMIT: usize = 100;
pub const MAX_LIST_LIMIT: usize = 1000;

/// A run to submit (spec C26 §3).
#[derive(Clone, Debug)]
pub struct Submission {
    /// The registered definition's name.
    pub definition: String,
    /// The typed payload the worker receives at its claim. It must hold no secret.
    pub payload: serde_json::Value,
    /// Scoped to the dataset, the branch, the principal and the definition revision.
    pub idempotency_key: String,
    /// The source checkpoint the run starts from, as the worker understands it.
    pub checkpoint: Option<String>,
    /// Commits the run reads, pinned by a source hold until the run is terminal.
    pub inputs: Vec<CommitRef>,
    /// The commit message of the submission.
    pub message: Option<String>,
    /// The terminal run this submission retries, set by [`Jobs::retry`].
    pub retry_of: Option<Uuid>,
}

/// What must still hold for [`Jobs::submit_when`] to admit a new run. A replay of a known
/// idempotency key under the expected definition returns its run without the check of
/// `predecessor`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubmissionFence {
    /// The definition's revision, which also fixes its kind.
    pub revision: Option<String>,
    /// The run that must still be the newest requested run of an analysis.
    pub predecessor: Option<Uuid>,
}

impl Submission {
    pub fn new(definition: &str, payload: serde_json::Value, idempotency_key: &str) -> Submission {
        Submission {
            definition: definition.into(),
            payload,
            idempotency_key: idempotency_key.into(),
            checkpoint: None,
            inputs: Vec::new(),
            message: None,
            retry_of: None,
        }
    }

    /// The durable idempotency scope for submissions and replay (spec C26 §3).
    fn operation(&self, ds: &crate::Dataset, caller: &Caller, revision: &str) -> Uuid {
        operation_id(
            ds.dataset_id(),
            ds.store().branch_id(),
            self.operation_kind(),
            caller.principal.as_str(),
            &self.definition,
            revision,
            &self.idempotency_key,
        )
    }

    fn operation_kind(&self) -> &'static str {
        if self.retry_of.is_some() {
            OPERATION_RETRY
        } else {
            OPERATION_SUBMIT
        }
    }

    /// The input references, sorted and without repeats: the order a caller lists them
    /// in is not part of the request.
    fn normalized_inputs(&self) -> Vec<CommitRef> {
        let mut inputs = self.inputs.clone();
        inputs.sort_unstable();
        inputs.dedup();
        inputs
    }

    /// `sha256:` and the digest of the normalized request: the canonical payload, the
    /// starting checkpoint, the sorted input references and the retried run, each
    /// length-framed and an absent member marked as absent, so that a changed
    /// checkpoint, input set or predecessor under a known key is a conflict and not a
    /// replay (spec C26 §3). JSON whitespace and member order do not change it.
    pub fn digest(&self) -> String {
        let mut bytes = b"sparkles-jobs-submission-v1\0".to_vec();
        frame(&mut bytes, &canonical_json(&self.payload));
        optional(
            &mut bytes,
            self.checkpoint.as_ref().map(|c| c.as_bytes().to_vec()),
        );
        let inputs = self.normalized_inputs();
        bytes.extend_from_slice(&(inputs.len() as u64).to_be_bytes());
        for i in &inputs {
            frame(&mut bytes, format!("{}@{}", i.branch_id, i.seq).as_bytes());
        }
        optional(&mut bytes, self.retry_of.map(|r| r.as_bytes().to_vec()));
        digest_hex(&bytes)
    }
}

/// Append `field` with its length first, so two fields cannot be confused for one.
fn frame(bytes: &mut Vec<u8>, field: &[u8]) {
    bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
    bytes.extend_from_slice(field);
}

/// Append an optional field: a discriminant and, when present, the framed field, so that
/// an absent member and an empty one differ.
fn optional(bytes: &mut Vec<u8>, field: Option<Vec<u8>>) {
    match field {
        None => bytes.push(0),
        Some(f) => {
            bytes.push(1);
            frame(bytes, &f);
        }
    }
}

/// The durable receipt of a submission.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Submitted {
    pub run: Uuid,
    pub version: u64,
    /// The commit that recorded the run, or the head when the key was replayed.
    pub commit: u64,
    /// Whether the key was known with the same payload, so no run was queued again.
    pub replayed: bool,
    pub state: State,
}

/// A claimed run and its lease (spec C26 §4.2). The token is returned once and never
/// recorded.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Claimed {
    pub run: Uuid,
    pub attempt: Uuid,
    pub number: u32,
    pub generation: u64,
    pub version: u64,
    pub token: String,
    pub lease_expires_ms: i64,
    pub definition: String,
    pub kind: String,
    pub kind_version: u32,
    pub payload: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    pub inputs: Vec<CommitRef>,
    pub graphs: Vec<String>,
}

/// A renewed lease.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Renewed {
    pub run: Uuid,
    pub version: u64,
    pub lease_expires_ms: i64,
}

/// The typed result of a `quads` run (spec C26 §4.3).
#[derive(Clone, Debug)]
pub struct Publication {
    /// The publication operation id, chosen by the worker and kept across retries.
    pub operation: Uuid,
    pub expected_version: Option<u64>,
    pub insert: Vec<Quad>,
    pub delete: Vec<Quad>,
    pub checkpoint: Option<String>,
    pub message: Option<String>,
    pub deliveries: Vec<super::DeliveryInput>,
    /// Definition graphs whose content the publication replaces with its inserts: under
    /// the writer, every stored quad of these graphs that the inserts do not hold is
    /// deleted, blank-node quads and quads written after the result was computed
    /// included. Only a built-in kind's worker sets it, and the definition's output
    /// bound counts the quads that change.
    pub(crate) replace: Vec<String>,
    pub(super) analysis: Option<Box<super::analysis::Candidate>>,
    /// The worker's stop, set at a shutdown. The wait for the writer, the replacement's
    /// staging, the validation and the commit's last check before it publishes read it,
    /// so a publication that a stop interrupts writes nothing and a worker that is asked
    /// to stop does not wait for the scan of a large graph. It is not part of the digest.
    pub(crate) stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The time until which the same waits and checks may run.
    pub(crate) deadline: Option<std::time::Instant>,
}

impl Publication {
    pub fn new(operation: Uuid) -> Publication {
        Publication {
            operation,
            expected_version: None,
            insert: Vec::new(),
            delete: Vec::new(),
            checkpoint: None,
            message: None,
            deliveries: Vec::new(),
            replace: Vec::new(),
            analysis: None,
            stop: None,
            deadline: None,
        }
    }

    /// Stop the publication when `control` is cancelled or its deadline passes. A stop
    /// before the commit publishes writes nothing, and one after it does not change the
    /// receipt. The controls are not part of the digest.
    pub fn set_control(&mut self, control: &crate::task::Control) {
        self.stop = Some(control.cancel.flag());
        self.deadline = control.deadline;
    }

    /// `sha256:` and the digest of the publication's content: its sorted insert and
    /// delete quads and its checkpoint, an absent checkpoint being another content than
    /// an empty one. Quad order does not change it.
    pub fn digest(&self) -> String {
        let mut lines: Vec<String> = self
            .insert
            .iter()
            .map(|q| format!("+{q}"))
            .chain(self.delete.iter().map(|q| format!("-{q}")))
            .collect();
        lines.sort();
        let mut bytes = b"sparkles-jobs-publication-v1\0".to_vec();
        if let Some(candidate) = &self.analysis {
            frame(&mut bytes, b"analysis-v1");
            frame(&mut bytes, candidate.digest().as_bytes());
        }
        frame(&mut bytes, lines.join("\n").as_bytes());
        optional(
            &mut bytes,
            self.checkpoint.as_ref().map(|c| c.as_bytes().to_vec()),
        );
        // Keep Phase 1 operation digests replayable.
        if !self.deliveries.is_empty() {
            let value = serde_json::to_value(&self.deliveries).expect("deliveries serialize");
            frame(&mut bytes, &canonical_json(&value));
        }
        // and the digests of publications that replace no graph
        if !self.replace.is_empty() {
            let mut graphs = self.replace.clone();
            graphs.sort();
            frame(&mut bytes, b"replace");
            frame(&mut bytes, graphs.join("\n").as_bytes());
        }
        digest_hex(&bytes)
    }

    /// The same v1 framing for the built-in worker. Only the lines needed for
    /// sorting are materialized. Stream the joined field and checkpoint directly
    /// into the hash so neither needs a second copy.
    fn classification_digest(&self, prep: &Preparation) -> Result<String> {
        use sparkles_core::jobs::Sha256Stream;
        use std::fmt::Write;

        if !self.delete.is_empty() || !self.deliveries.is_empty() || self.replace.len() > 1 {
            return Err(Error::invalid(
                "unexpected classification publication fields",
            ));
        }
        struct Length(usize);
        impl Write for Length {
            fn write_str(&mut self, text: &str) -> std::fmt::Result {
                self.0 = self.0.checked_add(text.len()).ok_or(std::fmt::Error)?;
                Ok(())
            }
        }

        let n = self.insert.len();
        let mut scratch = prep.reserve(n.saturating_mul(size_of::<String>()) as u64)?;
        let mut lines = Vec::with_capacity(n);
        let mut joined = n.saturating_sub(1) as u64;
        for q in &self.insert {
            let mut len = Length(0);
            write!(len, "+{q}").map_err(|_| prep.exhausted())?;
            scratch.grow_by(len.0 as u64)?;
            joined = joined
                .checked_add(len.0 as u64)
                .ok_or_else(|| prep.exhausted())?;
            let mut line = String::with_capacity(len.0);
            write!(line, "+{q}").expect("a String accepts formatted text");
            lines.push(line);
        }
        lines.sort_unstable();
        let mut hash = Sha256Stream::new();
        hash.update(b"sparkles-jobs-publication-v1\0");
        hash.update(&joined.to_be_bytes());
        for (i, line) in lines.iter().enumerate() {
            prep.check()?;
            if i != 0 {
                hash.update(b"\n");
            }
            hash.update(line.as_bytes());
        }
        fn field(hash: &mut Sha256Stream, bytes: &[u8]) {
            hash.update(&(bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        }
        // The optional field has its own presence byte before the frame.
        if let Some(checkpoint) = &self.checkpoint {
            hash.update(&[1]);
            field(&mut hash, checkpoint.as_bytes());
        } else {
            hash.update(&[0]);
        }
        if let [graph] = self.replace.as_slice() {
            field(&mut hash, b"replace");
            field(&mut hash, graph.as_bytes());
        }
        prep.check()?;
        Ok(format!("sha256:{}", hash.finalize_hex()))
    }
}

/// The receipt of a publication.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Published {
    pub run: Uuid,
    pub publication: Uuid,
    /// The commit the publication made, or the head it followed when its result changed
    /// no quad and it made none.
    pub commit: u64,
    /// Whether the publication made a commit (spec C26 §4.3).
    pub committed: bool,
    pub version: u64,
    pub inserted: u64,
    pub deleted: u64,
    /// Whether the operation id was completed before with the same digest, so this is
    /// the original receipt.
    pub replayed: bool,
}

/// A typed failure of an attempt (spec C26 §4.4).
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    /// Whether another attempt may succeed. A permanent failure ends the run.
    #[serde(default)]
    pub transient: bool,
    /// A diagnostic the worker has redacted. It is cut to 512 characters.
    #[serde(default)]
    pub reason: String,
    /// The least delay before the next attempt, such as a source's `Retry-After`.
    #[serde(default)]
    pub retry_after_ms: Option<u64>,
}

/// A filter of [`Jobs::list`].
#[derive(Clone, Debug, Default)]
pub struct ListFilter {
    pub state: Option<State>,
    pub definition: Option<String>,
    pub limit: Option<usize>,
}

/// A page of visible runs and the exclusive submission cursor for its next page.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunPage {
    pub runs: Vec<RunView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<u64>,
}

/// What a boot-epoch recovery did.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recovered {
    pub epoch: Uuid,
    /// Whether this call recorded the epoch, or an earlier call of this process had.
    pub installed: bool,
    /// The runs whose attempts of an earlier epoch were interrupted.
    pub interrupted: Vec<Uuid>,
}

fn lease_lost(why: &str) -> Error {
    managed(ManagedErrorKind::LeaseLost, format!("lease-lost: {why}"))
}

fn not_found(id: Uuid) -> Error {
    Error::NotFound(format!("run {id} is not known or not visible"))
}

/// Whether `e` is a refusal that wrote nothing, as opposed to an error after which the
/// commit's outcome is uncertain. Every variant here is documented as raised before the
/// log record is written. I/O, corruption and poisoned outcomes stay uncertain.
fn refused(e: &Error) -> bool {
    matches!(
        e,
        Error::Conflict(_)
            | Error::StorageFull(_)
            | Error::Managed(_)
            | Error::Branch(_)
            | Error::PreconditionFailed(_)
            | Error::NotPermitted(_)
            | Error::Invalid(_)
            | Error::Rejected(_)
            | Error::GuardMissing(_)
            | Error::GateFailed(_)
            | Error::GateMissing(_)
            | Error::BudgetExceeded(_)
            | Error::NotFound(_)
            | Error::Unsupported(_)
            | Error::DryRun(_)
            | Error::Cancelled
            | Error::Timeout
            | Error::WriterBusy
    )
}

/// Whether a claim on the `builtin` side of the kinds may take `run` under `def`: the
/// definition is enabled, of that side, and of the revision the run was accepted under.
fn claimable(def: &Definition, run: &Run, builtin: bool) -> bool {
    def.enabled
        && sparkles_core::jobs::builtin_kind(&def.kind) == builtin
        && def.revision() == run.revision
}

fn writes(caller: &Caller, graphs: &[String]) -> bool {
    caller
        .write
        .as_ref()
        .is_none_or(|view| view.triples.is_none() && graphs.iter().all(|g| view.writable_iri(g)))
}

fn recorded_scope(run: &Run, def: &Definition) -> bool {
    run.granted_graphs
        .as_ref()
        .is_none_or(|grants| grants == &def.graphs)
}

/// The retry decision after a failed, expired or interrupted attempt (spec C26 §4.4),
/// under the attempts and horizon the run was accepted with, so that an edited or removed
/// definition does not reinterpret accepted work: the run ends when the failure is
/// permanent, its attempts are used up, its horizon passed or the requested delay does
/// not fit in what is left of the horizon, and otherwise waits for the later of the
/// exponential backoff and the requested delay.
fn after_failure(
    run: &Run,
    now: i64,
    transient: bool,
    retry_after_ms: Option<u64>,
) -> (State, Option<i64>, Option<String>) {
    let failed = |why: String| (State::Failed, None, Some(why));
    if !transient {
        return (State::Failed, None, None);
    }
    if run.attempts >= run.attempts_allowed {
        return failed(format!("{} attempts were exhausted", run.attempts_allowed));
    }
    let horizon = run.retry_horizon();
    let remaining = horizon.saturating_sub(now);
    if remaining < 0 {
        return failed("the retry horizon passed".into());
    }
    let requested = match retry_after_ms {
        None => 0,
        Some(ms) => match i64::try_from(ms) {
            Ok(v) if v <= remaining => v,
            _ => {
                return failed(format!(
                    "the requested delay of {ms} ms passes the retry horizon"
                ));
            }
        },
    };
    let backoff = i64::try_from(backoff_ms(run.attempts, MAX_BACKOFF_MS)).unwrap_or(i64::MAX);
    let next = now.saturating_add(backoff.max(requested));
    if next > horizon {
        return failed("the retry horizon passed".into());
    }
    (State::RetryWait, Some(next), None)
}

/// A transaction under the jobs owner's control capability, with the recorded settings
/// and the control state it starts from.
pub(super) struct Begun<'s> {
    pub(super) t: WriteTxn<'s>,
    pub(super) settings: Settings,
    pub(super) base: Arc<ControlState>,
}

/// Classification produces a single graph of named classes and provenance.
/// Existing ids are valid across commits of the same generation. New vocabulary
/// keys must be interned by the transaction that publishes them.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ReplacementTerm {
    Id(Id),
    Key(usize),
}

// A busy graph gets a fresh job attempt instead of keeping a worker forever.
pub(super) const MAX_REPLACEMENT_ATTEMPTS: usize = 3;

struct Replacement {
    snapshot: Arc<Snapshot>,
    graph: NamedNode,
    keys: Vec<Vec<u8>>,
    insert: Vec<[ReplacementTerm; 4]>,
    delete: Vec<[Id; 4]>,
    // The compact change, new terms and their transaction ids stay admitted
    // through application, including the overlap with the insertion table.
    _held: Reservation,
}

impl Replacement {
    fn prepare<'a>(
        snapshot: Arc<Snapshot>,
        p: &'a Publication,
        bound: u64,
        prep: &Preparation,
    ) -> Result<Self> {
        let [name] = p.replace.as_slice() else {
            return Err(Error::invalid("a classification replaces one graph"));
        };
        if !p.delete.is_empty() {
            return Err(Error::invalid(
                "a classification cannot supply separate deletions",
            ));
        }
        use sparkles_budget::sizes::{table_bytes_for, table_capacity, table_grown};
        let stop = || {
            if p.stop
                .as_ref()
                .is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire))
            {
                return Err(Error::Cancelled);
            }
            prep.check()
        };
        stop()?;
        let mut held = prep.reserve(256 + 2 * name.len() as u64)?;
        let graph =
            NamedNode::new(name).map_err(|e| Error::invalid(format!("graph <{name}>: {e}")))?;
        let mut keys = Vec::new();
        let mut new_key = |term: oxrdf::TermRef<'_>| -> Result<ReplacementTerm> {
            let len = crate::id::term_key_len(term).ok_or_else(|| prep.exhausted())?;
            held.grow_by((len + size_of::<Id>()) as u64)?;
            Buffer::reserve_in(&mut keys, 1, &mut held)?;
            let mut key = Vec::with_capacity(len);
            crate::id::write_term_ref_key(term, &mut key);
            keys.push(key);
            Ok(ReplacementTerm::Key(keys.len() - 1))
        };
        let g = match prep.lookup_iri(&snapshot, graph.as_str())? {
            Some(id) => ReplacementTerm::Id(id),
            None => new_key(graph.as_ref().into())?,
        };
        let _table = prep.reserve(table_bytes_for::<[ReplacementTerm; 4]>(table_capacity(
            p.insert.len(),
        )) as u64)?;
        let mut insert = std::collections::HashSet::with_capacity(p.insert.len());
        {
            // Borrow IRIs from the publication. Admit the whole next table
            // while the old allocation is still live during a rehash.
            let mut names_held = prep.reserve(0)?;
            let mut names = std::collections::HashMap::new();
            let mut iri = |n: &'a NamedNode| -> Result<ReplacementTerm> {
                if let Some(&id) = names.get(n) {
                    return Ok(id);
                }
                let id = match prep.lookup_iri(&snapshot, n.as_str())? {
                    Some(id) => ReplacementTerm::Id(id),
                    None => new_key(n.as_ref().into())?,
                };
                if names.len() == names.capacity() {
                    let cap = table_grown(names.capacity(), names.len(), 1);
                    let next =
                        prep.reserve(table_bytes_for::<(&NamedNode, ReplacementTerm)>(cap) as u64)?;
                    names.try_reserve(1).map_err(|_| prep.exhausted())?;
                    names_held = next;
                }
                names.insert(n, id);
                Ok(id)
            };
            // Literal values occur only in the provenance header.
            let mut literals = Buffer::new(prep)?;
            for (i, q) in p.insert.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    stop()?;
                }
                if !matches!(&q.graph_name, GraphName::NamedNode(n) if n == &graph) {
                    return Err(Error::invalid(
                        "a taxonomy quad lies outside the replacement graph",
                    ));
                }
                let oxrdf::NamedOrBlankNode::NamedNode(s) = &q.subject else {
                    return Err(Error::invalid("a taxonomy subject must be named"));
                };
                let subject = iri(s)?;
                let predicate = iri(&q.predicate)?;
                match &q.object {
                    Term::NamedNode(n) => {
                        insert.insert([subject, predicate, iri(n)?, g]);
                    }
                    o @ Term::Literal(_) => literals.push((subject, predicate, o))?,
                    _ => {
                        return Err(Error::invalid(
                            "a taxonomy object must be an IRI or a literal",
                        ));
                    }
                }
            }
            drop(names);
            drop(names_held);
            for &(s, pred, o) in literals.iter() {
                let _scratch = prep.reserve(crate::id::inline_id_scratch_bytes(o) as u64)?;
                let obj = match prep.lookup_term(&snapshot, o)? {
                    Some(id) => ReplacementTerm::Id(id),
                    None => new_key(o.as_ref())?,
                };
                insert.insert([s, pred, obj, g]);
            }
        }
        let mut delete = Vec::new();
        if let ReplacementTerm::Id(graph_id) = g {
            prep.scan(&snapshot, crate::index::Perm::Gspo, &[graph_id.0], |ids| {
                stop()?;
                if !insert.remove(&ids.map(ReplacementTerm::Id)) {
                    if delete.len() as u64 >= bound {
                        return Err(Error::invalid(format!(
                            "the result changes more than the definition's {bound} quads"
                        )));
                    }
                    Buffer::reserve_in(&mut delete, 1, &mut held)?;
                    delete.push(ids);
                }
                Ok(true)
            })?;
        }
        let count = insert.len().saturating_add(delete.len()) as u64;
        if count > bound {
            return Err(Error::invalid(format!(
                "the result changes {count} quads, more than the definition's {bound}"
            )));
        }
        held.grow_by(
            insert
                .len()
                .saturating_mul(size_of::<[ReplacementTerm; 4]>()) as u64,
        )?;
        let mut change = Vec::with_capacity(insert.len());
        for (i, row) in insert.into_iter().enumerate() {
            if i.is_multiple_of(4096) {
                stop()?;
            }
            change.push(row);
        }
        stop()?;
        Ok(Self {
            snapshot,
            graph,
            keys,
            insert: change,
            delete,
            _held: held,
        })
    }

    fn current(&self, now: &Snapshot) -> bool {
        if !Arc::ptr_eq(&self.snapshot.generation, &now.generation) {
            return false;
        }
        if self.snapshot.commit == now.commit {
            return true;
        }
        let graph = now.lookup_iri(self.graph.as_str());
        now.delta
            .changes_since(&self.snapshot.delta, |q| Some(q[3]) != graph)
    }

    fn apply(self, t: &mut WriteTxn<'_>, bound: u64) -> Result<(u64, u64)> {
        let count = self.insert.len().saturating_add(self.delete.len()) as u64;
        if count > bound {
            return Err(Error::invalid(format!(
                "the result changes {count} quads, more than the definition's {bound}"
            )));
        }
        let keys = self
            .keys
            .iter()
            .map(|key| t.intern_key(key))
            .collect::<Result<Vec<_>>>()?;
        let (mut inserted, mut deleted) = (0, 0);
        for q in self.delete {
            deleted += u64::from(t.delete(q)?);
        }
        for q in self.insert {
            inserted += u64::from(t.insert(q.map(|term| match term {
                ReplacementTerm::Id(id) => id,
                ReplacementTerm::Key(i) => keys[i],
            }))?);
        }
        Ok((inserted, deleted))
    }
}

/// A background tick may become idle when jobs are disabled or unconfigured.
pub(super) fn jobs_disabled(error: &Error) -> bool {
    matches!(error, Error::Managed(error) if error.kind == ManagedErrorKind::UnsupportedProfile)
}

/// What a submission checked before it took the writer.
pub(super) struct Staging<'a> {
    pub(super) refresh: Option<&'a super::analysis::Manifest>,
    pub(super) predecessor: Option<Uuid>,
    pub(super) timing: Option<super::analysis::Timing>,
    pub(super) s: &'a Submission,
    pub(super) caller: &'a Caller,
    pub(super) durable_submitter: bool,
    pub(super) def: &'a Definition,
    pub(super) payload: &'a str,
    pub(super) inputs: &'a [CommitRef],
    pub(super) digest: &'a str,
    pub(super) revision: &'a str,
    pub(super) op: Uuid,
    pub(super) run: Uuid,
    pub(super) operation_kind: &'a str,
}

/// A submission under the writer: its staged transaction, or the receipt of the run
/// another submission of the key recorded.
enum Staged<'s> {
    Ready(Box<WriteTxn<'s>>, State),
    Replayed(Submitted),
}

thread_local! {
    /// The source holds the submissions this thread is committing have taken for
    /// publication. The guard is not `Send`, and the publish hook runs on the committing
    /// thread, so the slot lives there.
    /// Allocate the stack on first use to bound the Node addon's ELF TLS segment.
    static HELD: Box<std::cell::RefCell<Vec<HoldPublication>>> = Box::default();
}

/// Releases the publication guards a submission pushed into this thread's slot, also
/// when the commit unwinds, so that no guard outlives its commit.
struct HeldForPublication(usize);

impl HeldForPublication {
    fn mark() -> HeldForPublication {
        HeldForPublication(HELD.with(|h| h.borrow().len()))
    }
}

impl Drop for HeldForPublication {
    fn drop(&mut self) {
        let released = HELD.try_with(|h| {
            h.try_borrow_mut()
                .map(|mut h| {
                    let at = self.0.min(h.len());
                    h.split_off(at)
                })
                .unwrap_or_default()
        });
        drop(released);
    }
}

/// Wait for a lock in short steps, so that the cancellation flag and deadline of `stop`
/// end the wait. A free lock is taken without reading them, so a stopped request still
/// reaches the receipt of a publication that committed before.
fn wait_under<G>(
    stop: &WriteOptions,
    mut take: impl FnMut(std::time::Duration) -> Option<G>,
) -> Result<G> {
    loop {
        if let Some(guard) = take(std::time::Duration::from_millis(10)) {
            return Ok(guard);
        }
        stop.check()?;
    }
}

/// Whether an operation gave up waiting because its caller's controls ended the wait.
fn stopped(e: &Error) -> bool {
    matches!(e, Error::Cancelled | Error::Timeout | Error::WriterBusy)
}

impl Jobs {
    pub(super) fn begin<'s>(
        &'s self,
        operation: Uuid,
        write: Option<Arc<crate::access::GraphAccess>>,
        message: Option<String>,
    ) -> Result<Begun<'s>> {
        self.begin_with(operation, write, message, None)
    }

    /// [`begin`](Self::begin) with a hook that runs inside the commit, right before it
    /// publishes.
    fn begin_with<'s>(
        &'s self,
        operation: Uuid,
        write: Option<Arc<crate::access::GraphAccess>>,
        message: Option<String>,
        before_publish: Option<crate::guard::PublishHook>,
    ) -> Result<Begun<'s>> {
        self.begin_cancellable(operation, write, message, before_publish, None, None)
    }

    /// [`begin_with`](Self::begin_with) under a stop that the wait for the writer, the
    /// validation and the commit's last check before it publishes all read, so a
    /// transaction that a stop interrupts publishes nothing.
    fn begin_cancellable<'s>(
        &'s self,
        operation: Uuid,
        write: Option<Arc<crate::access::GraphAccess>>,
        message: Option<String>,
        before_publish: Option<crate::guard::PublishHook>,
        cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
        deadline: Option<std::time::Instant>,
    ) -> Result<Begun<'s>> {
        let begun =
            self.begin_inner(operation, write, message, before_publish, cancel, deadline)?;
        // A restored checkpoint's origin entry fences every transition but the first
        // recovery frame, which removes it (spec C26 §7.3).
        if begun.base.get(ORIGIN_KEY).is_some() {
            return Err(managed(
                ManagedErrorKind::JobsRecovering,
                "the dataset was restored and its jobs recovery has not run yet; retry",
            ));
        }
        Ok(begun)
    }

    fn begin_inner<'s>(
        &'s self,
        operation: Uuid,
        write: Option<Arc<crate::access::GraphAccess>>,
        message: Option<String>,
        before_publish: Option<crate::guard::PublishHook>,
        cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
        deadline: Option<std::time::Instant>,
    ) -> Result<Begun<'s>> {
        let ds = self.main()?;
        let (settings, bytes) = self.enabled_settings()?;
        let store = ds.store();
        let capability = store.control_writer(ControlOwner::Jobs)?;
        // The business quads of a publication are checked against the caller's view one
        // by one in `publish`, and a view with triple rules is refused there.
        let _ = write;
        let opts = crate::guard::WriteOptions {
            message: message.map(Arc::from),
            graphs: None,
            before_publish,
            cancel,
            deadline,
            ..Default::default()
        };
        let mut t = store.try_write_with(crate::commit::CommitKind::Transaction, opts)?;
        // the settings this transaction was admitted under are the recorded ones
        if store.managed_settings(OwnerKind::Jobs)?.as_deref() != Some(&bytes[..]) {
            return Err(Error::Conflict(
                "the jobs settings changed while the operation was prepared; retry".into(),
            ));
        }
        t.set_control(capability)?;
        let _ = operation;
        let base = t.control_base()?;
        // Advance by one committed delta even on renewals and outbox-only frames.
        drop(self.index(&base)?);
        Ok(Begun { t, settings, base })
    }

    /// Record this process's boot epoch and interrupt the attempts of earlier epochs,
    /// once per open of the dataset, before any claim, renewal or publication of this
    /// process is admitted (spec C26 §4.2 and §7).
    pub fn recover(&self) -> Result<Recovered> {
        self.recover_under(&WriteOptions::default())
    }

    /// [`recover`](Self::recover) under the cancellation flag and deadline of `stop`,
    /// which every wait and every frame of the recovery reads. The frames committed
    /// before a stop stay, and the next recovery continues after them. The holds of the
    /// runs that ended are found in the ledger, so a stop, a crash or a publication in
    /// progress only defers their release to a later operation or open.
    pub(super) fn recover_under(&self, stop: &WriteOptions) -> Result<Recovered> {
        let rt = self.runtime();
        if rt.installed() {
            self.release_ended_holds(&WriteOptions {
                no_wait: true,
                ..Default::default()
            });
            return Ok(Recovered {
                epoch: rt.epoch(),
                installed: false,
                interrupted: Vec::new(),
            });
        }
        let _installing = wait_under(stop, |time| rt.installing.try_lock_for(time))?;
        let _effects = wait_under(stop, |time| rt.effect_gate.try_read_for(time))?;
        if rt.installed() {
            return Ok(Recovered {
                epoch: rt.epoch(),
                installed: false,
                interrupted: Vec::new(),
            });
        }
        let published = self.published()?;
        super::outbox::validate_records(&published)?;
        super::schedule::validate_records(&published)?;
        // Restored work is paused before the epoch is installed, so no admission check
        // passes before then (spec C26 §7.3).
        self.pause_restored(stop)?;
        let now = now_ms();
        let mut interrupted = Vec::new();
        // The interrupted leases go into frames of at most FRAME_BUDGET bytes, and the
        // epoch into the last one. A crash between them leaves the epoch of an earlier
        // process, which this process's recovery replaces.
        loop {
            let Begun { mut t, base, .. } = self.begin_cancellable(
                Uuid::new_v4(),
                None,
                Some("jobs: boot epoch".into()),
                None,
                stop.cancel.clone(),
                stop.deadline,
            )?;
            let mut l = Ledger::new(&base);
            if l.epoch()? == Some(rt.epoch()) {
                drop(t);
                rt.mark_installed();
                self.release_ended_holds(stop);
                return Ok(Recovered {
                    epoch: rt.epoch(),
                    installed: false,
                    interrupted,
                });
            }
            let mut ch = Changes::default();
            let mut bytes = 0;
            let mut full = false;
            // A leased run beyond a cut scan keeps its old epoch, which every leased
            // transition and the next claim refuse, so recovery stays possible.
            let scan = l.runs_in(State::Leased)?;
            full |= scan.truncated;
            for id in scan.ids {
                if bytes >= FRAME_BUDGET {
                    full = true;
                    break;
                }
                let Some(run) = l.run_header(id)? else {
                    continue;
                };
                let Some(attempt) = run.current_attempt else {
                    continue;
                };
                let Some(attempt) = l.attempt(attempt)? else {
                    continue;
                };
                if attempt.epoch == rt.epoch() {
                    continue;
                }
                let a = ch.attempt(&attempt);
                a.state = AttemptState::Interrupted;
                a.diagnostic = Some("interrupted by a restart of the dataset's process".into());
                let (state, next, reason) = after_failure(&run, now, true, None);
                self.transition(&mut ch, &run, state, next, reason);
                bytes += staged_bytes(&mut ch, &run, Some(&attempt));
                rt.revoke_through(run.id, run.version + 1);
                interrupted.push(run.id);
            }
            full |= super::outbox::interrupt_leases(&mut t, &base, rt.epoch(), now)?;
            if !full {
                ch.epoch(&Epoch {
                    epoch: rt.epoch(),
                    installed_ms: now,
                });
            }
            ch.apply(&mut t)?;
            t.commit()?;
            if !full {
                break;
            }
            self.ds.store().failpoint("jobs-recovery-frame");
        }
        drop(self.index(self.published()?.as_ref())?);
        rt.mark_installed();
        self.release_ended_holds(stop);
        Ok(Recovered {
            epoch: rt.epoch(),
            installed: true,
            interrupted,
        })
    }

    /// The published control state, read outside the writer. A dataset whose keyspace
    /// is not enabled reads as an empty ledger.
    pub(super) fn published(&self) -> Result<Arc<ControlState>> {
        Ok(self.main()?.store().control_state().unwrap_or_default())
    }

    /// Recover the work of a restored capture: consume the checkpoint's origin entry into
    /// a `pausing` recovery record, then pause the restored runs in bounded frames, and
    /// move the record to `awaiting-decision` once none is left. A crash between the
    /// frames leaves the origin or the `pausing` record, so the next recovery continues
    /// where this one stopped.
    fn pause_restored(&self, stop: &WriteOptions) -> Result<()> {
        loop {
            let Begun { mut t, base, .. } = self.begin_inner(
                Uuid::new_v4(),
                None,
                Some("jobs: recovery".into()),
                None,
                stop.cancel.clone(),
                stop.deadline,
            )?;
            let mut l = Ledger::new(&base);
            let now = now_ms();
            let mut ch = Changes::default();
            if let Some(origin) = base.origin()? {
                t.control_consume_origin()?;
                ch.recovery(Some(&Recovery {
                    id: Uuid::new_v4(),
                    source_dataset: origin.dataset,
                    capture_commit: origin.commit,
                    // cut like a diagnostic, so the record stays small whatever the
                    // backup's name
                    capture_label: Some(ledger::redacted(&origin.label)).filter(|l| !l.is_empty()),
                    capture_ms: origin.time_ms,
                    checkpoint_seq: base.seq,
                    phase: RecoveryPhase::Pausing,
                    started_ms: now,
                    paused: 0,
                    resumed: 0,
                    cancelled: 0,
                    adopted_through: None,
                    adopted: false,
                }));
                ch.apply(&mut t)?;
                t.commit()?;
                self.ds.store().failpoint("jobs-recovery-started");
                continue;
            }
            let Some(mut rec) = l.recovery()? else {
                return Ok(());
            };
            if rec.phase != RecoveryPhase::Pausing {
                return Ok(());
            }
            let mut paused = 0;
            let mut bytes = 0;
            let mut full = false;
            // First the runs that an earlier recovery paused, captured while it awaited a
            // decision: they join this recovery's set. The cursor in the record walks the
            // paused runs once in key order, since every frame leaves them paused.
            while !rec.adopted && !full {
                let scan = l.runs_in_after(State::Paused, rec.adopted_through)?;
                for id in &scan.ids {
                    if paused == PAUSE_BATCH || bytes >= FRAME_BUDGET {
                        full = true;
                        break;
                    }
                    rec.adopted_through = Some(*id);
                    let Some(run) = l.run_header(*id)? else {
                        continue;
                    };
                    if run.recovery == Some(rec.id) {
                        continue;
                    }
                    ch.run(&run).recovery = Some(rec.id);
                    bytes += staged_bytes(&mut ch, &run, None);
                    paused += 1;
                }
                if !full && !scan.truncated {
                    rec.adopted = true;
                }
            }
            // Then every other run that has not ended. Each leaves the states the scans
            // read, so the next frame starts where this one stopped.
            'states: for st in [State::Queued, State::RetryWait, State::Leased] {
                if full {
                    break;
                }
                for id in l.runs_in(st)?.ids {
                    if paused == PAUSE_BATCH || bytes >= FRAME_BUDGET {
                        full = true;
                        break 'states;
                    }
                    let Some(run) = l.run_header(id)? else {
                        continue;
                    };
                    let mut attempt = None;
                    if let Some(a) = run.current_attempt
                        && let Some(a) = l.attempt(a)?
                        && a.state == AttemptState::Active
                    {
                        let staged = ch.attempt(&a);
                        staged.state = AttemptState::Interrupted;
                        staged.diagnostic = Some("interrupted by a restore of the dataset".into());
                        attempt = Some(a);
                    }
                    self.transition(
                        &mut ch,
                        &run,
                        State::Paused,
                        None,
                        Some("paused by the recovery of a restored backup".into()),
                    );
                    ch.run(&run).recovery = Some(rec.id);
                    bytes += staged_bytes(&mut ch, &run, attempt.as_ref());
                    paused += 1;
                }
            }
            rec.paused += paused as u64;
            full |= super::outbox::pause_restored(&mut t, &base, rec.id)?;
            if !full {
                rec.phase = RecoveryPhase::AwaitingDecision;
            }
            ch.recovery(Some(&rec));
            ch.apply(&mut t)?;
            t.commit()?;
            self.ds.store().failpoint("jobs-recovery-paused");
        }
    }

    /// Refuse `what` while a recovery is pausing restored work (spec C26 §7.3).
    pub(super) fn refuse_while_recovering(&self, l: &mut Ledger<'_>, what: &str) -> Result<()> {
        if l.recovery()?
            .is_some_and(|r| r.phase == RecoveryPhase::Pausing)
        {
            return Err(managed(
                ManagedErrorKind::JobsRecovering,
                format!("{what} is refused while the jobs recovery pauses restored work; retry"),
            ));
        }
        Ok(())
    }

    /// Resume the paused runs `runs` of the dataset's recovery of restored work, which
    /// makes them eligible again (spec C26 §6 and §7.3). Only an administrator may, and
    /// only once the recovery awaits a decision. Each run must be paused and belong to the
    /// restored set. With no runs, it reports the recovery. Once no paused run of the
    /// set is left, the recovery ends.
    pub fn resume(&self, runs: &[Uuid], caller: &Caller) -> Result<RecoveryStatus> {
        if !caller.admin {
            return Err(Error::NotPermitted(
                "resuming restored work needs administration of the dataset".into(),
            ));
        }
        if runs.len() > PAUSE_BATCH {
            return Err(Error::invalid(format!(
                "a recovery request resumes at most {PAUSE_BATCH} runs"
            )));
        }
        // A request that finds a restore's origin or a pausing recovery is refused, so
        // the operator decides only once every restored run is paused. It drives the
        // pausing to its end first, so that the next request can be admitted.
        let published = self.published()?;
        let pausing = published.origin()?.is_some()
            || Ledger::new(&published)
                .recovery()?
                .is_some_and(|r| r.phase == RecoveryPhase::Pausing);
        if pausing {
            self.ensure_epoch()?;
            return Err(managed(
                ManagedErrorKind::JobsRecovering,
                "the jobs recovery was pausing restored work when the request arrived; read the recovery and retry",
            ));
        }
        self.ensure_epoch()?;
        let mut held = false;
        let resumed = self
            .hold_inputs(runs, &mut held)
            .and_then(|()| self.admit_resume(runs, caller));
        if resumed.is_err() && held {
            // A cancellation may have ended a run before its hold was taken here, so the
            // release that follows a cancellation did not see it. A run that is still
            // paused keeps the hold until it ends, since another request may be
            // resuming it.
            self.runtime().ended_holds.store(true, Ordering::Release);
            self.release_ended_holds(&WriteOptions::default());
        }
        resumed
    }

    /// The transaction of [`resume`](Self::resume), once the inputs of the runs are held.
    fn admit_resume(&self, runs: &[Uuid], caller: &Caller) -> Result<RecoveryStatus> {
        let Begun { mut t, base, .. } =
            self.begin(Uuid::new_v4(), None, Some("jobs: resume".into()))?;
        let mut l = Ledger::new(&base);
        let Some(mut rec) = l.recovery()? else {
            if runs.is_empty() {
                return Ok(RecoveryStatus::default());
            }
            return Err(Error::Conflict(
                "the dataset has no recovery of restored work".into(),
            ));
        };
        self.refuse_while_recovering(&mut l, "resuming restored work")?;
        let mut ch = Changes::default();
        let mut resumed = Vec::new();
        for &id in runs {
            if resumed.contains(&id) {
                continue;
            }
            let run = l.run_header(id)?.ok_or_else(|| not_found(id))?;
            if run.state != State::Paused || run.recovery != Some(rec.id) {
                return Err(Error::Conflict(format!(
                    "run {id} is not paused by the dataset's recovery"
                )));
            }
            self.transition(
                &mut ch,
                &run,
                State::Queued,
                None,
                Some(format!("resumed by {}", caller.principal.as_str())),
            );
            resumed.push(id);
        }
        rec.resumed += resumed.len() as u64;
        // Each admission to the restored set and each departure updates the
        // recovery record in the same frame as the run, across all scan pages.
        let left = rec
            .paused
            .checked_sub(rec.resumed)
            .and_then(|n| n.checked_sub(rec.cancelled))
            .ok_or_else(|| Error::Corrupt("inconsistent paused job counts".into()))?;
        let status = RecoveryStatus::of(&rec, left, resumed);
        // the recovery stays once no run is paused, so that a retry of a restored run
        // that ended still waits for a decision
        ch.recovery(Some(&rec));
        if !ch.is_empty() {
            ch.apply(&mut t)?;
            t.commit()?;
        }
        Ok(status)
    }

    /// Hold the pinned inputs of the paused runs in `runs` before they are resumed (spec
    /// C26 §7.3), and set `held` once a hold may have been taken. Neither a clone nor a
    /// restore under a new identity brings a source hold along, and either may lack the
    /// commit, so a pin is never taken for granted: a run whose pins this dataset cannot
    /// hold is refused instead of reading a different state. The pins themselves decide,
    /// so the refusal survives any number of further backups, restores and clones.
    fn hold_inputs(&self, runs: &[Uuid], held: &mut bool) -> Result<()> {
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        for &id in runs {
            // the transaction decides about any other run
            if l.run_header(id)?.is_none_or(|r| r.state != State::Paused) {
                continue;
            }
            let inputs = l.run(id)?.map(|r| r.inputs).unwrap_or_default();
            if inputs.is_empty() {
                continue;
            }
            self.ds.store().failpoint("jobs-resume-holding");
            // an error may leave the hold recorded too
            *held = true;
            self.ds
                .store()
                .acquire_hold(OwnerKind::Jobs, id, &inputs)
                .map_err(|e| {
                    if !matches!(e, Error::HistoryGone(_)) && e.code() != "no-such-branch" {
                        return e;
                    }
                    Error::Conflict(format!(
                        "run {id} pins an input commit that this dataset does not hold; cancel it and submit its work again"
                    ))
                })?;
        }
        Ok(())
    }

    pub(super) fn ensure_epoch(&self) -> Result<()> {
        self.recover().map(|_| ())
    }

    /// A disabled dataset can retain scheduled or pending work across a restart.
    pub(super) fn ensure_background_epoch(&self) -> Result<bool> {
        if self.runtime().installed() {
            return Ok(true);
        }
        match self.enabled_settings().and_then(|_| self.ensure_epoch()) {
            Ok(()) => Ok(true),
            Err(error) if jobs_disabled(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Stage a run's state change: state, version, next eligible time and reason.
    fn transition(
        &self,
        ch: &mut Changes,
        run: &Run,
        state: State,
        next_eligible_ms: Option<i64>,
        reason: Option<String>,
    ) {
        let r = ch.run(run);
        r.state = state;
        if state.terminal() {
            r.terminal_ms = Some(now_ms());
        }
        r.version = run.version + 1;
        r.next_eligible_ms = next_eligible_ms;
        if let Some(reason) = reason {
            r.reason = Some(ledger::redacted(&reason));
        }
    }

    fn maybe_release_hold(&self, run: Uuid) {
        if let Err(e) = self.ds.store().release_holds(OwnerKind::Jobs, &[run]) {
            tracing::warn!(target: "sparkles::jobs", "the source hold of run {run} was not released: {e}");
        }
    }

    /// Release the source holds of runs that ended. A hold that was never acquired is
    /// ignored by the store.
    pub(super) fn release_holds_of(&self, ended: &[Uuid]) {
        if ended.is_empty() {
            return;
        }
        if let Err(e) = self.ds.store().release_holds(OwnerKind::Jobs, ended) {
            tracing::warn!(target: "sparkles::jobs", "the source holds of ended runs were not released: {e}");
        }
    }

    /// Release the source holds of the runs that the ledger records as ended, if some may
    /// be left. A run that waits to retry still needs its pinned inputs. When `stop` ends
    /// the wait, a later operation releases them.
    fn release_ended_holds(&self, stop: &WriteOptions) {
        let pending = &self.runtime().ended_holds;
        if !pending.swap(false, Ordering::AcqRel) {
            return;
        }
        let release = || -> Result<()> {
            let store = self.ds.store();
            let held = store.hold_ids_with(OwnerKind::Jobs, stop)?;
            if held.is_empty() {
                return Ok(());
            }
            let state = self.published()?;
            let mut l = Ledger::new(&state);
            let mut ended = Vec::new();
            for id in held {
                if l.run_header(id)?.is_some_and(|run| run.state.terminal()) {
                    ended.push(id);
                }
            }
            if !ended.is_empty() {
                store.release_holds_with(OwnerKind::Jobs, &ended, stop)?;
            }
            Ok(())
        };
        match release() {
            Ok(()) => {}
            Err(e) if stopped(&e) => pending.store(true, Ordering::Release),
            Err(e) => {
                tracing::warn!(target: "sparkles::jobs", "the source holds of ended runs were not released: {e}");
            }
        }
    }

    /// Release the source hold of `run`, which a commit just ended. The commit stands, so
    /// a stop only defers the release.
    fn release_hold_under(&self, run: Uuid, stop: &WriteOptions) {
        match self
            .ds
            .store()
            .release_holds_with(OwnerKind::Jobs, &[run], stop)
        {
            Ok(_) => {}
            Err(e) if stopped(&e) => {
                self.runtime().ended_holds.store(true, Ordering::Release);
                // the stop may have come while nothing was in the way
                self.release_ended_holds(&WriteOptions {
                    no_wait: true,
                    ..Default::default()
                });
            }
            Err(e) => {
                tracing::warn!(target: "sparkles::jobs", "the source hold of run {run} was not released: {e}");
            }
        }
    }

    /// Whether any run is queued, leased or waiting to retry.
    pub(super) fn has_active_runs(&self) -> Result<bool> {
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        for st in [State::Queued, State::Leased, State::RetryWait] {
            if !l.runs_in(st)?.ids.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Submit a run. The same key with the same normalized request returns the existing
    /// run, a different request is `idempotency-conflict`, and admission past the
    /// dataset's bound on waiting runs is `jobs-overloaded` without storing a run.
    pub fn submit(&self, s: &Submission, caller: &Caller) -> Result<Submitted> {
        self.submit_with_delivery_authority(s, caller, true)
    }

    /// A full webhook window may still return a durable receipt. Use the
    /// exact submission scope and payload check, without ever staging a run
    /// if the definition changed or the operation was collected.
    #[doc(hidden)]
    pub fn replay_git_import(&self, s: &Submission, caller: &Caller) -> Result<Option<Submitted>> {
        let ds = self.main()?;
        let (settings, _) = self.enabled_settings()?;
        let Some(def) = settings.definitions.get(&s.definition) else {
            return Ok(None);
        };
        if def.kind != super::KIND_GIT_IMPORT {
            return Ok(None);
        }
        Self::may_submit(def, &s.definition, caller)?;
        let op = s.operation(ds, caller, &def.revision());
        let state = self.published()?;
        let mut ledger = Ledger::new(&state);
        let Some(found) = ledger.operation(op)? else {
            return Ok(None);
        };
        self.replay(&mut ledger, found, &s.digest(), state.follows)
            .map(Some)
    }

    /// Submit with a credential that may or may not authorize durable delivery.
    /// The credential does not change the run's owner or idempotency key.
    pub fn submit_with_delivery_authority(
        &self,
        s: &Submission,
        caller: &Caller,
        durable_submitter: bool,
    ) -> Result<Submitted> {
        self.submit_when(s, caller, durable_submitter, &SubmissionFence::default())
    }

    /// [`submit_with_delivery_authority`](Self::submit_with_delivery_authority), only
    /// while `fence` holds under the writer that admits the run. A submission that the
    /// fence refuses is a conflict and stores nothing.
    pub fn submit_when(
        &self,
        s: &Submission,
        caller: &Caller,
        durable_submitter: bool,
        fence: &SubmissionFence,
    ) -> Result<Submitted> {
        self.submit_checked(s, caller, durable_submitter, fence, None, || Ok(()))
    }

    /// [`submit`](Self::submit), only while the definition's revision is `revision`. A
    /// definition edited, replaced by one of another kind or removed since the caller read
    /// it refuses the submission with a conflict, under the writer that admits the run, so
    /// a caller that chose the definition for its kind cannot have its payload admitted
    /// under another. The server's automatic classification submits this way.
    pub fn submit_at_revision(
        &self,
        s: &Submission,
        revision: &str,
        caller: &Caller,
    ) -> Result<Submitted> {
        let fence = SubmissionFence {
            revision: Some(revision.into()),
            ..Default::default()
        };
        self.submit_checked(s, caller, true, &fence, None, || Ok(()))
    }

    pub(super) fn submit_checked<G>(
        &self,
        s: &Submission,
        caller: &Caller,
        durable_submitter: bool,
        fence: &SubmissionFence,
        refresh: Option<&super::analysis::Manifest>,
        authorize: impl FnOnce() -> Result<G>,
    ) -> Result<Submitted> {
        let ds = self.main()?;
        self.ensure_epoch()?;
        let key = s.idempotency_key.as_str();
        if key.is_empty() || key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
            return Err(Error::invalid(format!(
                "idempotencyKey is empty or longer than {MAX_IDEMPOTENCY_KEY_BYTES} bytes"
            )));
        }
        let (settings, _) = self.enabled_settings()?;
        let Some(def) = settings.definitions.get(&s.definition) else {
            // A caller that names the revision it read is told that it changed. A retry
            // names a run, whose definition is missing.
            return Err(if fence.revision.is_some() && s.retry_of.is_none() {
                Error::Conflict(format!(
                    "definition {:?} was removed since the submission was prepared",
                    s.definition
                ))
            } else {
                Error::NotFound(format!("definition {:?} is not registered", s.definition))
            });
        };
        // The writer admits the run only under the definition read here, so this check
        // holds through the commit.
        if fence
            .revision
            .as_ref()
            .is_some_and(|r| def.revision() != *r)
        {
            return Err(Error::Conflict(format!(
                "definition {:?} changed since the submission was prepared",
                s.definition
            )));
        }
        Self::may_submit(def, &s.definition, caller)?;
        Self::check_kind(def, &s.payload)?;
        if fence.predecessor.is_some() && def.kind != super::KIND_ANALYSIS {
            return Err(Error::invalid(
                "only the submission of an analysis names an expected predecessor",
            ));
        }
        // The server's worker authorizes a built-in run again when it starts it, from the
        // submitter's identity alone, so a credential that cannot be resolved again
        // cannot submit one. The check reads the definition that admission uses.
        if sparkles_core::jobs::builtin_kind(&def.kind) && !durable_submitter {
            return Err(Error::NotPermitted(format!(
                "a run of {:?} is authorized again when the server's worker starts it, so it needs a durable identity such as a user or a configured token",
                s.definition
            )));
        }
        let payload = canonical_json(&s.payload);
        if payload.len() as u64 > def.max_input_bytes {
            return Err(Error::invalid(format!(
                "the payload is larger than {} bytes",
                def.max_input_bytes
            )));
        }
        let payload = String::from_utf8(payload).expect("JSON is UTF-8");
        let mut inputs = s.normalized_inputs();
        if inputs.len() > MAX_INPUTS {
            return Err(Error::invalid(format!(
                "a submission pins at most {MAX_INPUTS} input commits"
            )));
        }
        let digest = s.digest();
        let revision = def.revision();
        let store = ds.store();
        let op = s.operation(ds, caller, &revision);
        // A repeated key answers before anything is held or locked.
        {
            let state = self.published()?;
            let mut l = Ledger::new(&state);
            if let Some(found) = l.operation(op)? {
                return self.replay(&mut l, found, &digest, state.follows);
            }
        }
        // Resolve the implicit pin only after the idempotency lookup. A retry of
        // the same request after a write still returns its original manifest.
        let mut timing = None;
        if def.kind == super::KIND_ANALYSIS {
            if !durable_submitter || !inputs.is_empty() || s.checkpoint.is_some() {
                return Err(Error::invalid(
                    "an analysis requires a durable principal and owns its pin and checkpoint",
                ));
            }
            // Inspect the predicate index outside the writer. stage_analysis
            // verifies this exact head and refuses a crossed boundary.
            let head = ds.head_commit();
            let snap = store.snapshot();
            if snap.commit != head.seq {
                return Err(Error::Conflict(
                    "analysis head changed during submission".into(),
                ));
            }
            let mut control = crate::task::Control::none();
            control.deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(5));
            let prep = Preparation::new(control, 64 << 20)?;
            let evaluated_ms = now_ms().max(head.timestamp_ms);
            let observation_expiry = sparkles_core::evidence::temporal::next_expiry(
                &snap,
                &def.graphs,
                evaluated_ms,
                &prep,
            )?;
            timing = Some(super::analysis::Timing {
                evaluated_ms,
                observation_expiry,
            });
            inputs.push(CommitRef {
                branch_id: store.branch_id(),
                seq: head.seq,
            });
        }
        self.collect_at(now_ms(), s.retry_of)?;
        let run = Uuid::new_v4();
        let held = !inputs.is_empty();
        if held {
            store
                .acquire_hold(OwnerKind::Jobs, run, &inputs)
                .map_err(|e| match e {
                    Error::HistoryGone(_) => Error::Conflict(
                        "an input commit is no longer retained, so the run cannot pin it".into(),
                    ),
                    e => e,
                })?;
            store.failpoint("jobs-held");
        }
        // The hold is taken for publication inside the commit, right before it
        // publishes, and kept in this thread's slot until the commit returns, so a
        // reconciliation that chose the hold as an orphan before this point cannot
        // release it under a run that then commits, and one that released it already
        // refuses the commit. The hook runs on this thread, inside `commit`.
        let release = HeldForPublication::mark();
        let hook = held.then(|| {
            let held_by = ds.clone();
            let inputs = inputs.clone();
            crate::guard::PublishHook::new(move || {
                let guard = held_by
                    .store()
                    .hold_publication(OwnerKind::Jobs, run, &inputs)?;
                HELD.with(|h| h.borrow_mut().push(guard));
                Ok(())
            })
        });
        let staged = self.stage_submission(
            Staging {
                refresh,
                predecessor: fence.predecessor,
                timing,
                s,
                caller,
                durable_submitter,
                def,
                payload: &payload,
                inputs: &inputs,
                digest: &digest,
                revision: &revision,
                op,
                run,
                operation_kind: s.operation_kind(),
            },
            hook,
        );
        let (t, state) = match staged {
            Ok(Staged::Ready(t, state)) => (*t, state),
            Ok(Staged::Replayed(r)) => {
                // the run this submission would have made is not recorded
                if held {
                    self.maybe_release_hold(run);
                }
                return Ok(r);
            }
            Err(e) => {
                // nothing was committed, so the hold under the new run is an orphan
                if held {
                    self.maybe_release_hold(run);
                }
                return Err(e);
            }
        };
        store.failpoint("jobs-before-commit");
        // Acquire the live authority fence only after the writer, and keep it
        // through publication. A refusal must release this submission's pin.
        let committed = match authorize() {
            Ok(_authority) => t.commit(),
            Err(e) => {
                drop(t);
                drop(release);
                if held {
                    self.maybe_release_hold(run);
                }
                return Err(e);
            }
        };
        // the publication guard goes first, since a release waits for every publication
        drop(release);
        let receipt = match committed {
            Ok(r) => r,
            Err(e) => {
                // A refusal wrote nothing, so the hold under the new run is an orphan. An
                // error whose outcome is uncertain keeps it, since the run may be
                // durable, and reconciliation decides later.
                if held && refused(&e) {
                    self.maybe_release_hold(run);
                }
                return Err(e);
            }
        };
        store.failpoint("jobs-committed");
        Ok(Submitted {
            run,
            version: 1,
            commit: receipt.commit.seq,
            replayed: false,
            state,
        })
    }

    pub(super) fn may_submit(def: &Definition, name: &str, caller: &Caller) -> Result<()> {
        if !def.enabled {
            return Err(Error::Conflict(format!(
                "definition {:?} is disabled",
                name
            )));
        }
        if !def.submitters.is_empty()
            && !def
                .submitters
                .iter()
                .any(|p| p == caller.principal.as_str())
        {
            return Err(Error::NotPermitted(format!(
                "{} may not submit runs of {:?}",
                caller.principal.as_str(),
                name
            )));
        }
        if def.kind == super::KIND_ANALYSIS {
            super::analysis::authorize(caller)?;
        }
        // A built-in run that reads the dataset reads it with the server's authority, so
        // its submitter reads every graph (spec F24, item 589).
        if def.kind == sparkles_core::jobs::KIND_CLASSIFY && caller.read.is_some() {
            return Err(Error::NotPermitted(format!(
                "{} does not read every graph, so it may not submit runs of {:?}, which classify the whole dataset",
                caller.principal.as_str(),
                name
            )));
        }
        // The server's worker publishes a built-in run's result with the server's
        // authority, so the submitter's own write view must protect no triple, as a
        // publication under such a view is refused.
        if caller.write.as_ref().is_some_and(|a| a.triples.is_some()) {
            return Err(Error::NotPermitted(format!(
                "{} writes under a view that protects triples, so it may not submit runs of {:?}",
                caller.principal.as_str(),
                name
            )));
        }
        // A submitter whose own grants do not reach a definition graph cannot have
        // work published there on its behalf (C26 §4.2).
        if let Some(access) = &caller.write {
            for g in &def.graphs {
                let term = Term::NamedNode(NamedNode::new_unchecked(g));
                if !access.writable(Some(&term)) {
                    return Err(crate::access::GraphAccess::refused(Some(&term)));
                }
            }
        }
        Ok(())
    }

    /// The checks of a run's payload that its kind makes: a `classify` payload must parse
    /// and read no definition graph, and needs a build with the `ontology` feature.
    /// Submissions, recurring jobs and their occurrences all make them.
    pub(super) fn check_kind(def: &Definition, payload: &serde_json::Value) -> Result<()> {
        if def.kind == super::KIND_ANALYSIS {
            super::analysis::Plan::parse(payload, def)?;
        }
        if def.kind == sparkles_core::jobs::KIND_CLASSIFY {
            #[cfg(feature = "ontology")]
            super::ClassifyPayload::parse(payload)?.check_graphs(def)?;
            #[cfg(not(feature = "ontology"))]
            {
                let _ = payload;
                return Err(Error::unsupported(
                    "a classify run needs a build with the `ontology` feature",
                ));
            }
        }
        Ok(())
    }

    /// Take the writer and stage the run of a submission, or answer a key that another
    /// submission recorded in the meantime. Nothing is committed.
    fn stage_submission<'s>(
        &'s self,
        st: Staging<'_>,
        hook: Option<crate::guard::PublishHook>,
    ) -> Result<Staged<'s>> {
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin_with(st.op, None, st.s.message.clone(), hook)?;
        // The definition the request was checked against must be the one the admitted
        // settings hold, or a change between the two reads could revoke the submitter,
        // disable the definition or shrink its bounds under a run that still commits.
        if settings.definitions.get(&st.s.definition) != Some(st.def) {
            return Err(Error::Conflict(format!(
                "definition {:?} changed while the submission was prepared; retry",
                st.s.definition
            )));
        }
        let mut l = Ledger::new(&base);
        if let Some(found) = l.operation(st.op)? {
            return self
                .replay(&mut l, found, st.digest, base.follows)
                .map(Staged::Replayed);
        }
        if let Some(id) = st.s.retry_of {
            let old = l.run_header(id)?.ok_or_else(|| not_found(id))?;
            // A retry's payload came from its predecessor. Bind both sides
            // under the writer even for directly constructed submissions.
            if old.kind == super::KIND_ANALYSIS || st.def.kind == super::KIND_ANALYSIS {
                if !super::analysis::owns(
                    &settings,
                    &old.definition,
                    old.principal.as_str(),
                    st.caller,
                ) || old.dataset_id != self.ds.dataset_id()
                    || old.branch_id != self.ds.store().branch_id()
                {
                    return Err(not_found(id));
                }
                if old.definition != st.s.definition
                    || old.kind != st.def.kind
                    || old.revision != st.revision
                    || old.payload_digest != digest_hex(st.payload.as_bytes())
                    || !matches!(old.state, State::Failed | State::Cancelled)
                {
                    return Err(Error::Conflict("incompatible analysis retry".into()));
                }
            }
        }
        let state = self.stage_new_run(&mut t, &settings, &mut l, st)?;
        Ok(Staged::Ready(Box::new(t), state))
    }

    pub(super) fn stage_new_run(
        &self,
        t: &mut WriteTxn<'_>,
        settings: &Settings,
        l: &mut Ledger<'_>,
        st: Staging<'_>,
    ) -> Result<State> {
        let ds = self.main()?;
        let store = ds.store();
        self.refuse_while_recovering(l, "a submission")?;
        {
            let index = self.index(l.state)?;
            let counts = index.counts.get(&st.caller.principal);
            if index.waiting >= settings.max_queued as usize
                || counts.is_some_and(|c| {
                    settings
                        .max_queued_per_principal
                        .is_some_and(|n| c.waiting >= n as usize)
                        || settings
                            .max_retained_per_principal
                            .is_some_and(|n| c.retained >= n as usize)
                })
            {
                return Err(managed(
                    ManagedErrorKind::JobsOverloaded,
                    "the dataset or submitting principal reached its job limit; no run was stored",
                ));
            }
        }
        let input = RunInput {
            payload: st.payload.to_string(),
            checkpoint: st.s.checkpoint.clone(),
            inputs: st.inputs.to_vec(),
        };
        // An explicit retry of a member of a restored set that awaits a decision joins
        // the set paused, so only the recovery route makes it eligible (spec C26 §7.3).
        let mut ch = Changes::default();
        let mut joins = None;
        if let Some(of) = st.s.retry_of
            && let Some(mut rec) = l.recovery()?
            && let Some(old) = l.run_header(of)?
            && (old.submitted_seq <= rec.checkpoint_seq || old.recovery == Some(rec.id))
        {
            rec.paused += 1;
            ch.recovery(Some(&rec));
            joins = Some(rec.id);
        }
        let state = if joins.is_some() {
            State::Paused
        } else {
            State::Queued
        };
        let stamp = t.control_stamp()?;
        if st.def.kind == super::KIND_ANALYSIS {
            self.stage_analysis(t, l.state, &st)?;
        }
        ch.operation(
            st.op,
            &Operation {
                run: st.run,
                request_digest: st.digest.to_string(),
                idempotency_key: st.s.idempotency_key.clone(),
                operation_kind: st.operation_kind.to_string(),
                principal: st.caller.principal.clone(),
                definition: st.s.definition.clone(),
                revision: st.revision.to_string(),
            },
        );
        ch.new_run(
            Run {
                id: st.run,
                definition: st.s.definition.clone(),
                revision: st.revision.to_string(),
                kind: st.def.kind.clone(),
                kind_version: st.def.version,
                principal: st.caller.principal.clone(),
                dataset_id: ds.dataset_id(),
                branch_id: store.branch_id(),
                payload_digest: digest_hex(st.payload.as_bytes()),
                submitted_ms: stamp.time_ms,
                submitted_commit: stamp.head,
                submitted_seq: stamp.seq,
                granted_graphs: Some(st.def.graphs.clone()),
                terminal_ms: None,
                delivery_authority: st.durable_submitter
                    && settings.profile == sparkles_core::jobs::DELIVERY_PROFILE,
                state,
                version: 1,
                attempts: 0,
                attempts_allowed: st.def.attempts,
                retry_horizon_ms: st.def.retry_horizon_ms,
                generation: 0,
                current_attempt: None,
                next_eligible_ms: None,
                reason: None,
                publication: None,
                retry_of: st.s.retry_of,
                operation: st.op,
                recovery: joins,
                payload: String::new(),
                checkpoint: None,
                inputs: Vec::new(),
            },
            &input,
        );
        ch.apply(t)?;
        // Admission is bounded by the size of the control state with every record the
        // submission stages, so that the memory it takes stays within the settings'
        // bound. A transition of an admitted run is never refused for it (spec C26 §7).
        if t.control_bytes()? > settings.max_control_bytes {
            return Err(managed(
                ManagedErrorKind::JobsOverloaded,
                format!(
                    "the job ledger would grow past the dataset's bound of {} bytes; no run was stored",
                    settings.max_control_bytes
                ),
            ));
        }
        Ok(state)
    }

    fn replay(
        &self,
        l: &mut Ledger<'_>,
        (run, recorded): (Uuid, String),
        digest: &str,
        head: u64,
    ) -> Result<Submitted> {
        if recorded != digest {
            return Err(managed(
                ManagedErrorKind::IdempotencyConflict,
                "the idempotency key was used before with another payload, checkpoint, input set or retried run",
            ));
        }
        let Some(run) = l.run(run)? else {
            return Err(Error::Corrupt(format!(
                "the submission operation names run {run}, which the ledger does not hold"
            )));
        };
        Ok(Submitted {
            run: run.id,
            version: run.version,
            commit: head,
            replayed: true,
            state: run.state,
        })
    }

    /// Claim one eligible run of the caller's permitted definitions, `definitions`
    /// restricting them further when it is not empty. Eligible runs are taken first
    /// submitted first. A run whose lease expired is first scheduled under its retry
    /// policy, like an interrupted attempt (spec C26 §4.2), and is claimed with a later
    /// generation once it is due. A waiting run whose horizon passed, and one whose
    /// attempts ran out, fails instead. Every such change commits with the claim.
    ///
    /// Runs of a built-in kind ([`builtin_kind`](sparkles_core::jobs::builtin_kind)) are
    /// never claimed here: only the server's own worker takes them, through
    /// [`claim_builtin`](Self::claim_builtin), so no external worker can publish their
    /// result.
    pub fn claim(&self, definitions: &[String], caller: &Caller) -> Result<Option<Claimed>> {
        self.claim_with_fence(definitions, caller, false, |_, _| Ok(Some(())))
    }

    /// Claim one eligible run of a built-in kind for the server's own worker, `caller`,
    /// as [`claim`](Self::claim) claims the other kinds.
    pub fn claim_builtin(
        &self,
        definitions: &[String],
        caller: &Caller,
    ) -> Result<Option<Claimed>> {
        self.claim_with_fence(definitions, caller, true, |_, _| Ok(Some(())))
    }

    /// Whether [`claim_builtin`](Self::claim_builtin) could change a run at `now_ms`
    /// without a commit of its own: a run of an enabled built-in definition of the run's
    /// revision is queued or due for a retry within the definition's concurrency, or a
    /// built-in run's retry passed its horizon or its lease expired, which the claim
    /// settles. It reads the ledger as the claim does, without the writer.
    pub fn builtin_waiting(&self, now_ms: i64) -> Result<bool> {
        let (settings, _) = self.enabled_settings()?;
        let builtin =
            |def: &Definition| def.enabled && sparkles_core::jobs::builtin_kind(&def.kind);
        if !settings.definitions.values().any(builtin) {
            return Ok(false);
        }
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        let mut index = self.index(&state)?;
        index.promote(now_ms);
        let mut leased = index.concurrency.clone();
        for (id, name) in index.expired() {
            if l.run_header(id)?
                .is_some_and(|r| sparkles_core::jobs::builtin_kind(&r.kind))
            {
                return Ok(true);
            }
            *leased.get_mut(name).unwrap() -= 1;
        }
        for (name, def) in settings.definitions.iter().filter(|(_, d)| builtin(d)) {
            for (_, id) in index.ready(name, now_ms) {
                if let Some(run) = l.run_header(id)?
                    && ((run.state == State::RetryWait && now_ms > run.retry_horizon())
                        || (claimable(def, &run, true)
                            && leased.get(name.as_str()).copied().unwrap_or(0) < def.concurrency))
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether a run of this revision is queued, leased or waiting to retry.
    pub fn waiting_at_revision(&self, definition: &str, revision: &str) -> Result<bool> {
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        for id in self.index(&state)?.active(definition) {
            if l.run_header(id)?.is_some_and(|r| r.revision == revision) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Expiry follows the accepted horizon even without a definition or worker.
    /// Claims and periodic collection both settle a bounded frame of overdue runs.
    pub(super) fn expire_retries(
        &self,
        index: &super::index::Index,
        ledger: &mut Ledger<'_>,
        now: i64,
        changes: &mut Changes,
        ended: &mut Vec<Uuid>,
    ) -> Result<usize> {
        let mut bytes = 0;
        for id in index.overdue(now) {
            if bytes >= FRAME_BUDGET {
                break;
            }
            let run = ledger
                .run_header(id)?
                .ok_or_else(|| Error::Corrupt("missing retry-wait run".into()))?;
            self.transition(
                changes,
                &run,
                State::Failed,
                None,
                Some("the retry horizon passed".into()),
            );
            bytes += staged_bytes(changes, &run, None);
            ended.push(id);
        }
        Ok(bytes)
    }

    /// Check shutdown and current authority under the writer. Returning None
    /// denies the submitter and fails the run. Shutdown returns an error instead.
    /// The last successful guard lives through the claim commit.
    pub fn claim_with_fence<G>(
        &self,
        definitions: &[String],
        caller: &Caller,
        builtin: bool,
        authorize: impl Fn(&NamedNode, &[String]) -> Result<Option<G>>,
    ) -> Result<Option<Claimed>> {
        self.claim_filtered(definitions, caller, builtin, None, None, authorize)
    }

    /// Check a dedicated worker's kind against the definition under the writer.
    /// A settings change after the dispatch probe cannot redirect its claim.
    pub fn claim_kind_with_fence<G>(
        &self,
        definitions: &[String],
        caller: &Caller,
        kind: &str,
        authorize: impl Fn(&NamedNode, &[String]) -> Result<Option<G>>,
    ) -> Result<Option<Claimed>> {
        self.claim_filtered(definitions, caller, false, Some(kind), None, authorize)
    }

    /// [`claim_kind_with_fence`](Self::claim_kind_with_fence) of the run `run` of
    /// `definition` alone, or `None` while that run is not ready. No other run is leased.
    pub fn claim_run_with_fence<G>(
        &self,
        run: Uuid,
        definition: &str,
        caller: &Caller,
        kind: &str,
        authorize: impl Fn(&NamedNode, &[String]) -> Result<Option<G>>,
    ) -> Result<Option<Claimed>> {
        self.claim_filtered(
            &[definition.to_owned()],
            caller,
            false,
            Some(kind),
            Some(run),
            authorize,
        )
    }

    fn claim_filtered<G>(
        &self,
        definitions: &[String],
        caller: &Caller,
        builtin: bool,
        kind: Option<&str>,
        only: Option<Uuid>,
        authorize: impl Fn(&NamedNode, &[String]) -> Result<Option<G>>,
    ) -> Result<Option<Claimed>> {
        // only the server's own worker runs a built-in kind
        if builtin && caller.principal.as_str() != sparkles_core::jobs::BUILTIN_WORKER {
            return Ok(None);
        }
        let ds = self.main()?;
        self.ensure_epoch()?;
        let _effects = self.runtime().effect_gate.read();
        let rt = self.runtime();
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, Some("jobs: claim".into()))?;
        let mut l = Ledger::new(&base);
        self.refuse_while_recovering(&mut l, "a claim")?;
        let now = now_ms();
        let mut index = self.index(&base)?;
        index.promote(now);
        let mut ch = Changes::default();
        let mut ended = Vec::new();
        let mut bytes = self.expire_retries(&index, &mut l, now, &mut ch, &mut ended)?;
        let mut leased = index.concurrency.clone();
        for (id, name) in index.expired() {
            if bytes >= FRAME_BUDGET {
                break;
            }
            *leased.get_mut(name).unwrap() -= 1;
            let run = l
                .run_header(id)?
                .ok_or_else(|| Error::Corrupt("missing leased run".into()))?;
            let attempt = run
                .current_attempt
                .map(|a| l.attempt(a))
                .transpose()?
                .flatten();
            if let Some(a) = &attempt
                && a.state == AttemptState::Active
            {
                ch.attempt(a).state = AttemptState::Expired;
            }
            let (state, next, reason) = after_failure(&run, now, true, None);
            let reason = reason.map_or_else(
                || "the lease expired".into(),
                |why| format!("the lease expired ({why})"),
            );
            self.transition(&mut ch, &run, state, next, Some(reason));
            bytes += staged_bytes(&mut ch, &run, attempt.as_ref());
            rt.revoke_through(id, run.version);
            if state.terminal() {
                ended.push(id);
            }
        }

        // Each queue is ordered by submission sequence, including promoted retries.
        // Compare just the first eligible run of each permitted definition.
        let denied = if builtin {
            "the submitter no longer reads every graph and writes the definition's graph"
        } else {
            "the submitter no longer has the definition's current write grants"
        };
        let mut chosen = None;
        for (name, def) in &settings.definitions {
            if !def.enabled
                || sparkles_core::jobs::builtin_kind(&def.kind) != builtin
                || kind.is_some_and(|k| k != def.kind)
                || (!definitions.is_empty() && !definitions.contains(name))
                || (!def.workers.is_empty()
                    && !def.workers.iter().any(|w| w == caller.principal.as_str()))
                || (def.kind == super::KIND_ANALYSIS && super::analysis::authorize(caller).is_err())
                || !writes(caller, &def.graphs)
            {
                continue;
            }
            let full = leased.get(name.as_str()).copied().unwrap_or(0) >= def.concurrency;
            let revision = def.revision();
            for (seq, id) in index.ready(name, now) {
                if bytes >= FRAME_BUDGET || chosen.is_some_and(|(best, _, _)| best <= seq) {
                    break;
                }
                if only.is_some_and(|only| only != id) {
                    continue;
                }
                let Some(run) = l.run_header(id)? else {
                    continue;
                };
                if run.revision != revision
                    || (run.state == State::RetryWait && now > run.retry_horizon())
                {
                    continue;
                }
                let reason = if run.attempts >= run.attempts_allowed {
                    Some(format!("{} attempts were exhausted", run.attempts_allowed))
                } else if full {
                    break;
                } else if !recorded_scope(&run, def)
                    || authorize(&run.principal, &def.graphs)?.is_none()
                {
                    Some(denied.into())
                } else {
                    chosen = Some((seq, id, def));
                    break;
                };
                self.transition(&mut ch, &run, State::Failed, None, reason);
                bytes += staged_bytes(&mut ch, &run, None);
                ended.push(id);
            }
        }
        drop(index);
        let Some((_, chosen, def)) = chosen else {
            if !ch.is_empty() {
                ch.apply(&mut t)?;
                t.commit()?;
                self.release_holds_of(&ended);
            }
            return Ok(None);
        };
        let run = l
            .run(chosen)?
            .ok_or_else(|| Error::Corrupt(format!("run {chosen} vanished under the writer")))?;
        ds.store().failpoint("jobs-before-claim-commit");
        let Some(authority) = authorize(&run.principal, &def.graphs)? else {
            self.transition(&mut ch, &run, State::Failed, None, Some(denied.into()));
            ended.push(run.id);
            ch.apply(&mut t)?;
            t.commit()?;
            self.release_holds_of(&ended);
            return Ok(None);
        };
        let attempt = Uuid::new_v4();
        let (token, verifier) = new_token();
        let generation = run.generation + 1;
        let number = run.attempts + 1;
        let expires = now.saturating_add(def.lease_ms as i64);
        let r = ch.run(&run);
        r.state = State::Leased;
        r.version = run.version + 1;
        r.generation = generation;
        r.attempts = number;
        r.current_attempt = Some(attempt);
        r.next_eligible_ms = None;
        ch.new_attempt(Attempt {
            id: attempt,
            run: run.id,
            worker: caller.principal.clone(),
            number,
            generation,
            epoch: rt.epoch(),
            verifier,
            claimed_ms: now,
            lease_expires_ms: expires,
            state: AttemptState::Active,
            diagnostic: None,
        });
        ch.apply(&mut t)?;
        // The monotonic deadline exists before the commit publishes, while this
        // transaction still holds the writer, so no claim can read the new attempt
        // without its deadline and take it over as expired.
        let grant = rt.grant(run.id, run.version + 1, def.lease_ms);
        t.commit()?;
        grant.keep();
        drop(authority);
        ds.store().failpoint("jobs-claim-committed");
        self.release_holds_of(&ended);
        let payload: serde_json::Value = serde_json::from_str(&run.payload).map_err(|e| {
            Error::Corrupt(format!("the payload of run {} is not JSON: {e}", run.id))
        })?;
        Ok(Some(Claimed {
            run: run.id,
            attempt,
            number,
            generation,
            version: run.version + 1,
            token,
            lease_expires_ms: expires,
            definition: run.definition,
            kind: run.kind,
            kind_version: run.kind_version,
            payload,
            checkpoint: run.checkpoint,
            inputs: run.inputs,
            graphs: def.graphs.clone(),
        }))
    }

    /// The run, its active attempt and its definition when `token` is the live lease of
    /// `run` held by the caller and the definition still admits the run and the worker,
    /// or `lease-lost`. A definition that was removed, disabled or edited since the
    /// claim, or that no longer lists the worker, fences the lease like an expiry (spec
    /// C26 §4.2 and §4.3).
    fn check_lease(
        &self,
        l: &mut Ledger<'_>,
        settings: &Settings,
        run: Uuid,
        token: &str,
        caller: &Caller,
    ) -> Result<(Run, Attempt, Definition)> {
        let rt = self.runtime();
        let Some(run) = l.run(run)? else {
            return Err(not_found(run));
        };
        // A caller that is not an administrator, the submitter or a worker of one of the
        // run's attempts learns nothing: an invisible run answers as an unknown one. The
        // worker of a superseded attempt still learns that its lease is lost.
        if (run.kind == super::KIND_ANALYSIS
            && !super::analysis::owns(settings, &run.definition, run.principal.as_str(), caller))
            || !Self::may_act_on(l, &run, caller)?
        {
            return Err(not_found(run.id));
        }
        if run.state != State::Leased {
            return Err(lease_lost(&format!("the run is {}", run.state.as_str())));
        }
        let Some(attempt) = run.current_attempt.and_then(|a| l.attempt(a).transpose()) else {
            return Err(lease_lost("the run has no active attempt"));
        };
        let attempt = attempt?;
        if attempt.run != run.id {
            return Err(Error::Corrupt(format!(
                "attempt {} names run {}, not run {}; dispatch is refused",
                attempt.id, attempt.run, run.id
            )));
        }
        if attempt.state != AttemptState::Active {
            return Err(lease_lost(&format!(
                "the attempt is {}",
                attempt.state.as_str()
            )));
        }
        if !token_matches(token, &attempt.verifier) || attempt.generation != run.generation {
            return Err(lease_lost("the token does not match the current attempt"));
        }
        if attempt.epoch != rt.epoch() {
            return Err(lease_lost("the lease was granted by an earlier process"));
        }
        if attempt.worker != caller.principal {
            return Err(lease_lost("the lease belongs to another worker"));
        }
        if rt.lease_expired(run.id, run.version) {
            return Err(lease_lost("the lease expired"));
        }
        let Some(def) = settings.definitions.get(&run.definition) else {
            return Err(lease_lost("the definition is no longer registered"));
        };
        if !def.enabled {
            return Err(lease_lost("the definition is disabled"));
        }
        if def.revision() != run.revision {
            return Err(lease_lost(
                "the definition changed since the run was accepted",
            ));
        }
        if !def.workers.is_empty() && !def.workers.iter().any(|w| w == caller.principal.as_str()) {
            return Err(lease_lost("the definition no longer admits the worker"));
        }
        Ok((run, attempt, def.clone()))
    }

    /// Whether `caller` may learn the state of `run` through a lease operation.
    fn may_act_on(l: &mut Ledger<'_>, run: &Run, caller: &Caller) -> Result<bool> {
        Ok(caller.admin
            || run.principal == caller.principal
            || l.worked_on(run.id, &caller.principal)?)
    }

    fn expect_version(run: &Run, expected: Option<u64>) -> Result<()> {
        if let Some(v) = expected
            && v != run.version
        {
            return Err(Error::PreconditionFailed(format!(
                "the run is at version {}, not {v}",
                run.version
            )));
        }
        Ok(())
    }

    /// Renew the lease of `run` by `extend_ms`, at most the definition's largest
    /// extension and by its lease length when `None`.
    pub fn renew(
        &self,
        run: Uuid,
        token: &str,
        extend_ms: Option<u64>,
        expected_version: Option<u64>,
        caller: &Caller,
    ) -> Result<Renewed> {
        self.ensure_epoch()?;
        let _effects = self.runtime().effect_gate.read();
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, Some("jobs: renew".into()))?;
        let mut l = Ledger::new(&base);
        self.refuse_while_recovering(&mut l, "a renewal")?;
        let (run, attempt, def) = self.check_lease(&mut l, &settings, run, token, caller)?;
        Self::expect_version(&run, expected_version)?;
        let extend = extend_ms
            .unwrap_or(def.lease_ms)
            .min(def.max_lease_extension_ms)
            .max(1);
        let now = now_ms();
        let expires = now.saturating_add(extend as i64);
        let mut ch = Changes::default();
        ch.attempt(&attempt).lease_expires_ms = expires;
        ch.run(&run).version = run.version + 1;
        ch.apply(&mut t)?;
        // The new deadline counts only once this commit's version is the committed one,
        // and one that does not commit leaves the committed deadline as it was.
        let grant = self.runtime().grant(run.id, run.version + 1, extend);
        let committed = t.commit();
        #[cfg(test)]
        self.runtime().after_commit();
        committed?;
        grant.keep();
        Ok(Renewed {
            run: run.id,
            version: run.version + 1,
            lease_expires_ms: expires,
        })
    }

    /// Check, without writing, what [`renew`](Self::renew) checks: that `caller` holds the
    /// live lease of `run` under `token`, at version `expected_version` when it is given.
    /// It reads the published ledger only, so a worker can run it inside a commit of
    /// this dataset, where a renewal would wait for that commit's own writer.
    pub fn check_lease_live(
        &self,
        run: Uuid,
        token: &str,
        expected_version: Option<u64>,
        caller: &Caller,
    ) -> Result<()> {
        let settings = self.settings()?.settings;
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        let (run, _, _) = self.check_lease(&mut l, &settings, run, token, caller)?;
        Self::expect_version(&run, expected_version)
    }

    /// Publish the typed result of `run` under its lease: the business quads, the
    /// publication record, the checkpoint and the completion state in one commit. A
    /// repeated operation id with the same digest returns the original receipt, even
    /// after the lease expired, and a different digest is `publication-conflict`.
    pub fn publish(
        &self,
        run_id: Uuid,
        token: &str,
        p: &Publication,
        caller: &Caller,
    ) -> Result<Published> {
        self.publish_with_delivery_grants(run_id, token, p, caller, &super::DeliveryReadAccess::All)
    }

    /// Publish with additional query grants for the event's graph footprint.
    pub fn publish_with_delivery_grants(
        &self,
        run_id: Uuid,
        token: &str,
        p: &Publication,
        caller: &Caller,
        read: &super::DeliveryReadAccess,
    ) -> Result<Published> {
        self.publish_with_delivery_fence(run_id, token, p, caller, read, |_| Ok(()))
    }

    /// Recheck the request's authority before answering a replay or, under the
    /// writer, before committing. The returned guard is held through commit.
    /// For every new publication, the fence also receives the recorded
    /// submitter and the graph footprint to authorize. The check must resolve
    /// grants in process and must not take the dataset writer or perform I/O.
    pub fn publish_with_delivery_fence<G>(
        &self,
        run_id: Uuid,
        token: &str,
        p: &Publication,
        caller: &Caller,
        read: &super::DeliveryReadAccess,
        authorize: impl Fn(Option<(&NamedNode, &[String])>) -> Result<G>,
    ) -> Result<Published> {
        self.publish_inner(run_id, token, p, caller, read, authorize, None)
    }

    /// A classification keeps one preparation across its output, digest and
    /// every attempt to apply the difference. Ordinary publications have none.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn publish_inner<G>(
        &self,
        run_id: Uuid,
        token: &str,
        p: &Publication,
        caller: &Caller,
        read: &super::DeliveryReadAccess,
        authorize: impl Fn(Option<(&NamedNode, &[String])>) -> Result<G>,
        preparation: Option<&Preparation>,
    ) -> Result<Published> {
        let ds = self.main()?;
        // The first operation after a reopen recovers the ledger, which waits for the
        // writer before the publication itself does.
        let stop = WriteOptions {
            cancel: p.stop.clone(),
            deadline: p.deadline,
            ..Default::default()
        };
        self.recover_under(&stop)?;
        let _effects = wait_under(&stop, |time| self.runtime().effect_gate.try_read_for(time))?;
        let digest = match preparation {
            Some(prep) => p.classification_digest(prep)?,
            None => p.digest(),
        };
        {
            let state = self.published()?;
            let mut l = Ledger::new(&state);
            if let Some(found) = l.publication(p.operation)? {
                let _authority = authorize(None)?;
                return self.replay_publication(&mut l, &found, run_id, token, caller, &digest);
            }
        }
        // A concurrent write to this graph invalidates the prepared difference.
        // Drop the writer before retrying. Unrelated writes need no new scan.
        let mut attempts = 0;
        let (
            Begun {
                mut t,
                settings,
                base,
            },
            replacement,
        ) = loop {
            let replacement = if p.replace.is_empty() {
                None
            } else {
                // Check the live ledger between attempts even when the lease
                // watcher has not polled since the last graph change.
                let (settings, _) = self.enabled_settings()?;
                let state = self.published()?;
                let (_, _, def) =
                    self.check_lease(&mut Ledger::new(&state), &settings, run_id, token, caller)?;
                if attempts == MAX_REPLACEMENT_ATTEMPTS {
                    return Err(Error::Conflict(
                        "the classification graph changed repeatedly during publication".into(),
                    ));
                }
                attempts += 1;
                Some(Replacement::prepare(
                    ds.store().snapshot(),
                    p,
                    def.max_output_quads,
                    preparation.ok_or_else(|| {
                        Error::invalid("classification replacement needs worker controls")
                    })?,
                )?)
            };
            ds.store().failpoint("jobs-before-publish-writer");
            let begun = self.begin_cancellable(
                p.operation,
                caller.write.clone(),
                p.message.clone(),
                None,
                p.stop.clone(),
                p.deadline,
            )?;
            if replacement
                .as_ref()
                .is_none_or(|r| r.current(begun.t.base()))
            {
                break (begun, replacement);
            }
        };
        let mut l = Ledger::new(&base);
        if let Some(found) = l.publication(p.operation)? {
            let _authority = authorize(None)?;
            return self.replay_publication(&mut l, &found, run_id, token, caller, &digest);
        }
        self.refuse_while_recovering(&mut l, "a publication")?;
        let (run, attempt, def) = self.check_lease(&mut l, &settings, run_id, token, caller)?;
        Self::expect_version(&run, p.expected_version)?;
        if !recorded_scope(&run, &def) || !writes(caller, &def.graphs) {
            return Err(Error::NotPermitted(
                "the worker and submitter must both write the definition graphs".into(),
            ));
        }
        if !p.deliveries.is_empty()
            && (!run.delivery_authority
                || !read.allows(&def.graphs)
                || caller
                    .write
                    .as_ref()
                    .is_some_and(|view| def.graphs.iter().any(|graph| !view.writable_iri(graph))))
        {
            return Err(Error::NotPermitted(
                "the submission or publisher cannot authorize the delivery footprint".into(),
            ));
        }
        let analysis_hold = match (&p.analysis, def.kind.as_str()) {
            (Some(candidate), super::KIND_ANALYSIS) => {
                super::analysis::authorize(caller)?;
                Some(self.stage_assessment(&mut t, &base, &run, candidate)?)
            }
            (None, super::KIND_ANALYSIS) | (Some(_), _) => {
                return Err(Error::invalid(
                    "analysis publication requires the typed recomputation result",
                ));
            }
            _ => None,
        };
        let bound = def.max_output_quads;
        let past_bound = |count: u64| {
            Error::invalid(format!(
                "the result holds {count} quads, more than the definition's {bound}"
            ))
        };
        // A replacement's bound counts the quads it changes, under the writer below.
        let count = (p.insert.len() as u64).saturating_add(p.delete.len() as u64);
        if p.replace.is_empty() && count > bound {
            return Err(past_bound(count));
        }
        if !p.replace.is_empty() && !sparkles_core::jobs::builtin_kind(&def.kind) {
            return Err(Error::invalid(
                "only the server's worker replaces a graph's content",
            ));
        }
        if caller.write.as_ref().is_some_and(|a| a.triples.is_some()) {
            return Err(Error::NotPermitted(
                "a publication under a view that protects triples is not supported; the worker needs graph-level grants".into(),
            ));
        }
        {
            let registry = ds.store().managed_snapshot()?;
            let graphs = replacement
                .is_none()
                .then_some(p)
                .into_iter()
                .flat_map(|p| p.insert.iter().chain(&p.delete))
                .map(|q| match &q.graph_name {
                    GraphName::NamedNode(g) => Ok(g),
                    _ => Err(Error::invalid(
                        "a publication's quads lie in named graphs of the definition",
                    )),
                })
                .chain(replacement.iter().map(|r| Ok(&r.graph)));
            for g in graphs {
                let g = g?;
                if !def.graphs.iter().any(|d| d == g.as_str()) {
                    return Err(Error::NotPermitted(format!(
                        "graph <{}> is not among the definition's graphs",
                        g.as_str()
                    )));
                }
                if registry
                    .as_ref()
                    .is_some_and(|r| r.graphs.owner_of(g.as_str()).is_some())
                {
                    return Err(managed(
                        ManagedErrorKind::Protected,
                        format!(
                            "graph <{}> is managed by a profile; a publication cannot write it",
                            g.as_str()
                        ),
                    ));
                }
                if let Some(access) = &caller.write {
                    let term = Term::NamedNode(g.clone());
                    if !access.writable(Some(&term)) {
                        return Err(crate::access::GraphAccess::refused(Some(&term)));
                    }
                }
            }
        }
        let mut labels = std::collections::HashMap::new();
        let (inserted, deleted) = if let Some(replacement) = replacement {
            replacement.apply(&mut t, bound)?
        } else {
            for q in &p.delete {
                let ids = t.encode_quad(q, &mut labels)?;
                t.delete(ids)?;
            }
            for q in &p.insert {
                let ids = t.encode_quad(q, &mut labels)?;
                t.insert(ids)?;
            }
            (p.insert.len() as u64, p.delete.len() as u64)
        };
        // A result that changes no quad makes no commit: its record names the head it
        // follows, and its receipt says no commit was made (spec C26 §4.3).
        let stamp = t.control_stamp()?;
        let mut ch = Changes::default();
        ch.publication(&PublicationRecord {
            id: p.operation,
            run: run.id,
            attempt: attempt.id,
            digest: digest.clone(),
            commit: stamp.commit.unwrap_or(stamp.head),
            committed: stamp.commit.is_some(),
            inserted,
            deleted,
            checkpoint: p.checkpoint.clone(),
            published_ms: stamp.time_ms,
        });
        self.transition(&mut ch, &run, State::Succeeded, None, None);
        ch.run(&run).publication = Some(p.operation);
        ch.attempt(&attempt).state = AttemptState::Published;
        ch.apply(&mut t)?;
        super::outbox::stage(
            &mut t,
            &base,
            &settings,
            &run,
            &attempt,
            p.operation,
            &p.deliveries,
        )?;
        ds.store().failpoint("jobs-before-publish-commit");
        let footprint = Some((&run.principal, def.graphs.as_slice()));
        let authority = authorize(footprint)?;
        if let Some(candidate) = &p.analysis {
            if self.runtime().lease_expired(run.id, run.version) {
                return Err(lease_lost("the analysis lease expired before publication"));
            }
            candidate.check_clock()?;
            if t.control_bytes()? > settings.max_control_bytes {
                return Err(managed(
                    ManagedErrorKind::JobsOverloaded,
                    "analysis exceeds the control budget",
                ));
            }
        }
        let receipt = t.commit()?;
        drop(analysis_hold);
        drop(authority);
        ds.store().failpoint("jobs-published");
        self.runtime().revoke_through(run.id, run.version + 1);
        if !run.inputs.is_empty() {
            self.release_hold_under(run.id, &stop);
        }
        Ok(Published {
            run: run.id,
            publication: p.operation,
            commit: receipt.commit.seq,
            committed: receipt.committed,
            version: run.version + 1,
            inserted,
            deleted,
            replayed: false,
        })
    }

    /// The original receipt of a completed publication, for the worker that made it:
    /// the operation must belong to `run_id` and `token` must be the token of the
    /// attempt that published, even when its lease has since ended. Anyone else gets
    /// `lease-lost`, so an operation id alone discloses nothing.
    fn replay_publication(
        &self,
        l: &mut Ledger<'_>,
        found: &ledger::PublicationRecord,
        run_id: Uuid,
        token: &str,
        caller: &Caller,
        digest: &str,
    ) -> Result<Published> {
        let run = l.run_header(run_id)?;
        if let Some(run) = &run
            && run.kind == super::KIND_ANALYSIS
            && !self.visible(run, None, caller, &mut None)?
        {
            return Err(not_found(run_id));
        }
        let attempt = l.attempt(found.attempt)?;
        let owner = attempt.as_ref().is_some_and(|a| {
            found.run == run_id
                && a.run == run_id
                && a.worker == caller.principal
                && token_matches(token, &a.verifier)
        });
        if !owner {
            // the run's own workers and submitter learn that the token is wrong, anyone
            // else that nothing is known
            let visible = match run {
                Some(run) => Self::may_act_on(l, &run, caller)?,
                None => false,
            };
            return Err(if visible {
                lease_lost("the token does not match the attempt that published")
            } else {
                not_found(run_id)
            });
        }
        if found.digest != digest {
            return Err(managed(
                ManagedErrorKind::PublicationConflict,
                "the publication operation id was completed before with another result",
            ));
        }
        let version = run.map_or(0, |r| r.version);
        Ok(Published {
            run: found.run,
            publication: found.id,
            commit: found.commit,
            committed: found.committed,
            version,
            inserted: found.inserted,
            deleted: found.deleted,
            replayed: true,
        })
    }

    /// Record a typed failure of the attempt under its lease. A transient failure
    /// enters `retry-wait` with exponential backoff within the attempts and the
    /// horizon, and any other failure ends the run.
    pub fn fail(
        &self,
        run_id: Uuid,
        token: &str,
        f: &Failure,
        expected_version: Option<u64>,
        caller: &Caller,
    ) -> Result<RunView> {
        self.ensure_epoch()?;
        let _effects = self.runtime().effect_gate.read();
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, Some("jobs: failure".into()))?;
        let mut l = Ledger::new(&base);
        self.refuse_while_recovering(&mut l, "a failure")?;
        let (run, attempt, _def) = self.check_lease(&mut l, &settings, run_id, token, caller)?;
        Self::expect_version(&run, expected_version)?;
        let now = now_ms();
        let (state, next, why) = after_failure(&run, now, f.transient, f.retry_after_ms);
        let diagnostic = ledger::redacted(&f.reason);
        let mut ch = Changes::default();
        let a = ch.attempt(&attempt);
        a.state = AttemptState::Failed;
        a.diagnostic = (!diagnostic.is_empty()).then(|| diagnostic.clone());
        let reason = match (&why, diagnostic.is_empty()) {
            (Some(w), false) => Some(format!("{diagnostic} ({w})")),
            (Some(w), true) => Some(w.clone()),
            (None, false) => Some(diagnostic.clone()),
            (None, true) => Some(String::new()),
        };
        self.transition(&mut ch, &run, state, next, reason);
        ch.apply(&mut t)?;
        t.commit()?;
        #[cfg(test)]
        self.runtime().after_commit();
        self.runtime().revoke_through(run.id, run.version + 1);
        if state.terminal() && !run.inputs.is_empty() {
            self.maybe_release_hold(run.id);
        }
        self.get(run.id, caller)?.ok_or_else(|| not_found(run.id))
    }

    /// Durably cancel `run`: fence its active attempt and end the run. Work already
    /// committed stays committed, and an external request already sent may still take
    /// effect. The submitter or an administrator may cancel. Without inspection
    /// rights the receipt carries only the run ID and cancelled state. Other
    /// required fields are empty, zero or the nil UUID.
    pub fn cancel(&self, run_id: Uuid, caller: &Caller) -> Result<RunView> {
        self.ensure_epoch()?;
        let _effects = self.runtime().effect_gate.read();
        let Begun {
            mut t,
            settings,
            base,
        } = self.begin(Uuid::new_v4(), None, Some("jobs: cancel".into()))?;
        let mut l = Ledger::new(&base);
        let Some(run) = l.run(run_id)? else {
            return Err(not_found(run_id));
        };
        // Cancellation authority survives changes to the definition, access
        // grants and dataset identity. Only the response depends on visibility.
        if !caller.admin && run.principal != caller.principal {
            return Err(not_found(run_id));
        }
        let inspect = self.visible(&run, None, caller, &mut Some(settings))?;
        if run.state.terminal() {
            return Err(Error::Conflict(if inspect {
                format!(
                    "run {run_id} is {} and cannot be cancelled",
                    run.state.as_str()
                )
            } else {
                format!("run {run_id} cannot be cancelled")
            }));
        }
        let mut ch = Changes::default();
        let mut attempt = run
            .current_attempt
            .map(|id| l.attempt(id))
            .transpose()?
            .flatten();
        if let Some(a) = &mut attempt
            && a.state == AttemptState::Active
        {
            a.state = AttemptState::Cancelled;
            ch.attempt(a);
        }
        let uncertain = run.state == State::Leased;
        self.transition(
            &mut ch,
            &run,
            State::Cancelled,
            None,
            Some(if uncertain {
                format!(
                    "cancelled by {} while leased; an external request already sent may still take effect",
                    caller.principal.as_str()
                )
            } else {
                format!("cancelled by {}", caller.principal.as_str())
            }),
        );
        // A cancelled member of a restored set leaves the paused runs, and the recovery
        // stays, so that a retry of any member still waits for a decision (spec C26
        // §7.3).
        if run.state == State::Paused
            && let Some(mut rec) = l.recovery()?
            && run.recovery == Some(rec.id)
        {
            rec.cancelled += 1;
            ch.recovery(Some(&rec));
        }
        // Build the receipt from the exact transition being committed. A
        // subsequent inspection can legitimately report this run as unknown.
        let receipt = if inspect {
            ch.run(&run).view(attempt.as_ref(), None)
        } else {
            RunView::cancellation_receipt(run_id)
        };
        ch.apply(&mut t)?;
        t.commit()?;
        self.runtime().revoke_through(run.id, run.version + 1);
        if !run.inputs.is_empty() {
            self.maybe_release_hold(run.id);
        }
        Ok(receipt)
    }

    /// Create a new run from a failed or cancelled one, with its payload, checkpoint and
    /// inputs, under a new idempotency key. The old run stays as evidence.
    pub fn retry(&self, run_id: Uuid, idempotency_key: &str, caller: &Caller) -> Result<Submitted> {
        self.retry_with_delivery_authority(run_id, idempotency_key, caller, true)
    }

    /// Retry with the acting credential's delivery authority for the new run.
    pub fn retry_with_delivery_authority(
        &self,
        run_id: Uuid,
        idempotency_key: &str,
        caller: &Caller,
        durable_submitter: bool,
    ) -> Result<Submitted> {
        let Some(view) = self.get(run_id, caller)? else {
            return Err(not_found(run_id));
        };
        if !matches!(view.state, State::Failed | State::Cancelled) {
            return Err(Error::Conflict(format!(
                "run {run_id} is {}; only a failed or cancelled run is retried",
                view.state.as_str()
            )));
        }
        let payload = {
            let state = self.published()?;
            let mut l = Ledger::new(&state);
            let run = l.run(run_id)?.ok_or_else(|| not_found(run_id))?;
            serde_json::from_str(&run.payload).map_err(|e| {
                Error::Corrupt(format!("the payload of run {run_id} is not JSON: {e}"))
            })?
        };
        let fence = SubmissionFence {
            revision: (view.kind == super::KIND_ANALYSIS).then(|| view.revision.clone()),
            predecessor: None,
        };
        self.submit_checked(
            &Submission {
                definition: view.definition,
                payload,
                idempotency_key: idempotency_key.into(),
                checkpoint: view.checkpoint,
                inputs: if view.kind == super::KIND_ANALYSIS {
                    Vec::new()
                } else {
                    view.inputs
                },
                message: Some(format!("jobs: retry of {run_id}")),
                retry_of: Some(run_id),
            },
            caller,
            durable_submitter,
            &fence,
            None,
            || Ok(()),
        )
    }

    /// The redacted state of `run`, `None` when it is unknown or not visible to the
    /// caller.
    pub fn get(&self, run_id: Uuid, caller: &Caller) -> Result<Option<RunView>> {
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        let Some(run) = l.run(run_id)? else {
            return Ok(None);
        };
        let attempt = match run.current_attempt {
            Some(a) => l.attempt(a)?,
            None => None,
        };
        if !self.visible(&run, attempt.as_ref(), caller, &mut None)? {
            return Ok(None);
        }
        let publication = match run.publication {
            Some(p) => l.publication(p)?,
            None => None,
        };
        Ok(Some(run.view(attempt.as_ref(), publication.as_ref())))
    }

    /// The write-once source checkpoint recorded when `run_id` was submitted, for callers
    /// permitted to inspect the run.
    #[doc(hidden)]
    pub fn run_input_checkpoint(&self, run_id: Uuid, caller: &Caller) -> Result<Option<String>> {
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        let Some(run) = l.run_header(run_id)? else {
            return Ok(None);
        };
        let attempt = match run.current_attempt {
            Some(a) => l.attempt(a)?,
            None => None,
        };
        if !self.visible(&run, attempt.as_ref(), caller, &mut None)? {
            return Ok(None);
        }
        l.run_input_checkpoint(run_id)
    }

    /// An ordinary payload is visible to an administrator or its submitter.
    /// An analysis plan requires the current unrestricted owner. Unknown and
    /// invisible runs both return `None`.
    pub fn payload(&self, run_id: Uuid, caller: &Caller) -> Result<Option<serde_json::Value>> {
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        let Some(run) = l.run(run_id)? else {
            return Ok(None);
        };
        if !self.visible(&run, None, caller, &mut None)? {
            return Ok(None);
        }
        serde_json::from_str(&run.payload)
            .map(Some)
            .map_err(|e| Error::Corrupt(format!("the payload of run {run_id} is not JSON: {e}")))
    }

    /// The first page of visible runs, newest submission first.
    pub fn list(&self, filter: &ListFilter, caller: &Caller) -> Result<Vec<RunView>> {
        Ok(self.list_page(filter, caller, None)?.runs)
    }

    /// Continue below the last visible submission. The cursor survives deletion
    /// of that run. Every page rechecks visibility against its committed state.
    pub fn list_page(
        &self,
        filter: &ListFilter,
        caller: &Caller,
        cursor: Option<u64>,
    ) -> Result<RunPage> {
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        let limit = filter
            .limit
            .unwrap_or(DEFAULT_LIST_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);
        let mut page = RunPage {
            runs: Vec::new(),
            next_cursor: None,
        };
        let mut previous = None;
        let mut settings = None;
        let index = self.index(&state)?;
        let ordered = if filter.state == Some(State::Queued) {
            &index.queued
        } else {
            &index.newest
        };
        for &(seq, id) in ordered
            .range(..(cursor.unwrap_or(u64::MAX), Uuid::nil()))
            .rev()
        {
            let Some(header) = l.run_header(id)? else {
                continue;
            };
            if filter.state.is_some_and(|s| s != header.state)
                || filter
                    .definition
                    .as_ref()
                    .is_some_and(|d| d != &header.definition)
            {
                continue;
            }
            let attempt = header
                .current_attempt
                .map(|a| l.attempt(a))
                .transpose()?
                .flatten();
            if !self.visible(&header, attempt.as_ref(), caller, &mut settings)? {
                continue;
            }
            if page.runs.len() == limit {
                page.next_cursor = previous;
                break;
            }
            let run = l.run(id)?.ok_or_else(|| not_found(id))?;
            let publication = run
                .publication
                .map(|p| l.publication(p))
                .transpose()?
                .flatten();
            page.runs
                .push(run.view(attempt.as_ref(), publication.as_ref()));
            previous = Some(seq);
        }
        Ok(page)
    }

    /// Whether a run of `definitions` is ready for `caller` to claim: queued, due to
    /// retry, or holding an expired lease, under a current revision of a definition the
    /// caller may work. It reads run headers only, from the index and
    /// writes nothing, so a dispatcher can ask it often.
    pub fn has_due(&self, definitions: &[String], caller: &Caller) -> Result<bool> {
        let settings = self.settings()?.settings;
        let revisions: std::collections::HashMap<&str, String> = settings
            .definitions
            .iter()
            .filter(|(name, def)| {
                def.enabled
                    && definitions.iter().any(|d| d == *name)
                    && (def.workers.is_empty()
                        || def.workers.iter().any(|w| w == caller.principal.as_str()))
            })
            .map(|(name, def)| (name.as_str(), def.revision()))
            .collect();
        if revisions.is_empty() {
            return Ok(false);
        }
        let state = self.published()?;
        let mut l = Ledger::new(&state);
        let now = now_ms();
        let mut index = self.index(&state)?;
        index.promote(now);
        for (_, name) in index.expired() {
            if revisions.contains_key(name) {
                return Ok(true);
            }
        }
        for (name, revision) in revisions {
            for (_, id) in index.ready(name, now) {
                if l.run_header(id)?
                    .is_some_and(|run| run.revision == revision)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Release the source holds of runs that no longer exist or are terminal and were
    /// last acquired at least `grace_ms` ago, such as a hold left by a crash between the
    /// hold and the submission commit. Returns the released hold ids.
    pub fn reconcile_holds(&self, grace_ms: i64) -> Result<Vec<Uuid>> {
        let ds = self.main()?;
        // Each question reads the committed head of its moment: the store asks again
        // under the lock every publication takes, and that answer must see a run whose
        // commit published after the first question.
        ds.store()
            .reconcile_holds(OwnerKind::Jobs, grace_ms, &mut |hold| {
                let state = ds.store().control_state().unwrap_or_default();
                let mut l = Ledger::new(&state);
                Ok(l.run_header(hold.id)?.is_some_and(|r| !r.state.terminal()))
            })
    }

    /// A page resolves its analysis settings once, and only if needed. Check
    /// before pagination so a hidden run cannot affect the returned cursor.
    fn visible(
        &self,
        run: &Run,
        attempt: Option<&Attempt>,
        caller: &Caller,
        settings: &mut Option<Settings>,
    ) -> Result<bool> {
        if run.kind != super::KIND_ANALYSIS {
            return Ok(caller.admin
                || run.principal == caller.principal
                || attempt.is_some_and(|a| a.worker == caller.principal));
        }
        if run.dataset_id != self.ds.dataset_id() || run.branch_id != self.ds.store().branch_id() {
            return Ok(false);
        }
        let settings = match settings {
            Some(s) => s,
            None => settings.insert(self.settings()?.settings),
        };
        Ok(super::analysis::owns(
            settings,
            &run.definition,
            run.principal.as_str(),
            caller,
        ))
    }
}

#[cfg(all(test, feature = "ontology"))]
#[test]
fn classification_difference_is_invalidated_only_by_its_own_graph_or_generation() {
    let ds = crate::Dataset::memory();
    let mut publication = Publication::new(Uuid::new_v4());
    publication.replace.push("urn:taxonomy".into());
    let prep = Preparation::for_request(&Default::default()).unwrap();
    let difference = Replacement::prepare(ds.store().snapshot(), &publication, 1, &prep).unwrap();
    ds.update("INSERT DATA { GRAPH <urn:other> { <urn:a> <urn:p> <urn:b> } }")
        .unwrap();
    assert!(difference.current(&ds.store().snapshot()));
    ds.update("INSERT DATA { GRAPH <urn:taxonomy> { <urn:a> <urn:p> <urn:b> } }")
        .unwrap();
    assert!(!difference.current(&ds.store().snapshot()));
    let refreshed = Replacement::prepare(ds.store().snapshot(), &publication, 1, &prep).unwrap();
    assert_eq!(refreshed.delete.len(), 1);
    assert!(Replacement::prepare(ds.store().snapshot(), &publication, 0, &prep).is_err());
    ds.store().compact().unwrap();
    assert!(!refreshed.current(&ds.store().snapshot()));
}

#[cfg(all(test, feature = "ontology"))]
#[test]
fn classification_difference_admits_large_unchanged_graph_and_releases_credit() {
    let ds = crate::Dataset::memory();
    let mut p = Publication::new(Uuid::new_v4());
    p.replace.push("urn:taxonomy".into());
    let mut body = String::from("INSERT DATA { GRAPH <urn:taxonomy> {");
    for i in 0..1024 {
        body.push_str(&format!("<urn:{i}> <urn:p> <urn:o> . "));
        p.insert.push(Quad::new(
            NamedNode::new_unchecked(format!("urn:{i}")),
            NamedNode::new_unchecked("urn:p"),
            NamedNode::new_unchecked("urn:o"),
            NamedNode::new_unchecked("urn:taxonomy"),
        ));
    }
    body.push_str("} }");
    ds.update(&body).unwrap();
    let snap = ds.store().snapshot();
    let prepare = |opts: &crate::sparql::QueryOptions| {
        Replacement::prepare(snap.clone(), &p, 0, &Preparation::for_request(opts)?)
    };
    for shared in [false, true] {
        let pool = crate::sparql::pool::QueryPool::new(if shared { 16 << 10 } else { 64 << 20 });
        let opts = crate::sparql::QueryOptions {
            max_memory_bytes: Some(if shared { 64 << 20 } else { 16 << 10 }),
            pool: Some(pool.clone()),
            ..Default::default()
        };
        assert!(matches!(prepare(&opts), Err(Error::BudgetExceeded(_))));
        assert_eq!(pool.granted(), 0);
    }
    let pool = crate::sparql::pool::QueryPool::new(64 << 20);
    let opts = crate::sparql::QueryOptions {
        max_memory_bytes: Some(64 << 20),
        pool: Some(pool.clone()),
        ..Default::default()
    };
    let change = prepare(&opts).unwrap();
    assert!(change.insert.is_empty() && change.delete.is_empty());
    assert!(pool.granted() > 0);
    drop(change);
    assert_eq!(pool.granted(), 0);

    // A lease watcher's cancellation is independent of the server stop flag.
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let opts = crate::sparql::QueryOptions {
        cancellation: Some(crate::task::Cancellation::from_check(move || {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 64
        })),
        ..opts
    };
    assert!(matches!(prepare(&opts), Err(Error::Cancelled)));
    assert_eq!(pool.granted(), 0);
}

#[test]
fn admitted_classification_digest_preserves_publication_replay() {
    let prep = Preparation::for_request(&Default::default()).unwrap();
    let mut p = Publication::new(Uuid::new_v4());
    assert_eq!(p.classification_digest(&prep).unwrap(), p.digest());
    p.checkpoint = Some(String::new());
    assert_eq!(p.classification_digest(&prep).unwrap(), p.digest());
    p.replace.push("urn:taxonomy".into());
    p.checkpoint = Some(r#"{"commit":17}"#.into());
    for text in ["z", "a", "é\n\""] {
        p.insert.push(Quad::new(
            NamedNode::new_unchecked("urn:c"),
            NamedNode::new_unchecked("urn:p"),
            oxrdf::Literal::new_simple_literal(text),
            NamedNode::new_unchecked("urn:taxonomy"),
        ));
    }
    let initial = prep.used();
    assert_eq!(p.classification_digest(&prep).unwrap(), p.digest());
    assert_eq!(prep.used(), initial);
}
