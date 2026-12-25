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

use crate::error::{Error, Result};
use crate::replication::v2::{Dec, EnvelopeV2, RecordHeader, RecordStamp, StreamCut};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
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

/// The largest journal that a reader loads. Rotation keeps it far below.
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

/// One durable record found on disk, of a member's log or of the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub stamp: RecordStamp,
    pub tag: u8,
    pub payload_digest: Hash,
    /// The header of a term start, which changes the identity of the records after it.
    pub term: Option<RecordHeader>,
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

/// Merge the records of `sources`, each in its own file's order, after `cut`, and keep the
/// longest prefix without a hole.
///
/// A crash loses only bytes that no sync covered, so a hole is legitimate exactly when no
/// evidence shows its position durable. `required` is the highest position that such
/// evidence names: a published catalog entry, an applied cut, a selected base, or a later
/// record written after a completed fence. A hole at or below it, two records at one
/// position, a source out of order, another term, or a hash that does not chain is
/// corruption, and nothing is repaired.
pub fn recover(cut: &StreamCut, sources: &[Vec<Found>], required: u64) -> Result<Recovered> {
    let damage = |what: String| Error::Corrupt(format!("the family's commit order: {what}"));
    for s in sources {
        if s.windows(2)
            .any(|w| w[0].stamp.stream_pos >= w[1].stamp.stream_pos)
        {
            return Err(damage("a log's positions go backwards".into()));
        }
    }
    let mut next = cut.next_header()?;
    let mut keep = vec![0; sources.len()];
    // Records at or before the cut are already part of it. The caller has checked the cut.
    for (k, s) in keep.iter_mut().zip(sources) {
        *k = s.partition_point(|f| f.stamp.stream_pos <= cut.stream_pos);
    }
    loop {
        let at = next.stream_pos;
        let mut holders = (0..sources.len()).filter(|&i| {
            sources[i]
                .get(keep[i])
                .is_some_and(|f| f.stamp.stream_pos == at)
        });
        let Some(i) = holders.next() else { break };
        if holders.next().is_some() {
            return Err(damage(format!("two records claim position {at}")));
        }
        let found = &sources[i][keep[i]];
        if let Some(term) = &found.term {
            next.dataset_id = term.dataset_id;
            next.lineage = term.lineage;
            next.cluster_incarnation = term.cluster_incarnation;
            next.fencing_epoch = term.fencing_epoch;
        }
        if (found.stamp.fencing_epoch, found.stamp.cluster_incarnation)
            != (next.fencing_epoch, next.cluster_incarnation)
        {
            return Err(damage(format!("position {at} belongs to another term")));
        }
        if next.record_hash(found.tag, &found.payload_digest) != found.stamp.record_hash {
            return Err(damage(format!(
                "position {at} does not chain to its parent"
            )));
        }
        keep[i] += 1;
        next.parent_record_hash = found.stamp.record_hash;
        next.stream_pos = at
            .checked_add(1)
            .ok_or_else(|| damage("no position is left".into()))?;
    }
    let last = next.stream_pos - 1;
    if last < required {
        return Err(damage(format!(
            "position {} is missing, and position {required} was already durable",
            last + 1
        )));
    }
    Ok(Recovered {
        stream_pos: last,
        record_hash: next.parent_record_hash,
        keep,
    })
}

// ------------------------------------------------------------ journal ------

/// What a journal file holds, read without changing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalImage {
    pub checkpoint: StreamCut,
    /// The events after the checkpoint, with the file length that ends each.
    pub events: Vec<(EnvelopeV2, u64)>,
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
    let mut out = Vec::with_capacity(len + 8);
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

