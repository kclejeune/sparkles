//! The order of one family's commits, and the journal of the events that no commit carries
//! (spec F10 §13.2, D1).
//!
//! A family is main and its branches. Each member has its own log, writer and group commit,
//! so two members synchronize at the same time and finish in either order. The
//! [`FamilySequencer`] gives their commits one order: a sealed batch claims consecutive
//! positions just before it is written, and its record hashes chain from the batch before
//! it. A position becomes visible only when every position before it is durable and visible,
//! so a reader of the stream never sees a hole.
//!
//! The stamped transaction in a member's log is the durable allocation of its position.
//! There is no counter on disk. [`recover`] rebuilds the order after a crash: it merges the
//! stamped transactions and the journal by position and keeps the longest unbroken prefix.
//!
//! `family.log` holds what no member's log can: a checkpoint of the order, then settings,
//! lifecycle, control and term events, each a complete record. An event is one append and
//! one sync, and nothing else commits its position.

use crate::access::Preparation;
use crate::budgeted::Control;
use crate::error::{Error, Result};
use crate::replication::v2::{
    EnvelopeV2, EventV2, MAX_EVENT, RecordHeader, RecordStamp, StreamCut,
};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

pub mod stamp;

/// The journal's file name in the dataset root.
pub const FAMILY_LOG_FILE: &str = "family.log";

/// The version in the journal's header.
pub const FAMILY_LOG_VERSION: u32 = 1;

const MAGIC: [u8; 8] = *b"\x89SPKFAM\n";
const HEADER: usize = 32;
const FRAME_VERSION: u8 = 1;
const CHECKPOINT: u8 = 0;
const EVENT: u8 = 1;

/// The largest frame body, version and kind included.
const MAX_BODY: usize = 64 << 20;

/// The bytes of a frame besides its payload: the length, version, kind and checksum.
const FRAME_FIXED: usize = 10;

/// The largest frame of an event. An append writes one, so no more bytes than this can be
/// torn. A checkpoint may be larger, and only the atomic installation writes one.
const MAX_APPEND: u64 = (MAX_EVENT + FRAME_FIXED) as u64;

const _: () = assert!(MAX_EVENT + 2 <= MAX_BODY);

/// The largest journal, for its writer and its reader. Rotation keeps it far below.
const MAX_LOG: u64 = 1 << 30;

type Hash = [u8; 32];

fn poisoned(why: &str) -> Error {
    Error::Io(std::io::Error::other(format!(
        "the family's commit order stopped after a failed commit; reopen the dataset: {why}"
    )))
}

// ------------------------------------------------------------ sequencer ------

/// What a commit contributes to its record hash before it has a position.
#[derive(Clone, Copy, Debug)]
pub struct Prepared {
    pub tag: u8,
    pub payload_digest: Hash,
}

#[derive(Debug)]
struct Range {
    first: u64,
    last: u64,
    durable: bool,
}

struct State {
    /// The header of the next record, whose parent is the last allocated hash.
    next: RecordHeader,
    exposed: u64,
    /// Claimed ranges that are not completely visible, in position order.
    ranges: VecDeque<Range>,
    /// An exclusive turn is held, so no range is claimed.
    exclusive: bool,
    /// The first position that can never become visible in this process, and why.
    failed: Option<(u64, String)>,
}

impl State {
    fn durable(&self) -> u64 {
        self.ranges
            .iter()
            .take_while(|r| r.durable)
            .last()
            .map_or(self.exposed, |r| r.last)
    }

    fn check(&self) -> Result<()> {
        match &self.failed {
            Some((_, why)) => Err(poisoned(why)),
            None => Ok(()),
        }
    }

    /// Give the positions from `first` up as lost. Earlier ranges finish normally.
    fn fail(&mut self, first: u64, why: &str) {
        if self.failed.as_ref().is_none_or(|(at, _)| first < *at) {
            self.failed = Some((first, why.to_string()));
        }
    }
}

/// The order of one family in this process. The mutex covers the bookkeeping and the chain
/// hashes of a batch, and never a file operation, a callback or a wait for a member.
pub struct FamilySequencer {
    state: Mutex<State>,
    changed: Condvar,
}

