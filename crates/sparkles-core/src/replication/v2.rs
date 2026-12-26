//! Format 2 of the replication record: one ordered family stream (spec F10 §13.2, D4).
//!
//! A format 2 record takes the next position of a family's stream whatever it describes: a
//! data commit, a settings change, a branch lifecycle event, a control transition or the
//! start of a term. Its `recordHash` binds the stream's identity, the public identity map
//! (the lineage), the parent record, the term and a digest of the event's canonical payload.
//!
//! The canonical payload is the only encoding of an event. The wire form carries it in the
//! `payload` header, and the family journal stores it in an event frame, so both are read
//! by the same bounded decoder. Integers are little-endian, booleans and option markers are
//! one byte that must be 0 or 1, byte strings and lists carry a `u64` length, and maps are
//! sorted by key without duplicates. A payload that decodes re-encodes to the same bytes.
//!
//! Format 1 is unchanged and stays in the parent module. A reader of either format goes
//! through [`read_records`], which takes the format from the first header it needs and
//! refuses one that it does not know.

use super::{
    MetaSink, ReplicationEnvelope, compute_changes_hash, hash_commit_meta, hex_decode_32,
    hex_encode, term_str, xsd_integer, xsd_string,
};
use crate::commit::{CommitInfo, CommitKind};
use crate::error::{Error, Result};
use crate::patch::{PatchReader, PatchRow, PatchWriter};
use crate::store::DiffOp;
use oxrdf::{Quad, Term};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::sync::Arc;
use uuid::Uuid;

/// The replication record format of an ordered family stream.
pub const RECORD_FORMAT_V2: u32 = 2;

/// The largest canonical payload that a reader accepts. A data commit's quads are not part
/// of its payload, so only settings content, policies and control frames approach it. The
/// wire carries the payload in hexadecimal as one literal, so it is half of the longest
/// term that the patch readers accept.
pub const MAX_PAYLOAD: usize = crate::patch::MAX_TERM_BYTES / 2;

/// The most entries of one list in a payload or a cut, for its writer and its reader.
const MAX_ITEMS: u64 = 1 << 20;

fn check_items(len: usize) -> Result<()> {
    if len as u64 > MAX_ITEMS {
        return Err(Error::Invalid(format!(
            "replication record format 2: a list of {len} entries exceeds the limit of {MAX_ITEMS}"
        )));
    }
    Ok(())
}

/// The bytes of a journal event besides its payload: the record header, the tag, the length
/// of the payload and the record hash.
const EVENT_FIXED: usize = 132 + 1 + 8 + 32;

/// The longest event that [`EnvelopeV2::encode_event`] returns.
pub(crate) const MAX_EVENT: usize = MAX_PAYLOAD + EVENT_FIXED;

/// The tag of a data commit.
const DATA_COMMIT: u8 = 1;

const RECORD_DOMAIN: &[u8] = b"sparkles-replication-record-v2\0";
const IDENTITY_DOMAIN: &[u8] = b"sparkles-public-identity-map-v2\0";
const PROMOTION_DOMAIN: &[u8] = b"sparkles-local-promotion-v2\0";

type Hash = [u8; 32];

fn corrupt(what: impl std::fmt::Display) -> Error {
    Error::Corrupt(format!("replication record format 2: {what}"))
}

/// The stamp that a data commit's own transaction carries: its stream position, its term
/// and its record hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordStamp {
    pub stream_pos: u64,
    pub fencing_epoch: u64,
    pub cluster_incarnation: Uuid,
    pub record_hash: Hash,
}

impl RecordStamp {
    /// Refuse position zero, which is the empty cut, and a term with one half missing.
    pub fn check(&self) -> Result<()> {
        if self.stream_pos == 0 {
            return Err(corrupt("position zero names no record"));
        }
        check_term(self.cluster_incarnation, self.fencing_epoch)
    }
}

/// An unfenced record has epoch zero and the nil incarnation, and a fenced one has neither.
fn check_term(incarnation: Uuid, epoch: u64) -> Result<()> {
    if incarnation.is_nil() != (epoch == 0) {
        return Err(corrupt("a term needs both its incarnation and its epoch"));
    }
    Ok(())
}

// ------------------------------------------------------------ canonical codec ------

impl MetaSink for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

/// Counts the bytes of an encoding.
struct Count(usize);

impl MetaSink for Count {
    fn put(&mut self, bytes: &[u8]) {
        self.0 += bytes.len();
    }
}

/// The canonical encoder. It writes to a buffer, or straight into a hash or a count, so
/// checking a record against its hash needs no copy of its payload.
struct Enc<S>(S);

impl Enc<Vec<u8>> {
    fn with_capacity(n: usize) -> Self {
        Enc(Vec::with_capacity(n))
    }
}

impl<S: MetaSink> Enc<S> {
    fn u8(&mut self, v: u8) {
        self.0.put(&[v]);
    }
    fn u32(&mut self, v: u32) {
        self.0.put(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.put(&v.to_le_bytes());
    }
    fn raw(&mut self, v: &[u8]) {
        self.0.put(v);
    }
    fn id(&mut self, v: Uuid) {
        self.raw(v.as_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u64(v.len() as u64);
        self.raw(v);
    }
    fn option<T>(&mut self, v: Option<T>, f: impl FnOnce(&mut Self, T)) {
        self.u8(u8::from(v.is_some()));
        if let Some(v) = v {
            f(self, v);
        }
    }
}

/// Admits the memory that a decoder has taken in all, before it takes the last part of it.
pub(crate) type Admit<'a> = &'a dyn Fn(u64) -> Result<()>;

fn unlimited(_: u64) -> Result<()> {
    Ok(())
}

/// The part of an allocation that the allocator keeps for itself.
const BLOCK: usize = 16;

/// A bound on the memory of a map of `n` entries. Its nodes hold eleven entries, and all but
/// the root hold at least five.
fn map_memory<K, V>(n: usize) -> u64 {
    if n == 0 {
        return 0;
    }
    let entry = (size_of::<K>() + size_of::<V>()) as u64;
    n as u64 * (3 * entry + 16) + 12 * entry + 128
}

/// A bounded reader of canonical bytes. Every length is checked against the bytes that
/// remain, and every allocation is admitted, before it is made.
struct Dec<'a> {
    rest: &'a [u8],
    /// Everything allocated so far. Buffers that a list outgrew stay counted, so this is
    /// never less than what the decoder holds.
    taken: u64,
    admit: Admit<'a>,
}

impl<'a> Dec<'a> {
    fn new(rest: &'a [u8], admit: Admit<'a>) -> Self {
        Dec {
            rest,
            taken: 0,
            admit,
        }
    }
    /// Admit `n` more bytes, which the caller allocates next.
    fn take(&mut self, n: u64) -> Result<()> {
        self.taken = self.taken.saturating_add(n);
        (self.admit)(self.taken)
    }
    fn raw(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, rest) = self
            .rest
            .split_at_checked(n)
            .ok_or_else(|| corrupt("the encoding ends early"))?;
        self.rest = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.raw(N)?.try_into().expect("a slice of N bytes"))
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn hash(&mut self) -> Result<Hash> {
        self.array()
    }
    fn id(&mut self) -> Result<Uuid> {
        Ok(Uuid::from_bytes(self.array()?))
    }
    fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(corrupt(format!("{v} is no boolean or option marker"))),
        }
    }
    /// A byte string, borrowed from the input.
    fn slice(&mut self) -> Result<&'a [u8]> {
        let n = self.u64()?;
        let n = usize::try_from(n).map_err(|_| corrupt("a length is out of range"))?;
        self.raw(n)
    }
    fn bytes(&mut self) -> Result<Vec<u8>> {
        let b = self.slice()?;
        self.take((b.len() + BLOCK) as u64)?;
        Ok(b.to_vec())
    }
    /// A string, borrowed from the input.
    fn str(&mut self) -> Result<&'a str> {
        std::str::from_utf8(self.slice()?).map_err(|_| corrupt("a string is not UTF-8"))
    }
    fn string(&mut self) -> Result<String> {
        let s = self.str()?;
        self.take((s.len() + BLOCK) as u64)?;
        Ok(s.to_owned())
    }
    fn option<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<Option<T>> {
        self.bool()?.then(|| f(self)).transpose()
    }
    /// The length of a list or map whose every entry takes at least one byte.
    fn count(&mut self) -> Result<usize> {
        let n = self.u64()?;
        if n > MAX_ITEMS || n > self.rest.len() as u64 {
            return Err(corrupt("a list is longer than its encoding allows"));
        }
        Ok(n as usize)
    }
    fn list<T>(&mut self, mut f: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let n = self.count()?;
        let mut out = Vec::new();
        for _ in 0..n {
            if out.len() == out.capacity() {
                let room = (2 * out.len()).clamp(n.min(4), n);
                self.take((room * size_of::<T>() + BLOCK) as u64)?;
                out.reserve_exact(room - out.len());
            }
            out.push(f(self)?);
        }
        Ok(out)
    }
    /// A map, whose canonical form has strictly increasing keys.
    fn map<K: Ord, V>(
        &mut self,
        key: impl Fn(&mut Self) -> Result<K>,
        value: impl Fn(&mut Self) -> Result<V>,
    ) -> Result<BTreeMap<K, V>> {
        let n = self.count()?;
        let mut out = BTreeMap::new();
        for i in 0..n {
            let k = key(self)?;
            if out.last_key_value().is_some_and(|(last, _)| *last >= k) {
                return Err(corrupt("a map is not sorted by key or repeats one"));
            }
            let v = value(self)?;
            self.take(map_memory::<K, V>(i + 1) - map_memory::<K, V>(i))?;
            out.insert(k, v);
        }
        Ok(out)
    }
    fn end(&self) -> Result<()> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(corrupt(format!(
                "{} bytes follow the encoding",
                self.rest.len()
            )))
        }
    }
}