/// Decode the bytes of a journal. An append is synchronized before the next one starts, so
/// only the last frame can be incomplete. A damaged frame with a complete frame of the same
/// stream anywhere after it is therefore corruption, not an interrupted append.
pub fn parse_journal(bytes: &[u8], path: &Path) -> Result<JournalImage> {
    let damage = |what: &str| Error::Corrupt(format!("{}: {what}", path.display()));
    if bytes.len() < 12 || bytes[..8] != MAGIC {
        return Err(damage("damaged header"));
    }
    let version = Dec(&bytes[8..12]).u32()?;
    if version != FAMILY_LOG_VERSION {
        return Err(Error::Unsupported(format!(
            "{} has version {version}; Sparkles {} reads version {FAMILY_LOG_VERSION}",
            path.display(),
            crate::formats::SPARKLES_VERSION
        )));
    }
    if bytes.len() < HEADER {
        return Err(damage("damaged header"));
    }
    let stream = Uuid::from_slice(&bytes[12..28]).expect("sixteen bytes");
    if bytes[..HEADER] != header_bytes(stream) {
        return Err(damage("damaged header"));
    }
    let mut at = HEADER;
    let mut checkpoint: Option<StreamCut> = None;
    let mut base_len = 0;
    let mut events = Vec::new();
    while at < bytes.len() {
        let Some(body) = sealed_body(&bytes[at..]) else {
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
        at += body.len() + 8;
        match (body[1], &checkpoint) {
            (CHECKPOINT, None) => {
                let cut = StreamCut::decode(&body[2..])?;
                if cut.stream_id != stream {
                    return Err(damage("the checkpoint belongs to another stream"));
                }
                checkpoint = Some(cut);
                base_len = at as u64;
            }
            (EVENT, Some(cut)) => {
                let event = EnvelopeV2::decode_event(&body[2..])?;
                let after = events
                    .last()
                    .map_or(cut.stream_pos, |(e, _): &(EnvelopeV2, u64)| {
                        e.header.stream_pos
                    });
                if event.header.stream_id != stream || event.header.stream_pos <= after {
                    return Err(damage("an event is out of order or of another stream"));
                }
                events.push((event, at as u64));
            }
            _ => return Err(damage("the first frame, and only it, is a checkpoint")),
        }
    }
    let checkpoint = checkpoint.ok_or_else(|| damage("no checkpoint"))?;
    if (at + 1..bytes.len()).any(|i| {
        // a body starts with its version and kind, the record format and the stream
        bytes.get(i + 10..i + 26) == Some(stream.as_bytes()) && sealed_body(&bytes[i..]).is_some()
    }) {
        return Err(damage("a damaged frame lies before a complete one"));
    }
    Ok(JournalImage {
        checkpoint,
        events,
        base_len,
        valid_len: at as u64,
        file_len: bytes.len() as u64,
    })
}

/// Read a journal without changing it.
pub fn read_journal(path: &Path) -> Result<JournalImage> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_LOG {
        return Err(Error::Corrupt(format!(
            "{}: {len} bytes exceed the limit of {MAX_LOG}",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_LOG)
        .read_to_end(&mut bytes)?;
    parse_journal(&bytes, path)
}

/// The writer of `family.log`.
pub struct FamilyLog {
    path: PathBuf,
    file: File,
    stream: Uuid,
    last: u64,
    len: u64,
    failed: bool,
}

impl FamilyLog {
    /// Install a journal that starts at `checkpoint` and holds `events`, replacing the file
    /// at once. This creates a journal and rotates one.
    pub fn install(
        path: &Path,
        checkpoint: &StreamCut,
        events: &[EnvelopeV2],
    ) -> Result<FamilyLog> {
        let mut bytes = header_bytes(checkpoint.stream_id).to_vec();
        bytes.extend(frame(CHECKPOINT, &checkpoint.encode()?)?);
        for e in events {
            bytes.extend(frame(EVENT, &e.encode_event()?)?);
        }
        // Nothing is replaced by bytes that would not read back.
        let image = parse_journal(&bytes, path)?;
        crate::store::write_atomic(path, &bytes)?;
        Self::writer(path, &image)
    }

    /// Open the journal for appending after its first `keep` events. The rest of the file,
    /// events that recovery left out and an interrupted append, is removed and the removal
    /// synchronized before the writer is returned.
    pub fn open(path: &Path, image: &JournalImage, keep: usize) -> Result<FamilyLog> {
        let mut image = image.clone();
        image.events.truncate(keep);
        image.valid_len = image.events.last().map_or(image.base_len, |(_, end)| *end);
        let log = Self::writer(path, &image)?;
        if log.file.metadata()?.len() != log.len {
            log.file.set_len(log.len)?;
        }
        // the bytes that stay may never have been synchronized either
        log.file.sync_all()?;
        Ok(log)
    }

    fn writer(path: &Path, image: &JournalImage) -> Result<FamilyLog> {
        Ok(FamilyLog {
            path: path.to_path_buf(),
            file: OpenOptions::new().append(true).open(path)?,
            stream: image.checkpoint.stream_id,
            last: image
                .events
                .last()
                .map_or(image.checkpoint.stream_pos, |(e, _)| e.header.stream_pos),
            len: image.valid_len,
            failed: false,
        })
    }

    /// Append one event and synchronize it. A failure leaves the file's end unknown, so the
    /// writer refuses every later append.
    pub fn append(&mut self, event: &EnvelopeV2) -> Result<()> {
        if self.failed {
            return Err(poisoned("an append to the family journal failed"));
        }
        if event.header.stream_id != self.stream || event.header.stream_pos <= self.last {
            return Err(Error::Invalid(format!(
                "position {} does not follow {} in {}",
                event.header.stream_pos,
                self.last,
                self.path.display()
            )));
        }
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
        self.last = event.header.stream_pos;
        self.len += bytes.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