impl FamilySequencer {
    /// Continue the order after `cut`, which is durable and visible.
    pub fn new(cut: &StreamCut) -> Result<Arc<FamilySequencer>> {
        cut.check()?;
        Ok(Arc::new(FamilySequencer {
            state: Mutex::new(State {
                next: cut.next_header()?,
                exposed: cut.stream_pos,
                ranges: VecDeque::new(),
                exclusive: false,
                failed: None,
            }),
            changed: Condvar::new(),
        }))
    }

    /// The last visible position.
    pub fn exposed(&self) -> u64 {
        self.state.lock().exposed
    }

    /// The last position with no missing predecessor on disk.
    pub fn durable(&self) -> u64 {
        self.state.lock().durable()
    }

    /// Claim the next positions for a sealed batch, in the batch's order. It waits only for
    /// an exclusive turn to end. The caller fills each transaction's stamp, writes and
    /// synchronizes the batch, and then reports [`ReservedFence::durable`]. Dropping the
    /// fence before all of it is visible stops the order at the batch's first position.
    pub fn reserve(self: &Arc<Self>, batch: &[Prepared]) -> Result<ReservedFence> {
        let mut state = self.state.lock();
        while state.exclusive && state.failed.is_none() {
            self.changed.wait(&mut state);
        }
        self.claim(&mut state, batch)
    }

    /// Hold the order alone, for a commit that keeps locks from its writer to its
    /// publication. `Ok(None)` means that another member is between its claim and its
    /// publication. The caller must take the turn before those locks: it backs out and
    /// waits with [`wait_idle`](Self::wait_idle), or reports a busy writer.
    pub fn try_exclusive(self: &Arc<Self>) -> Result<Option<ExclusiveTurn>> {
        let mut state = self.state.lock();
        state.check()?;
        if state.exclusive || !state.ranges.is_empty() {
            return Ok(None);
        }
        state.exclusive = true;
        Ok(Some(ExclusiveTurn {
            order: self.clone(),
        }))
    }

    /// Wait until no range is claimed and no turn is held, or the order failed.
    pub fn wait_idle(&self) -> Result<()> {
        let mut state = self.state.lock();
        while (state.exclusive || !state.ranges.is_empty()) && state.failed.is_none() {
            self.changed.wait(&mut state);
        }
        state.check()
    }

    fn claim(self: &Arc<Self>, state: &mut State, batch: &[Prepared]) -> Result<ReservedFence> {
        state.check()?;
        let first = state.next.stream_pos;
        // The position after the batch must exist too, since the next header names it.
        let next_pos = first
            .checked_add(batch.len() as u64)
            .filter(|_| !batch.is_empty())
            .ok_or_else(|| Error::Conflict("the family has no stream position left".into()))?;
        let mut stamps = Vec::with_capacity(batch.len());
        for p in batch {
            let record_hash = state.next.record_hash(p.tag, &p.payload_digest);
            stamps.push(RecordStamp {
                stream_pos: state.next.stream_pos,
                fencing_epoch: state.next.fencing_epoch,
                cluster_incarnation: state.next.cluster_incarnation,
                record_hash,
            });
            state.next.stream_pos += 1;
            state.next.parent_record_hash = record_hash;
        }
        state.ranges.push_back(Range {
            first,
            last: next_pos - 1,
            durable: false,
        });
        Ok(ReservedFence {
            order: self.clone(),
            stamps,
            first,
            last: next_pos - 1,
            _turn: None,
        })
    }
}

/// The right to claim one range while no other member can (see
/// [`FamilySequencer::try_exclusive`]).
pub struct ExclusiveTurn {
    order: Arc<FamilySequencer>,
}

impl ExclusiveTurn {
    /// Claim the turn's range. The turn ends when the fence does.
    pub fn reserve(self, batch: &[Prepared]) -> Result<ReservedFence> {
        let claimed = self.order.claim(&mut self.order.state.lock(), batch);
        claimed.map(|mut fence| {
            fence._turn = Some(self);
            fence
        })
    }

    /// The header of the record that this turn will claim, for an event that needs its
    /// position and parent in its own encoding.
    pub fn next_header(&self) -> RecordHeader {
        self.order.state.lock().next
    }
}

impl Drop for ExclusiveTurn {
    fn drop(&mut self) {
        self.order.state.lock().exclusive = false;
        self.order.changed.notify_all();
    }
}

/// A claimed range, from its allocation to its publication.
#[must_use = "dropping an unfinished fence stops the family's order"]
pub struct ReservedFence {
    order: Arc<FamilySequencer>,
    stamps: Vec<RecordStamp>,
    first: u64,
    last: u64,
    // dropped after the fence's own bookkeeping, which runs in `Drop`
    _turn: Option<ExclusiveTurn>,
}