// ------------------------------------------------------------ identities ------

/// An identity that a member had before a promotion gave it a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormerIdentity {
    pub id: Uuid,
    /// The last commit sequence of the member under `id`.
    pub end: u64,
    /// The last stream position under `id`.
    pub end_stream_pos: u64,
}

/// The public identity of one family member. Main has ordinal zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberIdentity {
    pub ordinal: u64,
    pub id: Uuid,
    /// Earlier identities, oldest first.
    pub former: Vec<FormerIdentity>,
}

/// The public identities of a family for one term. Its digest is the record's `lineage`,
/// which does not depend on where a node stores its branches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityMap {
    /// The digest of the map that this one replaced, zero for the first.
    pub predecessor: Hash,
    pub members: Vec<MemberIdentity>,
}

impl IdentityMap {
    /// The first map of a stream: main alone, with no predecessor.
    pub fn genesis(dataset_id: Uuid) -> IdentityMap {
        IdentityMap {
            predecessor: [0; 32],
            members: vec![MemberIdentity {
                ordinal: 0,
                id: dataset_id,
                former: Vec::new(),
            }],
        }
    }

    /// The map after a main-only promotion at `fork_pos` gave main the identity `new_id`.
    pub fn promoted(&self, new_id: Uuid, main_seq: u64, fork_pos: u64) -> Result<IdentityMap> {
        let mut main = self.main_alone()?.clone();
        main.former.push(FormerIdentity {
            id: main.id,
            end: main_seq,
            end_stream_pos: fork_pos,
        });
        main.id = new_id;
        let map = IdentityMap {
            predecessor: self.digest()?,
            members: vec![main],
        };
        map.check()?;
        Ok(map)
    }

    /// Whether this map is what [`promoted`](Self::promoted) makes of `before`, compared
    /// without building another one.
    fn is_promoted_from(
        &self,
        before: &IdentityMap,
        new_id: Uuid,
        main_seq: u64,
        fork_pos: u64,
    ) -> Result<bool> {
        let (main, old) = (self.main_alone()?, before.main_alone()?);
        let fork = FormerIdentity {
            id: old.id,
            end: main_seq,
            end_stream_pos: fork_pos,
        };
        Ok(main.ordinal == old.ordinal
            && main.id == new_id
            && main.former.split_last() == Some((&fork, old.former.as_slice()))
            && self.predecessor == before.digest()?)
    }

    /// Main, in a family without branches.
    fn main_alone(&self) -> Result<&MemberIdentity> {
        match self.members.as_slice() {
            [main] => Ok(main),
            _ => Err(Error::Unsupported(
                "promoting an ordered family with branches".into(),
            )),
        }
    }

    /// A bound on the memory of a copy of this map together with [`Self::check_memory`].
    fn memory(&self) -> u64 {
        let former: usize = self.members.iter().map(|m| m.former.len()).sum();
        (self.members.len() * (size_of::<MemberIdentity>() + BLOCK)
            + former * size_of::<FormerIdentity>()) as u64
            + self.check_memory()
    }

    /// A bound on the memory that a check of this map, and so its digest, takes while it
    /// runs.
    fn check_memory(&self) -> u64 {
        map_memory::<Uuid, ()>(self.members.iter().map(|m| 1 + m.former.len()).sum())
    }

    /// The public ID of main.
    pub fn dataset_id(&self) -> Uuid {
        self.members[0].id
    }

    /// The SHA-256 of the canonical map.
    pub fn digest(&self) -> Result<Hash> {
        self.check()?;
        let mut e = Enc(Sha256::new().chain_update(IDENTITY_DOMAIN));
        self.encode(&mut e);
        Ok(e.0.finalize().into())
    }

    fn check(&self) -> Result<()> {
        check_items(self.members.len())?;
        for m in &self.members {
            check_items(m.former.len())?;
        }
        if self.members.first().is_none_or(|m| m.ordinal != 0) {
            return Err(corrupt("an identity map starts with main"));
        }
        if self
            .members
            .windows(2)
            .any(|w| w[0].ordinal >= w[1].ordinal)
        {
            return Err(corrupt("an identity map repeats or reorders a member"));
        }
        let mut seen = BTreeSet::new();
        for m in &self.members {
            if m.id.is_nil() || !seen.insert(m.id) {
                return Err(corrupt("an identity map repeats an ID or names the nil ID"));
            }
            for (i, f) in m.former.iter().enumerate() {
                if f.id.is_nil() || !seen.insert(f.id) {
                    return Err(corrupt("an identity map repeats an ID or names the nil ID"));
                }
                if i > 0 {
                    let before = &m.former[i - 1];
                    if f.end < before.end || f.end_stream_pos <= before.end_stream_pos {
                        return Err(corrupt("an identity map's forks go backwards"));
                    }
                }
            }
        }
        Ok(())
    }

    fn encode<S: MetaSink>(&self, e: &mut Enc<S>) {
        e.raw(&self.predecessor);
        e.u64(self.members.len() as u64);
        for m in &self.members {
            e.u64(m.ordinal);
            e.id(m.id);
            e.u64(m.former.len() as u64);
            for f in &m.former {
                e.id(f.id);
                e.u64(f.end);
                e.u64(f.end_stream_pos);
            }
        }
    }

    fn decode(d: &mut Dec) -> Result<IdentityMap> {
        let map = IdentityMap {
            predecessor: d.hash()?,
            members: d.list(|d| {
                Ok(MemberIdentity {
                    ordinal: d.u64()?,
                    id: d.id()?,
                    former: d.list(|d| {
                        Ok(FormerIdentity {
                            id: d.id()?,
                            end: d.u64()?,
                            end_stream_pos: d.u64()?,
                        })
                    })?,
                })
            })?,
        };
        d.take(map.check_memory())?;
        map.check()?;
        Ok(map)
    }
}

// ------------------------------------------------------------ events ------

/// The merge that produced a data commit, named by the source's public identity then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedFrom {
    pub branch: String,
    pub branch_id: Uuid,
    pub seq: u64,
    pub resolved: u64,
    pub flags: u8,
}

/// What a commit's configuration reference names. The reference is a neutral slot: its kind
/// says how to resolve the digest, so another commit-bound meaning reuses the slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigurationKind {
    /// A generation of the dataset's configuration history.
    Generation,
}