impl ReservedFence {
    /// The stamps of the batch's transactions, in order.
    pub fn stamps(&self) -> &[RecordStamp] {
        &self.stamps
    }

    /// Report that the whole batch, with everything recovery needs to replay it, is on disk.
    pub fn durable(&self) {
        let mut state = self.order.state.lock();
        if let Some(r) = state.ranges.iter_mut().find(|r| r.first == self.first) {
            r.durable = true;
        }
        drop(state);
        self.order.changed.notify_all();
    }

    /// Wait until every earlier position is visible and this batch is durable. The caller
    /// must hold no lock that an earlier batch needs to publish. An earlier failure ends
    /// the wait with an error, because this batch can then never be visible.
    pub fn await_turn(&self) -> Result<()> {
        let mut state = self.order.state.lock();
        loop {
            if let Some((at, why)) = &state.failed
                && *at <= self.first
            {
                return Err(poisoned(why));
            }
            let front = state.ranges.front().expect("this fence's own range");
            if front.first == self.first && front.durable {
                return Ok(());
            }
            self.order.changed.wait(&mut state);
        }
    }

    /// Make `pos` visible after its commit was published. Positions become visible one at a
    /// time and in order, and the last one ends the fence's claim.
    pub fn expose(&self, pos: u64) -> Result<()> {
        let mut state = self.order.state.lock();
        let at_front = state
            .ranges
            .front()
            .is_some_and(|r| r.first == self.first && r.durable);
        if !at_front || state.exposed.checked_add(1) != Some(pos) || pos > self.last {
            return Err(Error::Invalid(format!(
                "position {pos} is not the next visible position"
            )));
        }
        state.exposed = pos;
        if pos == self.last {
            state.ranges.pop_front();
        }
        drop(state);
        self.order.changed.notify_all();
        Ok(())
    }
}

impl Drop for ReservedFence {
    fn drop(&mut self) {
        let mut state = self.order.state.lock();
        if state.exposed < self.last {
            // The batch may be on disk in part. Its positions are never used again in
            // this process, and nothing after them can become visible.
            let from = self.first.max(state.exposed + 1);
            state.fail(from, "a claimed commit was not published");
        }
        drop(state);
        self.order.changed.notify_all();
    }
}

// ------------------------------------------------------------ recovery ------

/// One durable record found on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// A stamped transaction of the log of `branch_id`, which committed `seq`.
    Commit {
        stamp: RecordStamp,
        branch_id: Uuid,
        seq: u64,
        payload_digest: Hash,
    },
    /// An event of the journal, which is never a data commit.
    Event(Arc<EnvelopeV2>),
}

impl Found {
    fn pos(&self) -> u64 {
        match self {
            Found::Commit { stamp, .. } => stamp.stream_pos,
            Found::Event(e) => e.header.stream_pos,
        }
    }
}

/// The order that survived a crash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovered {
    pub stream_pos: u64,
    pub record_hash: Hash,
    /// How many records of each source belong to the order. The rest of a source is
    /// removed before the family opens.
    pub keep: Vec<usize>,
}

/// How many records are read between two checks for cancellation.
const POLL: usize = 1 << 12;

/// Merge the records of `sources`, each in its own file's order, after `cut`, and keep the
/// longest prefix without a hole.
///
/// A crash loses only bytes that no sync covered, so a hole is legitimate exactly when no
/// evidence shows its position durable. `required` is the highest position that such
/// evidence names: a published catalog entry, an applied cut, a selected base, or a later
/// record written after a completed fence. A hole at or below it, two records at one
/// position on either side of the hole, a source out of order, and a record that a
/// follower at the same cut would refuse are corruption, and nothing is repaired. So is a
/// data commit among the events, wherever it is, because the journal never holds one. An
/// event that this release does not apply is unsupported.
///
/// `control` cancels the merge and admits what it holds beside the sources: a few words for
/// each source, one cut, and the identities and settings tag of the record being applied.
pub fn recover(
    cut: &StreamCut,
    sources: &[Vec<Found>],
    required: u64,
    control: &Preparation,
) -> Result<Recovered> {
    recover_with(cut, sources, required, control)
}

pub(crate) fn recover_with<C: Control>(
    cut: &StreamCut,
    sources: &[Vec<Found>],
    required: u64,
    control: &C,
) -> Result<Recovered> {
    let damage = |what: String| Error::Corrupt(format!("the family's commit order: {what}"));
    let mut steps = 0usize;
    let mut poll = || {
        steps += 1;
        if steps % POLL == 1 {
            control.check(0)?;
        }
        Ok::<_, Error>(())
    };
    let held = 2 * size_of_val(sources) as u64;
    control.check(held + cut.memory())?;
    cut.check()?;
    for s in sources {
        // Checking a data commit takes memory for each of its quads, which nothing here
        // admits, so it is refused before any event is checked.
        for f in s {
            poll()?;
            if let Found::Event(e) = f
                && matches!(e.event, EventV2::DataCommit(_))
            {
                return Err(damage(format!(
                    "the data commit at position {} is not a journal event",
                    f.pos()
                )));
            }
        }
        for w in s.windows(2) {
            poll()?;
            if w[0].pos() >= w[1].pos() {
                return Err(damage("a log's positions go backwards".into()));
            }
        }
    }
    let mut next = cut.clone();
    // Records at or before the cut are already part of it. The caller has checked the cut.
    let mut keep: Vec<usize> = sources
        .iter()
        .map(|s| s.partition_point(|f| f.pos() <= cut.stream_pos))
        .collect();
    while let Some(at) = next.stream_pos.checked_add(1) {
        poll()?;
        let mut holders =
            (0..sources.len()).filter(|&i| sources[i].get(keep[i]).is_some_and(|f| f.pos() == at));
        let Some(i) = holders.next() else { break };
        if holders.next().is_some() {
            return Err(damage(format!("two records claim position {at}")));
        }
        // The rules of a follower decide here too, so recovery keeps no record that the
        // stream would refuse.
        let followed = match &sources[i][keep[i]] {
            Found::Commit {
                stamp,
                branch_id,
                seq,
                payload_digest,
            } => next.follow_stamp(stamp, *branch_id, *seq, payload_digest),
            Found::Event(e) => {
                control.check(held + next.memory() + e.advance_memory())?;
                next.advance(e)
            }
        };
        followed.map_err(|e| match e {
            Error::Unsupported(_) => e,
            e => damage(e.to_string()),
        })?;
        keep[i] += 1;
    }
    // Positions after the hole were allocated once too. Two records at one of them are a
    // fork that the hole would otherwise hide.
    let mut after = keep.clone();
    let mut before = None;
    while let Some((at, i)) = (0..sources.len())
        .filter_map(|i| sources[i].get(after[i]).map(|f| (f.pos(), i)))
        .min()
    {
        poll()?;
        if before == Some(at) {
            return Err(damage(format!("two records claim position {at}")));
        }
        before = Some(at);
        after[i] += 1;
    }
    if next.stream_pos < required {
        return Err(damage(format!(
            "position {} is missing, and position {required} was already durable",
            next.stream_pos + 1
        )));
    }
    Ok(Recovered {
        stream_pos: next.stream_pos,
        record_hash: next.record_hash,
        keep,
    })
}

// ------------------------------------------------------------ journal ------

/// What a journal file holds, read without changing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalImage {
    pub checkpoint: StreamCut,
    /// The events after the checkpoint, with the file length that ends each.
    pub events: Vec<(Arc<EnvelopeV2>, u64)>,
    /// The length of the header and the checkpoint.
    pub base_len: u64,
    /// The length of the complete frames. Bytes after it are an interrupted append.
    pub valid_len: u64,
    pub file_len: u64,
}

fn header_bytes(stream: Uuid) -> [u8; HEADER] {
    let mut h = [0; HEADER];
    h[..8].copy_from_slice(&MAGIC);
    h[8..12].copy_from_slice(&FAMILY_LOG_VERSION.to_le_bytes());
    h[12..28].copy_from_slice(stream.as_bytes());
    let crc = crate::commit::crc32_of(&[&h[..28]]);
    h[28..].copy_from_slice(&crc.to_le_bytes());
    h
}

fn frame(kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let len = payload.len() + 2;
    if len > MAX_BODY {
        return Err(Error::Invalid(format!(
            "a family event of {len} bytes exceeds the limit of {MAX_BODY}"
        )));
    }
    let mut out = Vec::with_capacity(payload.len() + FRAME_FIXED);
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(&[FRAME_VERSION, kind]);
    out.extend_from_slice(payload);
    let crc = crate::commit::crc32_of(&[&out]);
    out.extend_from_slice(&crc.to_le_bytes());
    Ok(out)
}