impl ConfigurationKind {
    /// The kind's byte in a payload, and its value in the commit flags of WAL version 4.
    pub fn code(self) -> u8 {
        match self {
            Self::Generation => 0,
        }
    }

    /// The kind with `code`. An unknown kind is refused, because a reader that cannot
    /// resolve it cannot say what the commit means.
    pub fn from_code(code: u8) -> Result<ConfigurationKind> {
        match code {
            0 => Ok(Self::Generation),
            _ => Err(Error::Unsupported(format!(
                "configuration reference kind {code} is unknown to Sparkles {}",
                crate::formats::SPARKLES_VERSION
            ))),
        }
    }
}

/// The configuration that a commit's data is interpreted under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigurationRef {
    pub kind: ConfigurationKind,
    pub digest: Hash,
}

/// Tag 1: a commit of one member. The quads travel beside the event, which binds their
/// digest, so a streamed bulk commit and a generation copy are the same record.
///
/// The record hash covers every quad that the commit inserts or deletes, whatever wrote it.
/// The quads of a [`CommitKind::Reason`] commit are therefore covered while inference is
/// stored in a graph of the dataset. Derived facts stored outside the commit's quads, as in
/// the derived layer, make no change here and are not covered. A later format that binds
/// them to a commit does so by an explicit reference, never through `changes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataCommit {
    pub branch_id: Uuid,
    /// The commit. Its `generation` and `reconstructed` fields are local to a node and are
    /// neither encoded nor hashed.
    pub commit: CommitInfo,
    pub next_bnode: u64,
    pub message: Option<Arc<str>>,
    pub digest: Option<Hash>,
    pub merged_from: Option<MergedFrom>,
    /// The blank nodes that the commit renamed, sorted by their former label number.
    pub bnode_map: Option<BTreeMap<u64, u64>>,
    /// The configuration that the commit is bound to. The record hash covers it, so a
    /// follower verifies how to interpret the data as well as the data.
    pub configuration: Option<ConfigurationRef>,
    /// The coupled control payload.
    pub control: Option<Vec<u8>>,
    /// [`compute_changes_hash`] of the commit's net changes. It is not optional: a bulk
    /// commit has one too, whether its quads are streamed or its generation is copied.
    pub changes: Hash,
}

/// Tag 2: the exact content of a followed settings change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsUpdate {
    pub previous_tag: String,
    pub tag: String,
    /// The changed files, with their bytes, or `None` for a deleted file.
    pub files: BTreeMap<String, Option<Vec<u8>>>,
    /// The changed prefixes, with their namespace, or `None` for a removed prefix.
    pub prefixes: BTreeMap<String, Option<String>>,
    pub managed: Option<Hash>,
    pub evidence: Option<Hash>,
}

/// What a [`BranchLifecycle`] event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchOp {
    Create,
    Rename,
    Delete,
    Policy,
}

impl BranchOp {
    const ALL: [BranchOp; 4] = [Self::Create, Self::Rename, Self::Delete, Self::Policy];
    fn code(self) -> u8 {
        self as u8 + 1
    }
}

/// A commit of a branch, by the branch's public ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BranchCommit {
    pub branch_id: Uuid,
    pub seq: u64,
}

/// Tag 3: a change to the family's set of branches or to a member's logical policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchLifecycle {
    pub branch_id: Uuid,
    pub ordinal: u64,
    pub name: String,
    pub op: BranchOp,
    pub fork: Option<BranchCommit>,
    pub upstream: Option<BranchCommit>,
    /// The complete logical policy after the event, by policy name.
    pub policy: Option<BTreeMap<String, Vec<u8>>>,
}

/// A position together with the commit that took it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitCut {
    pub dataset_id: Uuid,
    pub branch_id: Uuid,
    pub seq: u64,
    pub stream_pos: u64,
    pub record_hash: Hash,
}

/// Tag 4: a control transition that no data commit carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlOnly {
    pub control_seq: u64,
    pub after_commit: Option<CommitCut>,
    pub frame: Vec<u8>,
}

/// Tag 5: the first record of a term, at the position after the fork. It changes no quad
/// and no control state, and it installs the identities of every record after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermStart {
    pub previous_dataset_id: Uuid,
    pub fork_pos: u64,
    pub fork_hash: Hash,
    /// The digest of the decision that selected this term.
    pub decision: Hash,
    pub identities: IdentityMap,
}

impl TermStart {
    /// The decision digest of a manual promotion, which no cluster authority selected.
    pub fn local_decision(
        stream_id: Uuid,
        previous_dataset_id: Uuid,
        fork_pos: u64,
        fork_hash: Hash,
        lineage: Hash,
    ) -> Hash {
        Sha256::new()
            .chain_update(PROMOTION_DOMAIN)
            .chain_update(stream_id)
            .chain_update(previous_dataset_id)
            .chain_update(fork_pos.to_le_bytes())
            .chain_update(fork_hash)
            .chain_update(lineage)
            .finalize()
            .into()
    }
}

/// The event of a format 2 record.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventV2 {
    DataCommit(DataCommit),
    SettingsUpdate(SettingsUpdate),
    BranchLifecycle(BranchLifecycle),
    ControlOnly(ControlOnly),
    TermStart(TermStart),
}

fn encode_branch_commit<S: MetaSink>(e: &mut Enc<S>, c: BranchCommit) {
    e.id(c.branch_id);
    e.u64(c.seq);
}

fn decode_branch_commit(d: &mut Dec) -> Result<BranchCommit> {
    Ok(BranchCommit {
        branch_id: d.id()?,
        seq: d.u64()?,
    })
}

impl EventV2 {
    /// The tag that the record hash covers.
    pub fn tag(&self) -> u8 {
        match self {
            Self::DataCommit(_) => DATA_COMMIT,
            Self::SettingsUpdate(_) => 2,
            Self::BranchLifecycle(_) => 3,
            Self::ControlOnly(_) => 4,
            Self::TermStart(_) => 5,
        }
    }

    /// The name of the event in the `variant` header.
    pub fn name(&self) -> &'static str {
        match self {
            Self::DataCommit(_) => "data-commit",
            Self::SettingsUpdate(_) => "settings-update",
            Self::BranchLifecycle(_) => "branch-lifecycle",
            Self::ControlOnly(_) => "control-only",
            Self::TermStart(_) => "term-start",
        }
    }

    fn tag_of_name(name: &str) -> Option<u8> {
        Some(match name {
            "data-commit" => 1,
            "settings-update" => 2,
            "branch-lifecycle" => 3,
            "control-only" => 4,
            "term-start" => 5,
            _ => return None,
        })
    }

    /// The canonical payload.
    pub fn payload(&self) -> Result<Vec<u8>> {
        let mut e = Enc::with_capacity(self.payload_len()?);
        self.encode(&mut e)?;
        Ok(e.0)
    }

    /// The SHA-256 of the canonical payload, computed without building it.
    pub fn payload_digest(&self) -> Result<[u8; 32]> {
        self.payload_len()?;
        let mut e = Enc(Sha256::new());
        self.encode(&mut e)?;
        Ok(e.0.finalize().into())
    }

    /// Check the event, and return the length of its payload when that is within the limit.
    fn payload_len(&self) -> Result<usize> {
        self.check()?;
        let mut e = Enc(Count(0));
        self.encode(&mut e)?;
        let Count(len) = e.0;
        if len > MAX_PAYLOAD {
            return Err(Error::Invalid(format!(
                "a replication event of {len} bytes exceeds the limit of {MAX_PAYLOAD}"
            )));
        }
        Ok(len)
    }

    /// Encode the canonical payload of a checked event.
    fn encode<S: MetaSink>(&self, e: &mut Enc<S>) -> Result<()> {
        match self {
            Self::DataCommit(c) => {
                e.id(c.branch_id);
                e.u64(c.commit.seq - 1);
                hash_commit_meta(
                    &mut e.0,
                    &c.commit,
                    c.next_bnode,
                    c.message.as_deref(),
                    c.digest,
                );
                e.u8(u8::from(c.commit.default_graph));
                e.option(c.merged_from.as_ref(), |e, m| {
                    e.bytes(m.branch.as_bytes());
                    e.id(m.branch_id);
                    e.u64(m.seq);
                    e.u64(m.resolved);
                    e.u8(m.flags);
                });
                e.option(c.bnode_map.as_ref(), |e, map| {
                    e.u64(map.len() as u64);
                    for (from, to) in map {
                        e.u64(*from);
                        e.u64(*to);
                    }
                });
                e.option(c.configuration.as_ref(), |e, r| {
                    e.u8(r.kind.code());
                    e.raw(&r.digest);
                });
                e.option(c.control.as_ref(), |e, b| e.bytes(b));
                e.raw(&c.changes);
            }
            Self::SettingsUpdate(s) => {
                e.bytes(s.previous_tag.as_bytes());
                e.bytes(s.tag.as_bytes());
                e.u64(s.files.len() as u64);
                for (path, bytes) in &s.files {
                    e.bytes(path.as_bytes());
                    e.option(bytes.as_ref(), |e, b| e.bytes(b));
                }
                e.u64(s.prefixes.len() as u64);
                for (prefix, iri) in &s.prefixes {
                    e.bytes(prefix.as_bytes());
                    e.option(iri.as_ref(), |e, i| e.bytes(i.as_bytes()));
                }
                e.option(s.managed.as_ref(), |e, h| e.raw(h));
                e.option(s.evidence.as_ref(), |e, h| e.raw(h));
            }
            Self::BranchLifecycle(b) => {
                e.id(b.branch_id);
                e.u64(b.ordinal);
                e.bytes(b.name.as_bytes());
                e.u8(b.op.code());
                e.option(b.fork, encode_branch_commit);
                e.option(b.upstream, encode_branch_commit);
                e.option(b.policy.as_ref(), |e, p| {
                    e.u64(p.len() as u64);
                    for (name, value) in p {
                        e.bytes(name.as_bytes());
                        e.bytes(value);
                    }
                });
            }
            Self::ControlOnly(c) => {
                e.u64(c.control_seq);
                e.option(c.after_commit, |e, c| {
                    e.id(c.dataset_id);
                    e.id(c.branch_id);
                    e.u64(c.seq);
                    e.u64(c.stream_pos);
                    e.raw(&c.record_hash);
                });
                e.bytes(&c.frame);
            }
            Self::TermStart(t) => {
                e.id(t.previous_dataset_id);
                e.u64(t.fork_pos);
                e.raw(&t.fork_hash);
                e.raw(&t.decision);
                t.identities.encode(e);
                e.raw(&t.identities.digest()?);
            }
        }
        Ok(())
    }

    /// Decode the canonical payload of an event with `tag`.
    pub fn from_payload(tag: u8, bytes: &[u8]) -> Result<EventV2> {
        Self::decode(tag, &mut Dec::new(bytes, &unlimited))
    }

    /// Decode the payload that is all of `d`.
    fn decode(tag: u8, d: &mut Dec) -> Result<EventV2> {
        if d.rest.len() > MAX_PAYLOAD {
            return Err(corrupt("the payload exceeds its limit"));
        }
        let event = match tag {
            1 => Self::DataCommit(decode_data(d)?),
            2 => Self::SettingsUpdate(SettingsUpdate {
                previous_tag: d.string()?,
                tag: d.string()?,
                files: d.map(Dec::string, |d| d.option(Dec::bytes))?,
                prefixes: d.map(Dec::string, |d| d.option(Dec::string))?,
                managed: d.option(Dec::hash)?,
                evidence: d.option(Dec::hash)?,
            }),
            3 => Self::BranchLifecycle(BranchLifecycle {
                branch_id: d.id()?,
                ordinal: d.u64()?,
                name: d.string()?,
                op: {
                    let code = d.u8()?;
                    BranchOp::ALL
                        .into_iter()
                        .find(|op| op.code() == code)
                        .ok_or_else(|| corrupt(format!("unknown branch operation {code}")))?
                },
                fork: d.option(decode_branch_commit)?,
                upstream: d.option(decode_branch_commit)?,
                policy: d.option(|d| d.map(Dec::string, Dec::bytes))?,
            }),
            4 => Self::ControlOnly(ControlOnly {
                control_seq: d.u64()?,
                after_commit: d.option(|d| {
                    Ok(CommitCut {
                        dataset_id: d.id()?,
                        branch_id: d.id()?,
                        seq: d.u64()?,
                        stream_pos: d.u64()?,
                        record_hash: d.hash()?,
                    })
                })?,
                frame: d.bytes()?,
            }),
            5 => {
                let t = TermStart {
                    previous_dataset_id: d.id()?,
                    fork_pos: d.u64()?,
                    fork_hash: d.hash()?,
                    decision: d.hash()?,
                    identities: IdentityMap::decode(d)?,
                };
                if d.hash()? != t.identities.digest()? {
                    return Err(corrupt("a term start's identity digest does not match"));
                }
                Self::TermStart(t)
            }
            _ => {
                return Err(Error::Unsupported(format!(
                    "replication record format 2: unknown event tag {tag}"
                )));
            }
        };
        d.end()?;
        event.check()?;
        Ok(event)
    }

    /// The rules of an event that hold wherever it appears.
    fn check(&self) -> Result<()> {
        match self {
            Self::DataCommit(c) => {
                if c.commit.seq == 0 {
                    return Err(corrupt("commit 0 is not a data commit"));
                }
                if c.branch_id.is_nil() {
                    return Err(corrupt("a data commit names no branch"));
                }
                check_items(c.bnode_map.as_ref().map_or(0, BTreeMap::len))?;
            }
            Self::SettingsUpdate(s) => {
                check_items(s.files.len())?;
                check_items(s.prefixes.len())?;
                if s.files.keys().any(|p| !safe_path(p)) {
                    return Err(corrupt("a settings path leaves the dataset directory"));
                }
            }
            Self::BranchLifecycle(b) => {
                check_items(b.policy.as_ref().map_or(0, BTreeMap::len))?;
                if b.name.is_empty() || b.branch_id.is_nil() {
                    return Err(corrupt("a branch event names no branch"));
                }
                let (fork, policy) = match b.op {
                    BranchOp::Create => (true, true),
                    BranchOp::Policy => (false, true),
                    BranchOp::Rename | BranchOp::Delete => (false, false),
                };
                if b.fork.is_some() != fork || b.policy.is_some() != policy {
                    return Err(corrupt(
                        "a branch event has the fields of another operation",
                    ));
                }
            }
            Self::ControlOnly(c) => {
                if c.control_seq == 0 || c.frame.is_empty() {
                    return Err(corrupt("a control event carries no transition"));
                }
            }
            Self::TermStart(t) => {
                t.identities.check()?;
                let main = &t.identities.members[0];
                if main
                    .former
                    .last()
                    .is_none_or(|f| f.id != t.previous_dataset_id || f.end_stream_pos != t.fork_pos)
                {
                    return Err(corrupt("a term start's identities do not end at its fork"));
                }
            }
        }
        Ok(())
    }
}

fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && !p.contains(['\\', '\0', ':'])
        && p.split('/').all(|c| !matches!(c, "" | "." | ".."))
}