/// The body of the frame at the start of `bytes`, when it is complete and its checksum
/// matches.
fn sealed_body(bytes: &[u8]) -> Option<&[u8]> {
    let len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    if !(2..=MAX_BODY).contains(&len) {
        return None;
    }
    let crc = u32::from_le_bytes(bytes.get(4 + len..8 + len)?.try_into().ok()?);
    (crate::commit::crc32_of(&[&bytes[..4 + len]]) == crc).then(|| &bytes[4..4 + len])
}

/// The end of a journal's order, which the next event follows.
#[derive(Clone, Copy)]
struct End {
    stream: Uuid,
    pos: u64,
    hash: Hash,
}

impl End {
    fn of(cut: &StreamCut) -> End {
        End {
            stream: cut.stream_id,
            pos: cut.stream_pos,
            hash: cut.record_hash,
        }
    }

    /// The end after `event`. Commits in the members' logs may take positions between two
    /// events, and an event right after another one chains to it.
    fn after(self, event: &EnvelopeV2) -> Result<End> {
        let h = &event.header;
        if h.stream_id != self.stream
            || h.stream_pos <= self.pos
            || (h.stream_pos - 1 == self.pos && h.parent_record_hash != self.hash)
        {
            return Err(Error::Invalid(format!(
                "the family event at position {} does not follow position {}",
                h.stream_pos, self.pos
            )));
        }
        Ok(End {
            stream: self.stream,
            pos: h.stream_pos,
            hash: event.record_hash,
        })
    }
}

/// The memory of a decoded event besides what its fields point to, with the counts of its
/// [`Arc`] and the allocator's own part.
const EVENT_SIZE: u64 = size_of::<EnvelopeV2>() as u64 + 32;

/// How many bytes are read between two checks for cancellation.
const CHUNK: u64 = 1 << 20;

/// Append `n` bytes of `r` to `buf`. `held` is what the caller already holds beside `buf`.
fn fill<C: Control>(
    r: &mut impl Read,
    buf: &mut Vec<u8>,
    n: u64,
    control: &C,
    held: u64,
) -> Result<()> {
    let (need, have) = (buf.len() as u64 + n, buf.capacity() as u64);
    // a buffer that grows may be copied, so both exist for a moment
    control.check(held + have + if need > have { need } else { 0 })?;
    buf.try_reserve_exact(n as usize)
        .map_err(|_| Error::Invalid("cannot allocate a family journal frame".into()))?;
    let mut left = n;
    while left > 0 {
        control.check(0)?;
        let got = Read::by_ref(r).take(left.min(CHUNK)).read_to_end(buf)? as u64;
        if got == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
        left -= got;
    }
    Ok(())
}