fn decode_data(d: &mut Dec) -> Result<DataCommit> {
    let branch_id = d.id()?;
    let parent_seq = d.u64()?;
    let seq = d.u64()?;
    if parent_seq.checked_add(1) != Some(seq) {
        return Err(corrupt("a commit does not follow its parent"));
    }
    let timestamp_ms = i64::from_le_bytes(d.array()?);
    let code = d.u8()?;
    let kind = CommitKind::from_code(code);
    if kind.code() != code {
        return Err(corrupt(format!("unknown commit kind {code}")));
    }
    let (inserted, deleted, quads) = (d.u64()?, d.u64()?, d.u64()?);
    let flags = d.u8()?;
    if flags & !7 != 0 {
        return Err(corrupt(format!("unknown commit flags {flags:#x}")));
    }
    let next_bnode = d.u64()?;
    let message = d.option(|d| {
        let text = d.str()?;
        d.take((text.len() + 2 * BLOCK) as u64)?;
        Ok(Arc::from(text))
    })?;
    let digest = d.option(Dec::hash)?;
    let default_graph = d.bool()?;
    Ok(DataCommit {
        branch_id,
        commit: CommitInfo {
            seq,
            timestamp_ms,
            kind,
            inserted,
            deleted,
            quads,
            generation: 0,
            bulk: flags & 2 != 0,
            exact: flags & 1 != 0,
            reconstructed: false,
            default_graph,
            unvalidated: flags & 4 != 0,
        },
        next_bnode,
        message,
        digest,
        merged_from: d.option(|d| {
            Ok(MergedFrom {
                branch: d.string()?,
                branch_id: d.id()?,
                seq: d.u64()?,
                resolved: d.u64()?,
                flags: d.u8()?,
            })
        })?,
        bnode_map: d.option(|d| d.map(Dec::u64, Dec::u64))?,
        configuration: d.option(|d| {
            Ok(ConfigurationRef {
                kind: ConfigurationKind::from_code(d.u8()?)?,
                digest: d.hash()?,
            })
        })?,
        control: d.option(Dec::bytes)?,
        changes: d.hash()?,
    })
}

// ------------------------------------------------------------ records ------

/// What a record's identity covers besides its event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordHeader {
    /// The stream's immutable identity, which a promotion keeps.
    pub stream_id: Uuid,
    /// The dataset's public ID at this position.
    pub dataset_id: Uuid,
    /// The digest of the [`IdentityMap`] at this position.
    pub lineage: Hash,
    pub stream_pos: u64,
    pub parent_record_hash: Hash,
    pub cluster_incarnation: Uuid,
    pub fencing_epoch: u64,
}

impl RecordHeader {
    fn check(&self) -> Result<()> {
        if self.stream_pos == 0 {
            return Err(corrupt("position zero names no record"));
        }
        if self.stream_id.is_nil() || self.dataset_id.is_nil() {
            return Err(corrupt("a record names no stream or no dataset"));
        }
        if (self.stream_pos == 1) != (self.parent_record_hash == [0; 32]) {
            return Err(corrupt("only the first record has the zero parent"));
        }
        check_term(self.cluster_incarnation, self.fencing_epoch)
    }

    /// The header with `hash` where a record has its parent and a cut has itself.
    fn encode<S: MetaSink>(&self, e: &mut Enc<S>, hash: &Hash) {
        e.u32(RECORD_FORMAT_V2);
        e.id(self.stream_id);
        e.id(self.dataset_id);
        e.raw(&self.lineage);
        e.u64(self.stream_pos);
        e.raw(hash);
        e.id(self.cluster_incarnation);
        e.u64(self.fencing_epoch);
    }

    fn decode(d: &mut Dec) -> Result<RecordHeader> {
        let format = d.u32()?;
        if format != RECORD_FORMAT_V2 {
            return Err(unknown_format(u64::from(format)));
        }
        Ok(RecordHeader {
            stream_id: d.id()?,
            dataset_id: d.id()?,
            lineage: d.hash()?,
            stream_pos: d.u64()?,
            parent_record_hash: d.hash()?,
            cluster_incarnation: d.id()?,
            fencing_epoch: d.u64()?,
        })
    }

    /// The record hash of an event whose payload has `digest`. A writer that has already
    /// digested the payload needs nothing else to fix the record's place in the stream.
    pub(crate) fn record_hash(&self, tag: u8, digest: &Hash) -> Hash {
        let mut e = Enc(Sha256::new().chain_update(RECORD_DOMAIN));
        self.encode(&mut e, &self.parent_record_hash);
        e.u8(tag);
        e.raw(digest);
        e.0.finalize().into()
    }
}

fn unknown_format(found: u64) -> Error {
    Error::Unsupported(format!(
        "replication-record format {found}; Sparkles {} reads formats 1 and {RECORD_FORMAT_V2}",
        crate::formats::SPARKLES_VERSION
    ))
}

/// How the quads of a data commit reach the follower.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// The event carries no quads.
    None,
    /// The net changes of a data commit.
    Changes(Vec<(DiffOp, Quad)>),
    /// The follower copies the commit's generation. Only a bulk commit travels so.
    Copy,
}

/// A format 2 replication record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvelopeV2 {
    pub header: RecordHeader,
    pub event: EventV2,
    pub body: Body,
    pub record_hash: Hash,
}

impl EnvelopeV2 {
    /// Build a record and compute its hash.
    pub fn new(header: RecordHeader, event: EventV2, body: Body) -> Result<EnvelopeV2> {
        let record_hash = header.record_hash(event.tag(), &event.payload_digest()?);
        let env = EnvelopeV2 {
            header,
            event,
            body,
            record_hash,
        };
        env.verify()?;
        Ok(env)
    }

    /// Check the record against its own hash and its body against the digest it binds.
    pub fn verify(&self) -> Result<()> {
        self.header.check()?;
        let expected = self
            .header
            .record_hash(self.event.tag(), &self.event.payload_digest()?);
        if expected != self.record_hash {
            return Err(Error::Diverged(format!(
                "recordHash mismatch at streamPos {} (expected {}, got {})",
                self.header.stream_pos,
                hex_encode(&expected),
                hex_encode(&self.record_hash)
            )));
        }
        if let EventV2::TermStart(t) = &self.event
            && (t.fork_pos.checked_add(1) != Some(self.header.stream_pos)
                || t.fork_hash != self.header.parent_record_hash
                || t.identities.dataset_id() != self.header.dataset_id
                || t.identities.digest()? != self.header.lineage)
        {
            return Err(corrupt("a term start does not follow the fork it names"));
        }
        // No authority selected an unfenced term, so its decision follows from the record.
        // The decision of a fenced term is proven by the authority that selected it.
        if let EventV2::TermStart(t) = &self.event
            && self.header.fencing_epoch == 0
            && t.decision
                != TermStart::local_decision(
                    self.header.stream_id,
                    t.previous_dataset_id,
                    t.fork_pos,
                    t.fork_hash,
                    self.header.lineage,
                )
        {
            return Err(corrupt("a manual term start has another decision"));
        }
        match (&self.event, &self.body) {
            (EventV2::DataCommit(c), Body::Changes(changes)) => check_changes(c, changes),
            (EventV2::DataCommit(c), Body::Copy) if c.commit.bulk => Ok(()),
            (EventV2::DataCommit(_), _) => Err(corrupt(
                "a data commit has no quads, and only a bulk commit is copied",
            )),
            (_, Body::None) => Ok(()),
            _ => Err(corrupt("only a data commit has a body")),
        }
    }

    /// The stamp of this record.
    pub fn stamp(&self) -> RecordStamp {
        RecordStamp {
            stream_pos: self.header.stream_pos,
            fencing_epoch: self.header.fencing_epoch,
            cluster_incarnation: self.header.cluster_incarnation,
            record_hash: self.record_hash,
        }
    }

    /// The header, tag and payload, which is what the family journal stores for an event.
    /// It refuses a record that would not read back: one that does not match its hash, and a
    /// data commit, whose quads and position belong to its member's log.
    pub(crate) fn encode_event(&self) -> Result<Vec<u8>> {
        if matches!(self.event, EventV2::DataCommit(_)) {
            return Err(Error::Invalid(format!(
                "the data commit at streamPos {} does not belong in a family journal",
                self.header.stream_pos
            )));
        }
        self.verify()?;
        let len = self.event.payload_len()?;
        let mut e = Enc::with_capacity(EVENT_FIXED + len);
        self.header.encode(&mut e, &self.header.parent_record_hash);
        e.u8(self.event.tag());
        e.u64(len as u64);
        self.event.encode(&mut e)?;
        e.raw(&self.record_hash);
        Ok(e.0)
    }

    /// A bound on the memory that [`StreamCut::advance`] takes for this record, besides what
    /// the cut accounts for in [`StreamCut::memory`].
    pub(crate) fn advance_memory(&self) -> u64 {
        match &self.event {
            EventV2::TermStart(t) => t.identities.memory() + map_memory::<Uuid, u64>(1),
            EventV2::SettingsUpdate(s) => (s.tag.len() + BLOCK) as u64,
            _ => 0,
        }
    }

    /// Decode a journal event, and return a bound on the memory that it holds beside its own
    /// size. `admit` sees that memory grow before each allocation. The payload is read in
    /// place, so nothing else is held.
    pub(crate) fn decode_event(bytes: &[u8], admit: Admit) -> Result<(EnvelopeV2, u64)> {
        let mut d = Dec::new(bytes, admit);
        let header = RecordHeader::decode(&mut d)?;
        let tag = d.u8()?;
        let mut payload = Dec::new(d.slice()?, admit);
        let event = EventV2::decode(tag, &mut payload)?;
        let record_hash = d.hash()?;
        d.end()?;
        let env = EnvelopeV2 {
            header,
            event,
            body: Body::None,
            record_hash,
        };
        env.verify()?;
        Ok((env, payload.taken))
    }
}

/// The quads must be the net changes that the commit's digest binds: no quad twice, and as
/// many insertions and deletions as the commit counts when its counts are exact.
fn check_changes(c: &DataCommit, changes: &[(DiffOp, Quad)]) -> Result<()> {
    if compute_changes_hash(changes) != c.changes {
        return Err(Error::Diverged(format!(
            "the quads of commit {} do not match their digest",
            c.commit.seq
        )));
    }
    let mut seen = std::collections::HashSet::with_capacity(changes.len());
    if changes.iter().any(|(_, q)| !seen.insert(q)) {
        return Err(corrupt("a commit's net changes name a quad twice"));
    }
    let inserted = changes.iter().filter(|(op, _)| *op == DiffOp::Add).count() as u64;
    let deleted = changes.len() as u64 - inserted;
    if c.commit.exact && (inserted, deleted) != (c.commit.inserted, c.commit.deleted) {
        return Err(Error::Diverged(format!(
            "commit {} counts {} insertions and {} deletions, and its quads have {inserted} and {deleted}",
            c.commit.seq, c.commit.inserted, c.commit.deleted
        )));
    }
    Ok(())
}

// ------------------------------------------------------------ cuts ------

/// Why a cut's hash can be trusted as the parent of the record after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorKind {
    /// The empty cut: position zero with the zero hash.
    Genesis,
    /// The hash of a format 2 record.
    Chain,
    /// The hash of the last format 1 record, whose chain was verified at the switch.
    LegacyCut,
}

impl AnchorKind {
    pub(crate) const ALL: [AnchorKind; 3] = [Self::Genesis, Self::Chain, Self::LegacyCut];
    pub(crate) fn code(self) -> u8 {
        self as u8
    }
}

/// The last term start before a cut, kept after the journal drops its event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermEvidence {
    pub decision: Hash,
    pub identities: IdentityMap,
}

/// One position of a stream with the state it stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamCut {
    pub stream_id: Uuid,
    pub dataset_id: Uuid,
    pub lineage: Hash,
    pub stream_pos: u64,
    pub record_hash: Hash,
    pub cluster_incarnation: Uuid,
    pub fencing_epoch: u64,
    /// The position of the last term start, zero when there was none.
    pub marker_pos: u64,
    pub anchor: AnchorKind,
    /// The head commit of each member, by public ID.
    pub heads: BTreeMap<Uuid, u64>,
    pub control_seq: u64,
    pub settings_tag: Option<String>,
    pub term: Option<TermEvidence>,
}

impl StreamCut {
    /// The empty cut of a new stream.
    pub fn genesis(stream_id: Uuid, dataset_id: Uuid) -> Result<StreamCut> {
        Ok(StreamCut {
            stream_id,
            dataset_id,
            lineage: IdentityMap::genesis(dataset_id).digest()?,
            stream_pos: 0,
            record_hash: [0; 32],
            cluster_incarnation: Uuid::nil(),
            fencing_epoch: 0,
            marker_pos: 0,
            anchor: AnchorKind::Genesis,
            heads: BTreeMap::from([(dataset_id, 0)]),
            control_seq: 0,
            settings_tag: None,
            term: None,
        })
    }

    pub fn check(&self) -> Result<()> {
        check_term(self.cluster_incarnation, self.fencing_epoch)?;
        check_items(self.heads.len())?;
        if self.stream_id.is_nil() || !self.heads.contains_key(&self.dataset_id) {
            return Err(corrupt("a cut names no stream or has no main head"));
        }
        let empty = self.stream_pos == 0;
        if empty != (self.record_hash == [0; 32]) || empty != (self.anchor == AnchorKind::Genesis) {
            return Err(corrupt("only the empty cut has the zero hash"));
        }
        if self.marker_pos > self.stream_pos || (self.marker_pos == 0) != self.term.is_none() {
            return Err(corrupt("a cut and its term evidence disagree"));
        }
        let lineage = match &self.term {
            Some(t) if t.identities.dataset_id() == self.dataset_id => t.identities.digest()?,
            Some(_) => return Err(corrupt("a cut's identities name another dataset")),
            None => return Ok(()),
        };
        if lineage != self.lineage {
            return Err(corrupt("a cut's identities do not match its lineage"));
        }
        Ok(())
    }

    /// The header of the record after this cut.
    pub fn next_header(&self) -> Result<RecordHeader> {
        Ok(RecordHeader {
            stream_id: self.stream_id,
            dataset_id: self.dataset_id,
            lineage: self.lineage,
            stream_pos: self
                .stream_pos
                .checked_add(1)
                .ok_or_else(|| Error::Conflict("the stream has no position left".into()))?,
            parent_record_hash: self.record_hash,
            cluster_incarnation: self.cluster_incarnation,
            fencing_epoch: self.fencing_epoch,
        })
    }

    /// The cut after `env`, or the reason that `env` does not follow this cut. It verifies
    /// the record itself, its position, parent, identities and term, and the head it moves.
    /// It is a pure function, so a page is checked whole before anything changes.
    pub fn follow(&self, env: &EnvelopeV2) -> Result<StreamCut> {
        let mut next = self.clone();
        next.advance(env)?;
        Ok(next)
    }

    /// A bound on the memory of a copy of this cut together with what a check of it takes
    /// while it runs.
    pub(crate) fn memory(&self) -> u64 {
        size_of::<StreamCut>() as u64
            + map_memory::<Uuid, u64>(self.heads.len())
            + self.settings_tag.as_ref().map_or(0, |t| t.len() + BLOCK) as u64
            + self.term.as_ref().map_or(0, |t| t.identities.memory())
    }