/// Decode a journal of `file_len` bytes frame by frame, holding one frame besides the
/// events. An append is synchronized before the next one starts, so only the last frame can
/// be incomplete. A damaged frame with a complete frame of the same stream anywhere after
/// it, or at the start of more bytes than one append writes, is therefore corruption and not
/// an interrupted append. So is a damaged checkpoint, which no append writes.
///
/// `control` cancels the read, and it admits the frame and everything decoded so far before
/// each allocation. The caller accounts for the image that it keeps.
fn scan<C: Control>(
    r: &mut impl Read,
    file_len: u64,
    path: &Path,
    control: &C,
) -> Result<JournalImage> {
    let damage = |what: &str| Error::Corrupt(format!("{}: {what}", path.display()));
    if file_len > MAX_LOG {
        return Err(damage(&format!(
            "{file_len} bytes exceed the limit of {MAX_LOG}"
        )));
    }
    let mut head = Vec::new();
    fill(r, &mut head, file_len.min(HEADER as u64), control, 0)?;
    if head.len() < 12 || head[..8] != MAGIC {
        return Err(damage("damaged header"));
    }
    let version = u32::from_le_bytes(head[8..12].try_into().expect("four bytes"));
    if version != FAMILY_LOG_VERSION {
        return Err(Error::Unsupported(format!(
            "{} has version {version}; Sparkles {} reads version {FAMILY_LOG_VERSION}",
            path.display(),
            crate::formats::SPARKLES_VERSION
        )));
    }
    if head.len() < HEADER {
        return Err(damage("damaged header"));
    }
    let stream = Uuid::from_slice(&head[12..28]).expect("sixteen bytes");
    if head[..] != header_bytes(stream) {
        return Err(damage("damaged header"));
    }
    let mut at = HEADER as u64;
    let mut held = head.capacity() as u64;
    let mut checkpoint: Option<(StreamCut, End)> = None;
    let mut base_len = 0;
    let mut events: Vec<(Arc<EnvelopeV2>, u64)> = Vec::new();
    while at < file_len {
        let left = file_len - at;
        // a buffer of its own, so a large frame is not held while later ones are decoded
        let mut buf = Vec::new();
        fill(r, &mut buf, left.min(4), control, held)?;
        let body = buf[..]
            .try_into()
            .ok()
            .map(|len| u64::from(u32::from_le_bytes(len)))
            .filter(|len| (2..=MAX_BODY as u64).contains(len) && len + 8 <= left);
        if let Some(len) = body {
            fill(r, &mut buf, len + 4, control, held)?;
        }
        let Some(body) = sealed_body(&buf) else {
            if checkpoint.is_none() {
                return Err(damage("the checkpoint is damaged"));
            }
            if left > MAX_APPEND {
                return Err(damage("more bytes than one append follow a damaged frame"));
            }
            let rest = left - buf.len() as u64;
            fill(r, &mut buf, rest, control, held)?;
            for i in 1..buf.len() {
                if (i as u64).is_multiple_of(CHUNK) {
                    control.check(0)?;
                }
                // a body starts with its version and kind, the record format and the stream
                if buf.get(i + 10..i + 26) == Some(stream.as_bytes()) {
                    control.check(0)?;
                    if sealed_body(&buf[i..]).is_some() {
                        return Err(damage("a damaged frame lies before a complete one"));
                    }
                }
            }
            break;
        };
        if body[0] != FRAME_VERSION || body[1] > EVENT {
            return Err(Error::Unsupported(format!(
                "{}: frame version {} kind {} at byte {at} is unknown to Sparkles {}",
                path.display(),
                body[0],
                body[1],
                crate::formats::SPARKLES_VERSION
            )));
        }
        let frame_len = body.len() as u64 + 8;
        let holding = held + buf.capacity() as u64;
        match (body[1], &mut checkpoint) {
            (CHECKPOINT, None) => {
                let admit = |n: u64| control.check(holding + n);
                let (cut, memory) = StreamCut::decode_within(&body[2..], &admit)?;
                if cut.stream_id != stream {
                    return Err(damage("the checkpoint belongs to another stream"));
                }
                held += memory;
                let end = End::of(&cut);
                checkpoint = Some((cut, end));
                base_len = at + frame_len;
            }
            (EVENT, Some((_, end))) => {
                let slot = size_of::<(Arc<EnvelopeV2>, u64)>() as u64;
                if events.len() == events.capacity() {
                    // the list that grows is held until its items have moved
                    let room = (2 * events.len()).max(4);
                    control.check(holding + room as u64 * slot)?;
                    held += (room - events.len()) as u64 * slot;
                    events.reserve_exact(room - events.len());
                }
                let holding = held + EVENT_SIZE + buf.capacity() as u64;
                control.check(holding)?;
                let admit = |n: u64| control.check(holding + n);
                let (event, memory) = EnvelopeV2::decode_event(&body[2..], &admit)?;
                *end = end.after(&event).map_err(|e| damage(&e.to_string()))?;
                held += EVENT_SIZE + memory;
                events.push((Arc::new(event), at + frame_len));
            }
            _ => return Err(damage("the first frame, and only it, is a checkpoint")),
        }
        at += frame_len;
    }
    let (checkpoint, _) = checkpoint.ok_or_else(|| damage("no checkpoint"))?;
    Ok(JournalImage {
        checkpoint,
        events,
        base_len,
        valid_len: at,
        file_len,
    })
}

/// Read a journal without changing it. `control` cancels the read and bounds the memory of
/// the frame being read and the events decoded so far.
pub fn read_journal(path: &Path, control: &Preparation) -> Result<JournalImage> {
    read_journal_with(path, control)
}

pub(crate) fn read_journal_with<C: Control>(path: &Path, control: &C) -> Result<JournalImage> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    scan(&mut BufReader::new(file), len, path, control)
}