    /// Become the cut after `env`, as [`follow`](Self::follow) returns it, without a copy of
    /// this one. A cut that refused a record is not used again.
    pub(crate) fn advance(&mut self, env: &EnvelopeV2) -> Result<()> {
        self.check()?;
        env.verify()?;
        let h = &env.header;
        let expected = self.next_header()?;
        if h.stream_id != self.stream_id {
            return Err(Error::Diverged(format!(
                "streamPos {} belongs to stream {}, expected {}",
                h.stream_pos, h.stream_id, self.stream_id
            )));
        }
        if h.stream_pos != expected.stream_pos {
            return Err(Error::Conflict(format!(
                "streamPos {} does not follow {}",
                h.stream_pos, self.stream_pos
            )));
        }
        if h.parent_record_hash != self.record_hash {
            return Err(Error::Diverged(format!(
                "recordHash chain break at streamPos {}",
                h.stream_pos
            )));
        }
        if let EventV2::TermStart(t) = &env.event {
            let head = self.heads[&self.dataset_id];
            if self.heads.len() != 1 || t.identities.members.len() != 1 {
                return Err(Error::Unsupported(
                    "a term start of an ordered family with branches".into(),
                ));
            }
            // The whole new map follows from the map before it, so no earlier identity or
            // fork can be rewritten under a valid predecessor digest.
            if t.previous_dataset_id != self.dataset_id
                || !t.identities.is_promoted_from(
                    self.identities()?.as_ref(),
                    h.dataset_id,
                    head,
                    self.stream_pos,
                )?
            {
                return Err(Error::Diverged(format!(
                    "the term start at streamPos {} replaces another history",
                    h.stream_pos
                )));
            }
            // An unfenced stream may start a fenced term, and a fenced one only a later
            // term of the same incarnation.
            if self.fencing_epoch != 0
                && (h.cluster_incarnation != self.cluster_incarnation
                    || h.fencing_epoch <= self.fencing_epoch)
            {
                return Err(Error::Diverged(format!(
                    "the term start at streamPos {} does not advance the term",
                    h.stream_pos
                )));
            }
            self.dataset_id = h.dataset_id;
            self.lineage = h.lineage;
            self.cluster_incarnation = h.cluster_incarnation;
            self.fencing_epoch = h.fencing_epoch;
            self.marker_pos = h.stream_pos;
            self.heads = BTreeMap::from([(h.dataset_id, head)]);
            self.term = Some(TermEvidence {
                decision: t.decision,
                identities: t.identities.clone(),
            });
            self.place(h.stream_pos, env.record_hash);
            return self.check();
        }
        if (
            h.dataset_id,
            h.lineage,
            h.cluster_incarnation,
            h.fencing_epoch,
        ) != (
            expected.dataset_id,
            expected.lineage,
            expected.cluster_incarnation,
            expected.fencing_epoch,
        ) {
            return Err(Error::Diverged(format!(
                "streamPos {} has another identity or term, which only a term start changes",
                h.stream_pos
            )));
        }
        match &env.event {
            EventV2::DataCommit(c) => self.move_head(h.stream_pos, c.branch_id, c.commit.seq)?,
            EventV2::SettingsUpdate(s) => {
                if self.settings_tag.as_deref().unwrap_or("") != s.previous_tag {
                    return Err(Error::Diverged(format!(
                        "the settings at streamPos {} replace another version",
                        h.stream_pos
                    )));
                }
                self.settings_tag = Some(s.tag.clone());
            }
            other => {
                return Err(Error::Unsupported(format!(
                    "this release does not apply a {} record",
                    other.name()
                )));
            }
        }
        self.place(h.stream_pos, env.record_hash);
        self.check()
    }

    /// Take the position and hash of the record that this cut just followed.
    fn place(&mut self, pos: u64, hash: Hash) {
        self.stream_pos = pos;
        self.record_hash = hash;
        self.anchor = AnchorKind::Chain;
    }

    /// The identities at this cut. Without a term start they are main's alone, which the
    /// lineage must confirm.
    fn identities(&self) -> Result<Cow<'_, IdentityMap>> {
        if let Some(t) = &self.term {
            return Ok(Cow::Borrowed(&t.identities));
        }
        let first = IdentityMap::genesis(self.dataset_id);
        if first.digest()? != self.lineage {
            return Err(Error::Unsupported(
                "a term start after a cut that does not hold its own identities".into(),
            ));
        }
        Ok(Cow::Owned(first))
    }

    /// Move the head of `branch_id` to `seq`, the commit at position `at`.
    fn move_head(&mut self, at: u64, branch_id: Uuid, seq: u64) -> Result<()> {
        let head = self.heads.get_mut(&branch_id).ok_or_else(|| {
            Error::Diverged(format!(
                "streamPos {at} commits to the unknown branch {branch_id}"
            ))
        })?;
        if head.checked_add(1) != Some(seq) {
            return Err(Error::Diverged(format!(
                "streamPos {at} is commit {seq} of a branch at commit {head}"
            )));
        }
        *head = seq;
        Ok(())
    }

    /// Move past the data commit that `stamp` places, known only by its log transaction.
    /// It checks what [`follow`](Self::follow) checks of a commit's place in the stream.
    pub(crate) fn follow_stamp(
        &mut self,
        stamp: &RecordStamp,
        branch_id: Uuid,
        seq: u64,
        payload_digest: &Hash,
    ) -> Result<()> {
        let h = self.next_header()?;
        if stamp.stream_pos != h.stream_pos {
            return Err(Error::Conflict(format!(
                "streamPos {} does not follow {}",
                stamp.stream_pos, self.stream_pos
            )));
        }
        if (stamp.fencing_epoch, stamp.cluster_incarnation)
            != (h.fencing_epoch, h.cluster_incarnation)
        {
            return Err(Error::Diverged(format!(
                "streamPos {} belongs to another term",
                h.stream_pos
            )));
        }
        if h.record_hash(DATA_COMMIT, payload_digest) != stamp.record_hash {
            return Err(Error::Diverged(format!(
                "streamPos {} does not chain to its parent",
                h.stream_pos
            )));
        }
        self.move_head(h.stream_pos, branch_id, seq)?;
        self.place(h.stream_pos, stamp.record_hash);
        Ok(())
    }

    /// Check a whole page and return the cut after it.
    pub fn follow_page(&self, page: &[EnvelopeV2]) -> Result<StreamCut> {
        let mut cut = self.clone();
        for env in page {
            cut.advance(env)?;
        }
        Ok(cut)
    }

    /// The canonical bytes: the record header with the cut's own hash where a record has its
    /// parent, then the fields of a checkpoint.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.check()?;
        let mut e = Enc(Vec::new());
        RecordHeader {
            stream_id: self.stream_id,
            dataset_id: self.dataset_id,
            lineage: self.lineage,
            stream_pos: self.stream_pos,
            parent_record_hash: self.record_hash,
            cluster_incarnation: self.cluster_incarnation,
            fencing_epoch: self.fencing_epoch,
        }
        .encode(&mut e, &self.record_hash);
        e.u64(self.marker_pos);
        e.u8(self.anchor.code());
        e.u64(self.heads.len() as u64);
        for (id, seq) in &self.heads {
            e.id(*id);
            e.u64(*seq);
        }
        e.u64(self.control_seq);
        e.option(self.settings_tag.as_ref(), |e, t| e.bytes(t.as_bytes()));
        e.option(self.term.as_ref(), |e, t| {
            e.raw(&t.decision);
            t.identities.encode(e);
        });
        Ok(e.0)
    }

    pub fn decode(bytes: &[u8]) -> Result<StreamCut> {
        Self::decode_within(bytes, &unlimited).map(|(cut, _)| cut)
    }

    /// [`decode`](Self::decode) with the memory of the cut beside its own size, which
    /// `admit` sees grow before each allocation.
    pub(crate) fn decode_within(bytes: &[u8], admit: Admit) -> Result<(StreamCut, u64)> {
        let mut d = Dec::new(bytes, admit);
        let h = RecordHeader::decode(&mut d)?;
        let cut = StreamCut {
            stream_id: h.stream_id,
            dataset_id: h.dataset_id,
            lineage: h.lineage,
            stream_pos: h.stream_pos,
            record_hash: h.parent_record_hash,
            cluster_incarnation: h.cluster_incarnation,
            fencing_epoch: h.fencing_epoch,
            marker_pos: d.u64()?,
            anchor: {
                let code = d.u8()?;
                AnchorKind::ALL
                    .into_iter()
                    .find(|a| a.code() == code)
                    .ok_or_else(|| corrupt(format!("unknown anchor kind {code}")))?
            },
            heads: d.map(Dec::id, Dec::u64)?,
            control_seq: d.u64()?,
            settings_tag: d.option(Dec::string)?,
            term: d.option(|d| {
                Ok(TermEvidence {
                    decision: d.hash()?,
                    identities: IdentityMap::decode(d)?,
                })
            })?,
        };
        d.end()?;
        cut.check()?;
        Ok((cut, d.taken))
    }
}

// ------------------------------------------------------------ wire ------

fn to_hex(bytes: &[u8]) -> Term {
    xsd_string(&hex_encode(bytes))
}

fn from_hex(s: &str) -> Result<Vec<u8>> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(corrupt("a header is not lowercase hexadecimal")),
    };
    if !s.len().is_multiple_of(2) || s.len() / 2 > MAX_PAYLOAD {
        return Err(corrupt("the payload header has a bad length"));
    }
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| Ok(digit(p[0])? << 4 | digit(p[1])?))
        .collect()
}

/// Write one format 2 record as RDF Patch rows, text or binary. A data commit frames its
/// quads in a transaction, and every other record ends with a segment row.
pub fn write_envelope_v2<W: Write>(w: &mut PatchWriter<W>, env: &EnvelopeV2) -> Result<()> {
    env.verify()?;
    let h = &env.header;
    w.header_term(
        "replicationFormat",
        &xsd_integer(u64::from(RECORD_FORMAT_V2)),
    )?;
    w.header_term("streamId", &xsd_string(&h.stream_id.to_string()))?;
    w.header_term("datasetId", &xsd_string(&h.dataset_id.to_string()))?;
    w.header_term("lineage", &to_hex(&h.lineage))?;
    w.header_term("streamPos", &xsd_integer(h.stream_pos))?;
    w.header_term("parentRecordHash", &to_hex(&h.parent_record_hash))?;
    w.header_term(
        "clusterIncarnation",
        &xsd_string(&h.cluster_incarnation.to_string()),
    )?;
    w.header_term("fencingEpoch", &xsd_integer(h.fencing_epoch))?;
    w.header_term("recordHash", &to_hex(&env.record_hash))?;
    w.header_term("variant", &xsd_string(env.event.name()))?;
    w.header_term("payload", &to_hex(&env.event.payload()?))?;
    match &env.body {
        Body::Changes(changes) => {
            w.begin()?;
            for (op, q) in changes {
                w.change(*op, q)?;
            }
            w.commit()?;
        }
        Body::Copy => {
            w.header_term("transfer", &xsd_string("copy"))?;
            w.row(&PatchRow::Segment)?;
        }
        Body::None => w.row(&PatchRow::Segment)?,
    }
    Ok(())
}

/// A page of records, all of one format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordPage {
    V1(Vec<ReplicationEnvelope>),
    V2(Vec<EnvelopeV2>),
}

/// Read a page of either format. The caller buffers the page, which its transport already
/// bounds, because a format 1 page is handed to the format 1 reader from its first byte.
/// An empty page is an empty format 1 page.
pub fn read_records(bytes: &[u8], binary: bool, fallback_dataset_id: Uuid) -> Result<RecordPage> {
    let mut format = None;
    for row in PatchReader::new(bytes, binary) {
        match row? {
            PatchRow::Header(k, v) if k == "replicationFormat" => {
                format = Some(typed_integer(&k, &v)?);
                break;
            }
            PatchRow::Header(..) => {}
            _ => break,
        }
    }
    match format {
        // the format 1 reader reports a missing format in its own words
        None | Some(1) => {
            super::read_envelopes(bytes, binary, fallback_dataset_id).map(RecordPage::V1)
        }
        Some(2) => read_envelopes_v2(bytes, binary).map(RecordPage::V2),
        Some(v) => Err(unknown_format(v)),
    }
}

/// Decode format 2 records, each verified against its hash. Every header a record needs
/// appears exactly once and no other header is accepted.
pub fn read_envelopes_v2<R: Read>(reader: R, binary: bool) -> Result<Vec<EnvelopeV2>> {
    let mut out = Vec::new();
    let mut headers: BTreeMap<String, Term> = BTreeMap::new();
    let mut changes: Option<Vec<(DiffOp, Quad)>> = None;
    for row in PatchReader::new(reader, binary) {
        match (row?, &mut changes) {
            (PatchRow::Header(k, v), None) => {
                if headers.insert(k.clone(), v).is_some() {
                    return Err(corrupt(format!("duplicate header '{k}'")));
                }
            }
            (PatchRow::Begin, None) => changes = Some(Vec::new()),
            (PatchRow::Add(q), Some(c)) => c.push((DiffOp::Add, q)),
            (PatchRow::Delete(q), Some(c)) => c.push((DiffOp::Remove, q)),
            (PatchRow::Commit, Some(_)) => {
                let body = Body::Changes(changes.take().expect("an open transaction"));
                out.push(build(std::mem::take(&mut headers), Some(body))?);
            }
            (PatchRow::Segment, None) => out.push(build(std::mem::take(&mut headers), None)?),
            (row, _) => {
                return Err(corrupt(format!("a {} row is out of place", row.code())));
            }
        }
    }
    if changes.is_some() || !headers.is_empty() {
        return Err(corrupt("the stream ends inside a record"));
    }
    Ok(out)
}

fn typed_integer(name: &str, t: &Term) -> Result<u64> {
    let bad = || corrupt(format!("header '{name}' is no integer"));
    match t {
        Term::Literal(l) if l.datatype() == oxrdf::vocab::xsd::INTEGER => {
            let v: u64 = l.value().parse().map_err(|_| bad())?;
            // one spelling for each value
            if v.to_string() == l.value() {
                Ok(v)
            } else {
                Err(bad())
            }
        }
        _ => Err(bad()),
    }
}

fn build(mut headers: BTreeMap<String, Term>, changes: Option<Body>) -> Result<EnvelopeV2> {
    fn take(headers: &mut BTreeMap<String, Term>, name: &str) -> Result<Term> {
        headers
            .remove(name)
            .ok_or_else(|| corrupt(format!("missing header '{name}'")))
    }
    fn string(headers: &mut BTreeMap<String, Term>, name: &str) -> Result<String> {
        let t = take(headers, name)?;
        match &t {
            Term::Literal(l) if l.datatype() == oxrdf::vocab::xsd::STRING => {
                Ok(term_str(&t).expect("a literal has a value").to_string())
            }
            _ => Err(corrupt(format!("header '{name}' is no string"))),
        }
    }
    fn integer(headers: &mut BTreeMap<String, Term>, name: &str) -> Result<u64> {
        typed_integer(name, &take(headers, name)?)
    }
    fn hash(headers: &mut BTreeMap<String, Term>, name: &str) -> Result<Hash> {
        let s = string(headers, name)?;
        let h = hex_decode_32(&s)?;
        if hex_encode(&h) != s {
            return Err(corrupt(format!("header '{name}' is not lowercase")));
        }
        Ok(h)
    }
    fn id(headers: &mut BTreeMap<String, Term>, name: &str) -> Result<Uuid> {
        let s = string(headers, name)?;
        Uuid::parse_str(&s)
            .ok()
            .filter(|id| id.to_string() == s)
            .ok_or_else(|| corrupt(format!("header '{name}' is no UUID")))
    }
    let h = &mut headers;
    let format = integer(h, "replicationFormat")?;
    if format != u64::from(RECORD_FORMAT_V2) {
        return Err(unknown_format(format));
    }
    let header = RecordHeader {
        stream_id: id(h, "streamId")?,
        dataset_id: id(h, "datasetId")?,
        lineage: hash(h, "lineage")?,
        stream_pos: integer(h, "streamPos")?,
        parent_record_hash: hash(h, "parentRecordHash")?,
        cluster_incarnation: id(h, "clusterIncarnation")?,
        fencing_epoch: integer(h, "fencingEpoch")?,
    };
    let record_hash = hash(h, "recordHash")?;
    let variant = string(h, "variant")?;
    let tag = EventV2::tag_of_name(&variant).ok_or_else(|| {
        Error::Unsupported(format!(
            "replication record format 2: unknown variant '{variant}'"
        ))
    })?;
    let event = EventV2::from_payload(tag, &from_hex(&string(h, "payload")?)?)?;
    let body = match changes {
        Some(body) => body,
        None if h.contains_key("transfer") => {
            if string(h, "transfer")? != "copy" {
                return Err(corrupt("unknown transfer mode"));
            }
            Body::Copy
        }
        None => Body::None,
    };
    if let Some(name) = headers.keys().next() {
        return Err(corrupt(format!("unknown header '{name}'")));
    }
    let env = EnvelopeV2 {
        header,
        event,
        body,
        record_hash,
    };
    env.verify()?;
    Ok(env)
}

#[cfg(test)]
mod tests;