/// The writer of `family.log`.
pub struct FamilyLog {
    path: PathBuf,
    file: File,
    end: End,
    len: u64,
    failed: bool,
}

impl FamilyLog {
    /// Install a journal that starts at `checkpoint` and holds `events`, replacing the file
    /// at once. This creates a journal and rotates one. Every event is checked and encoded
    /// before the file is replaced, one at a time, and a refusal leaves the old file.
    pub fn install<'a>(
        path: &Path,
        checkpoint: &StreamCut,
        events: impl IntoIterator<Item = &'a EnvelopeV2>,
    ) -> Result<FamilyLog> {
        Self::install_within(path, checkpoint, events, MAX_LOG)
    }

    fn install_within<'a>(
        path: &Path,
        checkpoint: &StreamCut,
        events: impl IntoIterator<Item = &'a EnvelopeV2>,
        max: u64,
    ) -> Result<FamilyLog> {
        let mut end = End::of(checkpoint);
        let mut len = 0;
        let mut refused = None;
        let written = crate::fsutil::write_atomic_with(path, |file| {
            let mut put = |bytes: Vec<u8>| {
                len += bytes.len() as u64;
                if len > max {
                    return Err(Error::Conflict(format!(
                        "{} would exceed its limit of {max} bytes",
                        path.display()
                    )));
                }
                Ok(file.write_all(&bytes)?)
            };
            let all = || {
                put(header_bytes(checkpoint.stream_id).to_vec())?;
                put(frame(CHECKPOINT, &checkpoint.encode()?)?)?;
                for e in events {
                    end = end.after(e)?;
                    put(frame(EVENT, &e.encode_event()?)?)?;
                }
                Ok::<_, Error>(())
            };
            all().map_err(|e| {
                refused = Some(e);
                std::io::Error::other("the family journal was not written")
            })
        });
        if let Some(e) = refused {
            return Err(e);
        }
        written?;
        Self::writer(path, end, len)
    }

    /// Open the journal for appending after its first `keep` events. The rest of the file,
    /// events that recovery left out and an interrupted append, is removed and the removal
    /// synchronized before the writer is returned.
    pub fn open(path: &Path, image: &JournalImage, keep: usize) -> Result<FamilyLog> {
        let (end, len) = match keep.checked_sub(1) {
            None => (End::of(&image.checkpoint), image.base_len),
            Some(last) => {
                let (event, len) = image.events.get(last).ok_or_else(|| {
                    Error::Invalid(format!(
                        "{} holds {} events, fewer than {keep}",
                        path.display(),
                        image.events.len()
                    ))
                })?;
                let end = End {
                    stream: image.checkpoint.stream_id,
                    pos: event.header.stream_pos,
                    hash: event.record_hash,
                };
                (end, *len)
            }
        };
        let log = Self::writer(path, end, len)?;
        if log.file.metadata()?.len() != log.len {
            // Windows append handles lack FILE_WRITE_DATA, which truncation needs.
            // Keep normal writes append-only and flush the handle that resized the file.
            #[cfg(windows)]
            {
                let repair = OpenOptions::new().write(true).open(path)?;
                repair.set_len(log.len)?;
                repair.sync_all()?;
                return Ok(log);
            }
            #[cfg(not(windows))]
            log.file.set_len(log.len)?;
        }
        // the bytes that stay may never have been synchronized either
        log.file.sync_all()?;
        Ok(log)
    }

    fn writer(path: &Path, end: End, len: u64) -> Result<FamilyLog> {
        Ok(FamilyLog {
            path: path.to_path_buf(),
            file: OpenOptions::new().append(true).open(path)?,
            end,
            len,
            failed: false,
        })
    }

    /// Append one event and synchronize it. An event that would not read back is refused
    /// before a byte is written. A failed write leaves the file's end unknown, so the
    /// writer refuses every later append.
    pub fn append(&mut self, event: &EnvelopeV2) -> Result<()> {
        if self.failed {
            return Err(poisoned("an append to the family journal failed"));
        }
        let end = self.end.after(event)?;
        let bytes = frame(EVENT, &event.encode_event()?)?;
        if self.len + bytes.len() as u64 > MAX_LOG {
            return Err(Error::Conflict(format!(
                "{} is full and needs a checkpoint",
                self.path.display()
            )));
        }
        self.failed = true;
        self.file.write_all(&bytes)?;
        self.file.sync_data()?;
        self.failed = false;
        self.end = end;
        self.len += bytes.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
