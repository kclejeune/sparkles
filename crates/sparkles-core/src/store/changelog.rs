//! The change log: the net quad changes of every commit, kept apart from the index
//! generations so that history reaches back past compactions and bulk commits.
//!
//! A write-ahead log belongs to one generation and goes with it. The change log is per
//! dataset and holds each commit's net changes as vocabulary keys, which mean the same
//! thing in every generation. History queries ([`Store::history`]) and diffs read it.
//!
//! **Files.** A persistent store keeps `<root>/changes/`, a sequence of segments. A
//! segment `<first>.log` (its first commit, 20 digits) starts with a 32-byte header,
//! the magic `SPKCHGL\0`, the format (`1`, u32 LE), flags (u32, 0) and the dataset
//! UUID, and then holds one record per commit:
//!
//! | bytes | field |
//! |---|---|
//! | 4 | body length (u32 LE) |
//! | 4 | CRC-32 of the body |
//! | 1 | type: 1 changes, 2 summary (the changes were not recorded), 3 gap |
//! | 8 | the commit (u64 LE); for a gap, the last commit it covers |
//! | … | a gap: its first commit (u64 LE) |
//! | … | otherwise: timestamp (i64 LE), kind, flags (bit 0 bulk), inserted and deleted (varints), author and message (varint length and UTF-8) |
//! | … | changes: the record's terms (varint count, then varint length and key each), the changes (varint count, then the operation byte, 1 add or 0 remove, and the varint term numbers of graph, subject, predicate and object) |
//!
//! Removals come before additions, each ordered by graph, subject, predicate and object.
//! The default graph's key is empty.
//!
//! A segment that is full (`change_log_segment_bytes`) is sealed: an index file
//! `<first>.idx` is written next to it, with the offset and timestamp of every record
//! and a sorted list of (term hash, record number) pairs for the subjects, predicates,
//! objects and graphs of its changes. The open segment keeps the same index in memory.
//! A query with a subject, predicate, object or graph reads only the records whose
//! hashes match, and checks the keys themselves.
//!
//! **Writing.** A commit queues its changes in memory, as the ids of its generation,
//! and returns. A background thread turns queued commits into records and appends them
//! without syncing, so the commit path does no more I/O than before. A history query
//! appends what is queued before it reads. The log is synced before anything could make
//! its records unrecoverable: before a compaction or bulk commit switches `CURRENT`
//! (the old generation's write-ahead log is the only other copy of its changes), and
//! when the store closes. A crash can lose an unsynced tail, which the next open
//! recovers from the current generation's write-ahead log. Commits recovered that way
//! have no author, which the write-ahead log does not hold.
//!
//! **Bulk commits** have no write-ahead log records. Their changes are recorded when
//! they are small: the dataset was empty and the new state holds at most
//! `change_log_bulk_max_quads` quads, both states together hold at most that many, or the
//! quads the commit can have changed number at most that many. Those are the quads it
//! loads, the quads of the graphs it drops and its transaction's own changes, counted with
//! duplicates, so a commit that rewrites many quads it keeps can be a summary even when it
//! changes few. Each complete path must also fit the build's history allowance,
//! up to 128 MiB. Otherwise a summary retains the commit's counts and metadata.
//! An incomplete set of candidates is never evidence of an empty change. The build
//! collects those quads, and the log keeps the ones that differ between the states, so a
//! small commit into a large dataset reads neither state in full. History queries report
//! the commits they could not see.
//!
//! **Retention.** Whole segments are dropped from the oldest, by commit count, age or
//! total size. The open segment always stays.
//!
//! In-memory stores keep the same records in memory.

mod freshness;
#[cfg(test)]
pub(super) mod open_tests;
mod pager;
mod readonly;

pub(crate) use pager::HistoryPages;

/// Test-only observation of changelog index and record read progress.
#[cfg(feature = "failpoints")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeLogReadEvent {
    IndexReadChunk,
    IndexDecode,
    CandidateCheck,
    RecordReadChunk,
    RecordDecode,
}

#[cfg(feature = "failpoints")]
pub type ChangeLogReadObserver = Arc<dyn Fn(ChangeLogReadEvent) + Send + Sync>;

#[cfg(feature = "failpoints")]
thread_local! {
    static CHANGELOG_READ_OBSERVER: std::cell::RefCell<Option<ChangeLogReadObserver>> =
        const { std::cell::RefCell::new(None) };
}

/// Install a thread-local observer for changelog index and record reads.
#[cfg(feature = "failpoints")]
#[doc(hidden)]
pub fn set_changelog_read_observer(observer: Option<ChangeLogReadObserver>) {
    CHANGELOG_READ_OBSERVER.with(|slot| *slot.borrow_mut() = observer);
}

#[cfg(feature = "failpoints")]
fn observe_changelog_read(event: ChangeLogReadEvent) {
    let observer = CHANGELOG_READ_OBSERVER.with(|slot| slot.borrow().clone());
    if let Some(observer) = observer {
        observer(event);
    }
}

use super::diff::{Keys, QuadKey};
use super::*;
use crate::budgeted::{BudgetControl, Control, FnMutControl, Unlimited};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Weak;
use std::time::{Duration, Instant};

pub(super) fn memory_budget(limit: u64, requested: u64) -> Error {
    Error::BudgetExceeded(crate::Budget {
        kind: crate::BudgetKind::Memory,
        limit,
        requested,
    })
}

/// Tracks live bytes across overlapping allocations in a bounded history scan:
/// accumulated results, access memo, unrecorded holes, cold index buffers,
/// candidate cursor scratch, and the record currently being read or decoded.
pub(crate) struct MemoryBudget<'h> {
    limit: u64,
    used: std::cell::Cell<u64>,
    /// Told the total before it grows, and refuses it with an error. A second budget
    /// that must admit the same bytes, such as a query's, is charged through it.
    admit: Option<&'h dyn Fn(u64) -> Result<()>>,
    /// Whether the log may keep a segment index that this scan decoded in its cache, as
    /// an unbudgeted scan does. The charge then covers the decoding only.
    shares_indexes: bool,
}

impl<'h> MemoryBudget<'h> {
    pub(super) fn new(limit: u64) -> Self {
        Self {
            limit,
            used: std::cell::Cell::new(0),
            admit: None,
            shares_indexes: false,
        }
    }

    /// A budget whose growth `admit` must accept as well.
    pub(super) fn admitted_by(mut self, admit: Option<&'h dyn Fn(u64) -> Result<()>>) -> Self {
        self.admit = admit;
        self
    }

    /// A budget whose scans keep the segment indexes they decode in the log's cache.
    pub(super) fn sharing_indexes(mut self) -> Self {
        self.shares_indexes = true;
        self
    }

    pub(super) fn limit(&self) -> u64 {
        self.limit
    }

    pub(super) fn used(&self) -> u64 {
        self.used.get()
    }

    pub(super) fn guard(&self) -> BudgetGuard<'_> {
        BudgetGuard {
            budget: self,
            bytes: 0,
        }
    }

    pub(super) fn charge(&self, bytes: u64) -> Result<()> {
        let next = self.used.get().saturating_add(bytes);
        if next > self.limit {
            return Err(memory_budget(self.limit, next));
        }
        if let Some(admit) = self.admit {
            admit(next)?;
        }
        self.used.set(next);
        Ok(())
    }

    pub(super) fn release(&self, bytes: u64) {
        self.used.set(self.used.get().saturating_sub(bytes));
    }

    pub(super) fn reserve(&self, bytes: u64) -> Result<BudgetGuard<'_>> {
        self.charge(bytes)?;
        Ok(BudgetGuard {
            budget: self,
            bytes,
        })
    }
}

pub(super) struct BudgetGuard<'a> {
    budget: &'a MemoryBudget<'a>,
    bytes: u64,
}

impl BudgetGuard<'_> {
    /// The bytes held.
    pub(super) fn held(&self) -> u64 {
        self.bytes
    }

    /// Hold `bytes` more.
    pub(super) fn grow(&mut self, bytes: u64) -> Result<()> {
        self.resize(self.bytes.saturating_add(bytes))
    }

    /// Append `value`. When `v` must grow, its new allocation is charged beside the old
    /// one before it is made.
    pub(super) fn push<T>(&mut self, v: &mut Vec<T>, value: T) -> Result<()> {
        if v.len() == v.capacity() {
            self.reserve(v, v.capacity().max(4))?;
        }
        v.push(value);
        Ok(())
    }

    /// Make room for `more` values in `v`, charged as [`BudgetGuard::push`] does.
    pub(super) fn reserve<T>(&mut self, v: &mut Vec<T>, more: usize) -> Result<()> {
        let size = std::mem::size_of::<T>() as u64;
        let old = (v.capacity() as u64).saturating_mul(size);
        let new = (v.len().saturating_add(more) as u64).saturating_mul(size);
        if new <= old {
            return Ok(());
        }
        self.grow(new)?;
        let rest = self.bytes.saturating_sub(old).saturating_sub(new);
        v.try_reserve_exact(more)
            .map_err(|_| Error::HistoryUnsupported("a history allocation was refused".into()))?;
        self.resize(rest.saturating_add((v.capacity() as u64).saturating_mul(size)))
    }

    /// Make room for one more entry in `map`, charging the grown table beside the old one
    /// before it is made.
    pub(super) fn reserve_entry<K: Eq + std::hash::Hash, V>(
        &mut self,
        map: &mut FxHashMap<K, V>,
    ) -> Result<()> {
        if map.len() < map.capacity() {
            return Ok(());
        }
        let entry = std::mem::size_of::<(K, V)>();
        let old = table_bytes(map.capacity(), entry);
        self.grow(table_bytes(map.capacity() + 1, entry))?;
        let rest = self
            .bytes
            .saturating_sub(old)
            .saturating_sub(table_bytes(map.capacity() + 1, entry));
        map.try_reserve(1)
            .map_err(|_| Error::HistoryUnsupported("a history allocation was refused".into()))?;
        self.resize(rest.saturating_add(table_bytes(map.capacity(), entry)))
    }

    pub(super) fn resize(&mut self, new_bytes: u64) -> Result<()> {
        if new_bytes > self.bytes {
            self.budget.charge(new_bytes - self.bytes)?;
            self.bytes = new_bytes;
        } else if new_bytes < self.bytes {
            self.budget.release(self.bytes - new_bytes);
            self.bytes = new_bytes;
        }
        Ok(())
    }
}

impl Drop for BudgetGuard<'_> {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

/// The bytes a quad decoded from `k` can allocate, at most: each term's text is no
/// longer than its key, a blank node's label is at most 64 bytes, and a triple term
/// boxes its parts at each level of nesting.
pub(super) fn quad_bytes(k: &QuadKey) -> u64 {
    k.iter()
        .map(|t| {
            let nested = if t.first() == Some(&b'(') {
                t.len() as u64 * 64
            } else {
                0
            };
            t.len() as u64 + 64 + nested
        })
        .sum()
}

/// The bytes the table of a hash map from graph keys to a flag allocates for
/// `capacity` entries: its buckets of entries and their control bytes, as the standard
/// map sizes them.
pub(super) fn memo_table_bytes(capacity: usize) -> u64 {
    table_bytes(capacity, std::mem::size_of::<(Arc<[u8]>, bool)>())
}

/// The bytes of a hash map's table for `capacity` entries of `entry` bytes each.
fn table_bytes(capacity: usize, entry: usize) -> u64 {
    if capacity == 0 {
        return 0;
    }
    let buckets = match capacity {
        0..4 => 4,
        4..8 => 8,
        n => (n.saturating_mul(8) / 7).next_power_of_two(),
    } as u64;
    buckets.saturating_mul(entry as u64 + 1).saturating_add(16)
}

/// The directory of a persistent store's change log.
pub const CHANGES_DIR: &str = "changes";
/// A dataset's own change log settings.
pub const CHANGE_LOG_FILE: &str = "changelog.json";

const SEG_MAGIC: &[u8; 8] = b"SPKCHGL\0";
const IDX_MAGIC: &[u8; 8] = b"SPKCHGI\0";
const FORMAT: u32 = 1;
const SEG_HEADER: usize = 32;
const IDX_HEADER: usize = 64;

const REC_CHANGES: u8 = 1;
const REC_SUMMARY: u8 = 2;
const REC_GAP: u8 = 3;

const ROLE_G: u8 = b'g';
const ROLE_S: u8 = b's';
const ROLE_P: u8 = b'p';
const ROLE_O: u8 = b'o';

/// The background writer waits this long after a commit, so that it appends a batch.
const DEBOUNCE: Duration = Duration::from_millis(5);
/// The background writer syncs at most this often.
const SYNC_EVERY: Duration = Duration::from_secs(1);
/// The most zeros written ahead of the open segment's records at once.
const PREALLOC: u64 = 1 << 20;
/// Sealed segment indexes kept in memory.
const INDEX_CACHE: usize = 8;

/// A dataset's change log settings (`changelog.json`). Unset fields take the server's
/// defaults ([`StoreOptions::change_log`] and the options next to it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeLogSettings {
    /// record changes (`None`: the server's default)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// keep at least the last this many commits
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_commits: Option<u64>,
    /// keep at least the commits of the last this many milliseconds
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_age_ms: Option<u64>,
    /// the most disk (or memory) the log may use; 0 is unlimited (`None`: the server's
    /// default)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsFile {
    format: u32,
    #[serde(flatten)]
    settings: ChangeLogSettings,
}

pub(crate) fn read_settings(root: &Path) -> Result<ChangeLogSettings> {
    read_settings_with(root, &mut Unlimited)
}

/// Read `changelog.json` under `control`. Under [`Unlimited`], all accounting compiles
/// away; under an accounting carrier, temporary path, file, and JSON buffers are charged
/// and released before returning.
pub(crate) fn read_settings_with<C: BudgetControl>(
    root: &Path,
    control: &mut C,
) -> Result<ChangeLogSettings> {
    let start = control.used();
    if C::ACCOUNTS {
        control.charge(
            (root.as_os_str().len() as u64)
                .saturating_mul(4)
                .saturating_add(2048),
        )?;
    }
    let result = (|| {
        let bytes = match control.read_file(&root.join(CHANGE_LOG_FILE)) {
            Ok(bytes) => bytes,
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ChangeLogSettings::default());
            }
            Err(error) => return Err(error),
        };
        let mut raw: crate::store::cold::Loaded<serde_json::Value> =
            control.json(&bytes, CHANGE_LOG_FILE)?;
        if raw
            .value
            .get("format")
            .is_some_and(|value| !value.is_null() && !value.is_number())
        {
            return Err(Error::Corrupt(
                "changelog.json: format is not a version".into(),
            ));
        }
        crate::formats::check_settings(CHANGE_LOG_FILE, &raw.value)?;
        // a file without the member is format 1
        if let Some(object) = raw.value.as_object_mut() {
            object.entry("format").or_insert(1.into());
        }
        let file: SettingsFile = control.value(raw.value, CHANGE_LOG_FILE)?;
        control.check(0)?;
        Ok(file.settings)
    })();
    if C::ACCOUNTS {
        control.release(control.used() - start);
    }
    result.and_then(|value| {
        control.check(0)?;
        Ok(value)
    })
}

fn write_settings(root: &Path, s: &ChangeLogSettings) -> Result<()> {
    if *s == ChangeLogSettings::default() {
        match std::fs::remove_file(root.join(CHANGE_LOG_FILE)) {
            Ok(()) => return sync_dir(root),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    let f = SettingsFile {
        format: 1,
        settings: *s,
    };
    write_atomic(
        &root.join(CHANGE_LOG_FILE),
        &crate::formats::settings_to_vec(CHANGE_LOG_FILE, &f)?,
    )
}

/// The commit a recorded change belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeCommit {
    pub seq: u64,
    /// milliseconds since the Unix epoch
    pub timestamp_ms: i64,
    pub kind: CommitKind,
    /// made by rebuilding the generation (a bulk commit)
    pub bulk: bool,
    /// the commit's counts, as its catalog record has them
    pub inserted: u64,
    pub deleted: u64,
    /// who made the commit, when the writer said (a server records its caller)
    pub author: Option<Arc<str>>,
    /// the commit message
    pub message: Option<Arc<str>>,
}

impl ChangeCommit {
    pub(crate) fn of(c: &CommitInfo, author: Option<Arc<str>>, message: Option<Arc<str>>) -> Self {
        ChangeCommit {
            seq: c.seq,
            timestamp_ms: c.timestamp_ms,
            kind: c.kind,
            bulk: c.bulk,
            inserted: c.inserted,
            deleted: c.deleted,
            author,
            message,
        }
    }

    /// RFC 3339 timestamp in UTC with milliseconds.
    pub fn timestamp(&self) -> String {
        commit::rfc3339_ms(self.timestamp_ms)
    }
}

/// What a queued commit carries until the background writer records it.
pub(crate) enum PendingBody {
    /// the changes of a write-ahead log commit, as ids of `generation`, in log order
    /// (a quad may change more than once)
    Log {
        generation: Arc<Generation>,
        changes: Vec<(u8, [Id; 4])>,
    },
    /// net changes already turned into keys: `true` adds the quad
    Keys(Vec<(QuadKey, bool)>),
    /// the changes are not recorded (a large bulk commit)
    Summary,
    /// commits `from` through the commit of the entry are not recorded
    Gap { from: u64 },
}

pub(crate) struct Pending {
    pub commit: ChangeCommit,
    pub body: PendingBody,
}

/// Why some commits have no recorded changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnrecordedReason {
    /// older than the oldest commit the log keeps (it started later, or retention
    /// dropped them)
    BeforeLog,
    /// a bulk commit too large to record
    Bulk,
    /// the log could not record them (it was off, or a crash lost them with their
    /// generation)
    Gap,
}

/// Commits `from` through `to` whose changes are not recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Unrecorded {
    pub from: u64,
    pub to: u64,
    pub reason: UnrecordedReason,
}

/// Intersect a hole between two retained segments with an inclusive query.
/// A query can lie entirely in the gap and touch neither segment.
fn segment_gap(previous: u64, next: u64, from: u64, to: u64) -> Option<Unrecorded> {
    let from = from.max(previous.checked_add(1)?);
    let to = to.min(next.checked_sub(1)?);
    (from <= to).then_some(Unrecorded {
        from,
        to,
        reason: UnrecordedReason::Gap,
    })
}

fn consecutive(previous: Option<u64>, first: u64) -> bool {
    previous.is_none_or(|last| last.checked_add(1) == Some(first))
}

fn segment_name(name: &str) -> Option<(u64, &str)> {
    let (stem, ext) = name.split_once('.')?;
    Some((stem.parse().ok()?, ext))
}

/// One commit's record, as [`ChangeLog::commits`] reads it.
pub(crate) enum LogCommit {
    /// the commit's net changes, `true` for an addition
    Changes(Arc<ChangeCommit>, Vec<(bool, QuadKey)>),
    /// a bulk commit whose changes were not recorded
    Summary(Arc<ChangeCommit>),
    /// a commit the log has no record of, or only a gap record
    Missing,
}

impl ChangeCommit {
    /// The commit as a catalog record would have it, for a commit the catalog no longer
    /// keeps. The size of the dataset after it is not recorded, so `quads` is 0.
    pub(crate) fn info(&self) -> CommitInfo {
        CommitInfo {
            seq: self.seq,
            timestamp_ms: self.timestamp_ms,
            kind: self.kind,
            inserted: self.inserted,
            deleted: self.deleted,
            quads: 0,
            generation: 0,
            bulk: self.bulk,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        }
    }
}

/// One decoded record.
enum Record {
    Changes(Arc<ChangeCommit>, Vec<(bool, QuadKey)>),
    Summary(Arc<ChangeCommit>),
    Gap { from: u64, through: u64 },
}

impl Record {
    fn first(&self) -> u64 {
        match self {
            Record::Changes(c, _) | Record::Summary(c) => c.seq,
            Record::Gap { from, .. } => *from,
        }
    }

    fn last(&self) -> u64 {
        match self {
            Record::Changes(c, _) | Record::Summary(c) => c.seq,
            Record::Gap { through, .. } => *through,
        }
    }

    fn timestamp(&self) -> Option<i64> {
        match self {
            Record::Changes(c, _) | Record::Summary(c) => Some(c.timestamp_ms),
            Record::Gap { .. } => None,
        }
    }
}

// ------------------------------------------------------------------ encoding ------

fn put_varint(out: &mut Vec<u8>, v: u64) {
    crate::vocab::write_varint(out, v);
}

fn put_str(out: &mut Vec<u8>, s: Option<&str>) {
    let s = s.unwrap_or("");
    put_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// A bounds-checked reader of a record body.
pub(super) struct Cur<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cur<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.i..self.i.checked_add(n)?)?;
        self.i += n;
        Some(s)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }

    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            v |= ((b & 0x7F) as u64) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }
}

fn crc32(b: &[u8]) -> u32 {
    crc32_with(b, &Unlimited).expect("unlimited crc32 cannot fail")
}

/// Compute CRC-32 under `control`. Under [`Unlimited`], hashes `body` in one pass; under
/// a checked control, hashes in 64 KiB chunks polling `control`.
fn crc32_with<C: Control>(body: &[u8], control: &C) -> Result<u32> {
    if !C::CHECKS {
        let mut c = flate2::Crc::new();
        c.update(body);
        return Ok(c.sum());
    }
    control.check(0)?;
    let mut crc = flate2::Crc::new();
    for chunk in body.chunks(64 << 10) {
        control.check(0)?;
        #[cfg(test)]
        open_tests::observe(open_tests::Event::IndexCrcChunk);
        crc.update(chunk);
    }
    control.check(0)?;
    Ok(crc.sum())
}

/// Copy opaque term bytes into an `Arc<[u8]>` under `control`. Under [`Unlimited`],
/// copies in one shot; under a checked control, copies in 64 KiB cooperative chunks.
pub(super) fn arc_bytes_with<C: Control>(bytes: &[u8], control: &C) -> Result<Arc<[u8]>> {
    if !C::CHECKS {
        return Ok(Arc::from(bytes));
    }
    crate::budgeted::shared_copy(bytes, |_| control.check(0))
}

/// Validate UTF-8 under `control`. Under [`Unlimited`], validates in one shot; under a
/// checked control, validates in 64 KiB code-point-aligned chunks.
pub(super) fn valid_utf8_with<C: Control>(bytes: &[u8], control: &C) -> Result<bool> {
    if !C::CHECKS {
        return Ok(std::str::from_utf8(bytes).is_ok());
    }
    let mut start = 0;
    while start < bytes.len() {
        control.check(0)?;
        let mut end = start.saturating_add(64 << 10).min(bytes.len());
        if end < bytes.len() {
            // Keep a UTF-8 code point in one validation chunk. A malformed run of
            // continuation bytes is rejected rather than making no progress.
            while end > start && bytes[end] & 0xc0 == 0x80 {
                end -= 1;
            }
        }
        if end == start || std::str::from_utf8(&bytes[start..end]).is_err() {
            return Ok(false);
        }
        start = end;
    }
    control.check(0)?;
    Ok(true)
}

/// Validate and copy UTF-8 text into an `Arc<str>` under `control`.
pub(super) fn arc_text_with<C: Control>(bytes: &[u8], control: &C) -> Result<Option<Arc<str>>> {
    if !C::CHECKS {
        return Ok(std::str::from_utf8(bytes).ok().map(Arc::from));
    }
    if !valid_utf8_with(bytes, control)? {
        return Ok(None);
    }
    let owned = arc_bytes_with(bytes, control)?;
    // `Arc::<str>::from(&str)` would be safe, but it needs a second UTF-8 pass and a copy
    // that no check can interrupt, and a commit message can be large.
    // SAFETY: the payload was validated as UTF-8 and copied without changes.
    // str and [u8] have identical element alignment and length metadata, so this
    // transfers the same Arc allocation exactly once with its existing reference
    // count and deallocation layout. No reference to the old Arc remains.
    let text = unsafe { Arc::from_raw(Arc::into_raw(owned) as *const str) };
    control.check(0)?;
    Ok(Some(text))
}

fn encode_meta(out: &mut Vec<u8>, c: &ChangeCommit) {
    out.extend_from_slice(&c.timestamp_ms.to_le_bytes());
    out.push(c.kind.code());
    out.push(u8::from(c.bulk));
    put_varint(out, c.inserted);
    put_varint(out, c.deleted);
    put_str(out, c.author.as_deref());
    put_str(out, c.message.as_deref());
}

/// A framed record: length, CRC and body.
fn try_encode(r: &Record) -> Result<Vec<u8>> {
    let mut body = vec![0; 8];
    let mut size = 9u64;
    if let Record::Summary(c) | Record::Changes(c, _) = r {
        size += 10 + var_bytes(c.inserted) + var_bytes(c.deleted);
        for s in [c.author.as_deref(), c.message.as_deref()] {
            let n = s.unwrap_or_default().len() as u64;
            size = size.saturating_add(n).saturating_add(var_bytes(n));
        }
        frame_length(size)?;
    }
    match r {
        Record::Gap { from, through } => {
            body.push(REC_GAP);
            body.extend_from_slice(&through.to_le_bytes());
            body.extend_from_slice(&from.to_le_bytes());
        }
        Record::Summary(c) => {
            body.push(REC_SUMMARY);
            body.extend_from_slice(&c.seq.to_le_bytes());
            encode_meta(&mut body, c);
        }
        Record::Changes(c, changes) => {
            body.push(REC_CHANGES);
            body.extend_from_slice(&c.seq.to_le_bytes());
            encode_meta(&mut body, c);
            // the record's own term table: a term the commit names more than once is
            // written once
            let mut terms: FxHashMap<&[u8], u64> = FxHashMap::default();
            let mut order: Vec<&[u8]> = Vec::new();
            let rows = changes.len() as u64;
            size = size.saturating_add(var_bytes(rows)).saturating_add(rows);
            frame_length(size.saturating_add(rows.saturating_mul(4)))?;
            for (_, k) in changes {
                for t in k {
                    let n = terms.len() as u64;
                    let index = terms.entry(&t[..]).or_insert_with(|| {
                        let len = t.len() as u64;
                        size = size.saturating_add(var_bytes(len)).saturating_add(len);
                        order.push(&t[..]);
                        n
                    });
                    size = size.saturating_add(var_bytes(*index));
                    frame_length(size)?;
                }
            }
            size += var_bytes(order.len() as u64);
            frame_length(size)?;
            body.try_reserve_exact(size as usize + 8 - body.len())
                .map_err(|_| Error::invalid("change-log frame cannot be allocated"))?;
            put_varint(&mut body, order.len() as u64);
            for t in &order {
                put_varint(&mut body, t.len() as u64);
                body.extend_from_slice(t);
            }
            put_varint(&mut body, changes.len() as u64);
            for (add, k) in changes {
                body.push(u8::from(*add));
                for t in k {
                    put_varint(&mut body, terms[&t[..]]);
                }
            }
        }
    }
    let len = frame_length((body.len() - 8) as u64)?;
    let crc = crc32(&body[8..]);
    body[..4].copy_from_slice(&len.to_le_bytes());
    body[4..8].copy_from_slice(&crc.to_le_bytes());
    Ok(body)
}

fn var_bytes(v: u64) -> u64 {
    u64::from((64 - v.leading_zeros()).max(1).div_ceil(7))
}

fn frame_length(n: u64) -> Result<u32> {
    u32::try_from(n).map_err(|_| Error::invalid("change-log frame exceeds u32 length"))
}

#[cfg(test)]
fn encode(r: &Record) -> Vec<u8> {
    try_encode(r).unwrap()
}

#[test]
fn change_log_frame_limit_is_checked_before_allocation() {
    assert_eq!(frame_length((1 << 32) - 1).unwrap(), u32::MAX);
    assert!(frame_length(1 << 32).is_err());
    for v in [0, 1, 127, 128, 16383, 16384, u64::MAX] {
        let mut bytes = Vec::new();
        put_varint(&mut bytes, v);
        assert_eq!(var_bytes(v), bytes.len() as u64);
    }
}

pub(super) fn decode_meta_with<C: Control>(
    c: &mut Cur<'_>,
    seq: u64,
    control: &C,
) -> Result<Option<Arc<ChangeCommit>>> {
    let Some((timestamp_ms, kind, bulk, inserted, deleted, author, message)) = (|| {
        let timestamp_ms = c.u64()? as i64;
        let kind = CommitKind::from_code(c.u8()?);
        let bulk = c.u8()? & 1 != 0;
        let inserted = c.varint()?;
        let deleted = c.varint()?;
        let n = usize::try_from(c.varint()?).ok()?;
        let author = c.bytes(n)?;
        let n = usize::try_from(c.varint()?).ok()?;
        let message = c.bytes(n)?;
        Some((timestamp_ms, kind, bulk, inserted, deleted, author, message))
    })() else {
        return Ok(None);
    };
    let author = if author.is_empty() {
        None
    } else {
        let Some(text) = arc_text_with(author, control)? else {
            return Ok(None);
        };
        Some(text)
    };
    let message = if message.is_empty() {
        None
    } else {
        let Some(text) = arc_text_with(message, control)? else {
            return Ok(None);
        };
        Some(text)
    };
    control.check(0)?;
    Ok(Some(Arc::new(ChangeCommit {
        seq,
        timestamp_ms,
        kind,
        bulk,
        inserted,
        deleted,
        author,
        message,
    })))
}

/// Output builder for the unified [`decode_record_with`] record decoder (item 1062).
///
/// The same wire parser serves owned [`Record`] decoding (both unchecked and admitted),
/// borrowed [`readonly::RecordView`] decoding (retaining the term table while borrowing
/// validated change entries), and timestamp-only validation (allocating neither terms
/// nor change vectors).
pub(super) trait RecordSink<'a> {
    type Output;
    type Terms;

    fn make_terms<C: Control>(&mut self, count: usize, control: &C) -> Result<Self::Terms>;
    fn push_term<C: Control>(
        &mut self,
        terms: &mut Self::Terms,
        idx: usize,
        raw: &[u8],
        control: &C,
    ) -> Result<()>;
    fn finish_changes<C: Control>(
        self,
        meta: Arc<ChangeCommit>,
        terms: Self::Terms,
        term_count: usize,
        count: usize,
        c: &mut Cur<'a>,
        control: &C,
    ) -> Result<Option<Self::Output>>;
    fn finish_summary(self, meta: Arc<ChangeCommit>) -> Self::Output;
    fn finish_gap(self, from: u64, through: u64) -> Self::Output;
}

/// Builds an owned [`Record`], either unchecked (`Unlimited`) or admitted/checked.
#[derive(Default)]
struct OwnedRecordSink {
    bytes_since_check: usize,
}

impl<'a> RecordSink<'a> for OwnedRecordSink {
    type Output = Record;
    type Terms = Vec<Arc<[u8]>>;

    #[inline]
    fn make_terms<C: Control>(&mut self, count: usize, _control: &C) -> Result<Self::Terms> {
        if !C::CHECKS {
            return Ok(Vec::with_capacity(count.min(1 << 16)));
        }
        let mut terms = Vec::new();
        terms.try_reserve_exact(count).map_err(|_| {
            Error::HistoryUnsupported("history term-table allocation was refused".into())
        })?;
        Ok(terms)
    }

    #[inline]
    fn push_term<C: Control>(
        &mut self,
        terms: &mut Self::Terms,
        idx: usize,
        raw: &[u8],
        control: &C,
    ) -> Result<()> {
        if !C::CHECKS {
            terms.push(Arc::from(raw));
            return Ok(());
        }
        if idx.is_multiple_of(CHECK_STRIDE) {
            control.check(0)?;
            self.bytes_since_check = 0;
        }
        if raw.len() > (64 << 10) {
            terms.push(arc_bytes_with(raw, control)?);
            self.bytes_since_check = 0;
        } else {
            if self.bytes_since_check.saturating_add(raw.len()) > (64 << 10) {
                control.check(0)?;
                self.bytes_since_check = 0;
            }
            terms.push(Arc::from(raw));
            self.bytes_since_check = self.bytes_since_check.saturating_add(raw.len());
        }
        Ok(())
    }

    #[inline]
    fn finish_changes<C: Control>(
        self,
        meta: Arc<ChangeCommit>,
        terms: Self::Terms,
        _term_count: usize,
        count: usize,
        c: &mut Cur<'a>,
        control: &C,
    ) -> Result<Option<Self::Output>> {
        if C::CHECKS {
            control.check(0)?;
        }
        let mut changes = if !C::CHECKS {
            Vec::with_capacity(count.min(1 << 16))
        } else {
            let mut changes = Vec::new();
            changes.try_reserve_exact(count).map_err(|_| {
                Error::HistoryUnsupported("history change-table allocation was refused".into())
            })?;
            changes
        };
        for idx in 0..count {
            if C::CHECKS && idx.is_multiple_of(CHECK_STRIDE) {
                control.check(0)?;
            }
            let Some(add_byte) = c.u8() else {
                return Ok(None);
            };
            let add = add_byte == 1;
            let mut k: [Option<Arc<[u8]>>; 4] = Default::default();
            for slot in &mut k {
                let Some(tid) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
                    return Ok(None);
                };
                let Some(term) = terms.get(tid) else {
                    return Ok(None);
                };
                *slot = Some(term.clone());
            }
            changes.push((add, k.map(|t| t.expect("filled above"))));
        }
        Ok(Some(Record::Changes(meta, changes)))
    }

    #[inline]
    fn finish_summary(self, meta: Arc<ChangeCommit>) -> Self::Output {
        Record::Summary(meta)
    }

    #[inline]
    fn finish_gap(self, from: u64, through: u64) -> Self::Output {
        Record::Gap { from, through }
    }
}

/// Decode a record body (its CRC already checked) into the sink's representation under
/// `control`. Under [`Unlimited`], all control checks compile away.
pub(super) fn decode_record_with<'a, C: Control, S: RecordSink<'a>>(
    body: &'a [u8],
    control: &C,
    mut sink: S,
) -> Result<Option<S::Output>> {
    control.check(0)?;
    let mut c = Cur { b: body, i: 0 };
    let Some((ty, seq)) = c.u8().zip(c.u64()) else {
        return Ok(None);
    };
    let record = match ty {
        REC_GAP => {
            let Some(from) = c.u64() else {
                return Ok(None);
            };
            if from > seq {
                return Ok(None);
            }
            sink.finish_gap(from, seq)
        }
        REC_SUMMARY => {
            let Some(meta) = decode_meta_with(&mut c, seq, control)? else {
                return Ok(None);
            };
            sink.finish_summary(meta)
        }
        REC_CHANGES => {
            let Some(meta) = decode_meta_with(&mut c, seq, control)? else {
                return Ok(None);
            };
            let Some(n) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
                return Ok(None);
            };
            if n > body.len() - c.i {
                return Ok(None);
            }
            let mut terms = sink.make_terms(n, control)?;
            for idx in 0..n {
                let Some(len) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
                    return Ok(None);
                };
                let Some(raw) = c.bytes(len) else {
                    return Ok(None);
                };
                sink.push_term(&mut terms, idx, raw, control)?;
            }
            let Some(m) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
                return Ok(None);
            };
            if m > (body.len() - c.i) / 5 {
                return Ok(None);
            }
            let Some(record) = sink.finish_changes(meta, terms, n, m, &mut c, control)? else {
                return Ok(None);
            };
            record
        }
        _ => return Ok(None),
    };
    control.check(0)?;
    Ok((c.i == body.len()).then_some(record))
}

/// Decode a record body (its CRC already checked).
fn decode(body: &[u8]) -> Option<Record> {
    decode_record_with(body, &Unlimited, OwnedRecordSink::default())
        .expect("unlimited record decode cannot fail")
}

/// The bytes an `Arc<[u8]>` or `Arc<str>` of `len` bytes allocates.
pub(super) fn arc_slice_bytes(len: usize) -> u64 {
    (16 + len as u64).next_multiple_of(8)
}

/// What decoding a record body allocates, read from its length prefixes before
/// anything is allocated (item 829): the commit's metadata with its author and message,
/// the term table with its terms, and the vector of changes. `None` at damage, and
/// when a count is larger than the bytes left could hold, so a damaged count is never
/// admitted.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Footprint {
    pub(super) meta: u64,
    pub(super) terms: u64,
    pub(super) changes: u64,
}

/// Maximum entries processed between cooperative cancellation polls in history
/// reads and decoding.
const CHECK_STRIDE: usize = 1024;

pub(super) fn footprint_with<C: Control>(body: &[u8], control: &C) -> Result<Option<Footprint>> {
    control.check(0)?;
    let mut c = Cur { b: body, i: 0 };
    let Some((ty, _)) = c.u8().zip(c.u64()) else {
        return Ok(None);
    };
    let mut f = Footprint::default();
    if ty == REC_GAP {
        control.check(0)?;
        return Ok(Some(f));
    }
    if ty != REC_SUMMARY && ty != REC_CHANGES {
        return Ok(None);
    }
    if c.u64().is_none()
        || c.u8().is_none()
        || c.u8().is_none()
        || c.varint().is_none()
        || c.varint().is_none()
    {
        return Ok(None);
    }
    f.meta = arc_slice_bytes(std::mem::size_of::<ChangeCommit>());
    for _ in 0..2 {
        let Some(n) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
            return Ok(None);
        };
        if c.bytes(n).is_none() {
            return Ok(None);
        }
        if n > 0 {
            f.meta += arc_slice_bytes(n);
        }
    }
    if ty == REC_SUMMARY {
        control.check(0)?;
        return Ok(Some(f));
    }
    let Some(n) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
        return Ok(None);
    };
    // each term takes at least its one-byte length
    if n > body.len() - c.i {
        return Ok(None);
    }
    f.terms = n as u64 * std::mem::size_of::<Arc<[u8]>>() as u64;
    for idx in 0..n {
        if C::CHECKS && idx.is_multiple_of(CHECK_STRIDE) {
            control.check(0)?;
        }
        let Some(len) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
            return Ok(None);
        };
        if c.bytes(len).is_none() {
            return Ok(None);
        }
        f.terms += arc_slice_bytes(len);
    }
    let Some(m) = c.varint().and_then(|v| usize::try_from(v).ok()) else {
        return Ok(None);
    };
    // each change takes at least five bytes
    if m > (body.len() - c.i) / 5 {
        return Ok(None);
    }
    f.changes = m as u64 * std::mem::size_of::<(bool, QuadKey)>() as u64;
    control.check(0)?;
    Ok(Some(f))
}

#[cfg(test)]
pub(super) fn footprint_checked(
    body: &[u8],
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<Footprint>> {
    footprint_with(body, &FnMutControl::new(check))
}

#[cfg(test)]
fn decode_admitted_checked(
    body: &[u8],
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<Record>> {
    decode_record_with(body, &FnMutControl::new(check), OwnedRecordSink::default())
}

#[cfg(test)]
fn frame_checked<'a>(
    buf: &'a [u8],
    at: usize,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<Option<(&'a [u8], usize)>> {
    frame_with(buf, at, &FnMutControl::new(check))
}

/// The next framed record of `buf` at `at` under `control`: (body, the offset after it).
/// `None` at the end, at a torn record or at damage.
fn frame_with<'a, C: Control>(
    buf: &'a [u8],
    at: usize,
    control: &C,
) -> Result<Option<(&'a [u8], usize)>> {
    control.check(0)?;
    let Some(end_h) = at.checked_add(8) else {
        return Ok(None);
    };
    let Some(h) = buf.get(at..end_h) else {
        return Ok(None);
    };
    let len = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
    let crc = u32::from_le_bytes(h[4..8].try_into().unwrap());
    if len == 0 {
        return Ok(None);
    }
    let Some(end) = end_h.checked_add(len) else {
        return Ok(None);
    };
    let Some(body) = buf.get(end_h..end) else {
        return Ok(None);
    };
    Ok((crc32_with(body, control)? == crc).then_some((body, end)))
}

/// The next framed record of `buf` at `at`: (body, the offset after it). `None` at the
/// end, at a torn record or at damage.
fn frame(buf: &[u8], at: usize) -> Option<(&[u8], usize)> {
    frame_with(buf, at, &Unlimited).expect("unlimited frame read cannot fail")
}

#[cfg(test)]
std::thread_local! {
    static FRAME_ALLOC_REFUSAL_MIN: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) struct RefuseFrameAlloc {
    prev: Option<usize>,
}

#[cfg(test)]
impl RefuseFrameAlloc {
    pub(super) fn new(min_len: usize) -> Self {
        let prev = FRAME_ALLOC_REFUSAL_MIN.with(|cell| cell.replace(Some(min_len)));
        Self { prev }
    }
}

#[cfg(test)]
impl Drop for RefuseFrameAlloc {
    fn drop(&mut self) {
        FRAME_ALLOC_REFUSAL_MIN.with(|cell| cell.set(self.prev));
    }
}

#[inline]
fn reserve_frame_body(len: usize) -> Result<Vec<u8>> {
    #[cfg(test)]
    if FRAME_ALLOC_REFUSAL_MIN.with(|cell| cell.get().is_some_and(|min| len >= min)) {
        return Err(Error::HistoryUnsupported(
            "history-log record allocation was refused".into(),
        ));
    }
    let mut body = Vec::new();
    body.try_reserve_exact(len).map_err(|_| {
        Error::HistoryUnsupported("history-log record allocation was refused".into())
    })?;
    Ok(body)
}

/// Read one framed record body from `file` at `offset` under `control`, verifying its
/// CRC-32 and admitting its allocation before reserving. Returns `Ok(None)` when `offset`
/// or the declared frame extends past `max_end`, when the length is zero, or when the
/// CRC does not match. When `FALLIBLE_ALLOC` is true, even `!C::CHECKS` callers reserve
/// the frame body fallibly instead of aborting on allocator refusal.
pub(super) fn read_file_frame_with<const FALLIBLE_ALLOC: bool, C: Control>(
    file: &File,
    offset: u64,
    max_end: Option<u64>,
    header_in_admit: bool,
    observe_chunk: bool,
    control: &C,
    admit: &mut impl FnMut(u64) -> Result<()>,
) -> Result<Option<Vec<u8>>> {
    control.check(0)?;
    if let Some(extent) = max_end
        && offset.checked_add(8).is_none_or(|end| end > extent)
    {
        return Ok(None);
    }
    let mut h = [0u8; 8];
    read_exact_at_with(file, &mut h, offset, control)?;
    let len = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
    let expected_crc = u32::from_le_bytes(h[4..8].try_into().unwrap());
    if len == 0 {
        return Ok(None);
    }
    if let Some(extent) = max_end
        && offset
            .checked_add(8)
            .and_then(|n| n.checked_add(len as u64))
            .is_none_or(|end| end > extent)
    {
        return Ok(None);
    }
    if !C::CHECKS {
        let mut body = if FALLIBLE_ALLOC {
            let mut body = reserve_frame_body(len)?;
            body.resize(len, 0);
            body
        } else {
            vec![0u8; len]
        };
        read_exact_at_with(file, &mut body, offset + 8, control)?;
        if observe_chunk {
            #[cfg(feature = "failpoints")]
            observe_changelog_read(ChangeLogReadEvent::RecordReadChunk);
        }
        return Ok((crc32(&body) == expected_crc).then_some(body));
    }
    let header_bytes = if header_in_admit { 8u64 } else { 0u64 };
    control.check(0)?;
    admit(header_bytes + len as u64)?;
    control.check(0)?;
    let mut body = reserve_frame_body(len)?;
    if header_in_admit && body.capacity() > len {
        admit(header_bytes + body.capacity() as u64)?;
        control.check(0)?;
    }
    let mut crc = flate2::Crc::new();
    while body.len() < len {
        control.check(0)?;
        let start = body.len();
        let end = start.saturating_add(64 << 10).min(len);
        body.resize(end, 0);
        let read_offset = offset
            .checked_add(8)
            .and_then(|n| n.checked_add(start as u64))
            .ok_or_else(|| Error::Corrupt("history-log offset overflow".into()))?;
        read_exact_at_with(file, &mut body[start..end], read_offset, control)?;
        if observe_chunk {
            #[cfg(feature = "failpoints")]
            observe_changelog_read(ChangeLogReadEvent::RecordReadChunk);
        }
        control.check(0)?;
        crc.update(&body[start..end]);
    }
    control.check(0)?;
    Ok((crc.sum() == expected_crc).then_some(body))
}

/// The FNV-1a hash of a term key in a role (graph, subject, predicate, object). Stable
/// across processes, since sealed indexes hold it.
fn term_hash(role: u8, key: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in std::iter::once(&role).chain(key) {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h
}

const ROLES: [u8; 4] = [ROLE_G, ROLE_S, ROLE_P, ROLE_O];

// ------------------------------------------------------------------- segments ------

/// Where a record is and what it covers.
#[derive(Clone, Copy, Debug)]
struct RecEntry {
    /// the last commit it covers (a commit's own number)
    seq: u64,
    offset: u64,
    /// the commit's timestamp (`i64::MIN` for a gap)
    ts: i64,
    /// a summary or gap record: its commits' changes are not recorded
    hole: Option<(u64, UnrecordedReason)>,
}

impl RecEntry {
    fn decode(c: &mut Cur<'_>) -> Option<Self> {
        let seq = c.u64()?;
        let offset = c.u64()?;
        let ts = c.u64()? as i64;
        let hole = match c.u8()? {
            0 => None,
            1 => Some((c.u64()?, UnrecordedReason::Bulk)),
            _ => Some((c.u64()?, UnrecordedReason::Gap)),
        };
        Some(Self {
            seq,
            offset,
            ts,
            hole,
        })
    }
}

/// A sorted, deduplicated slice of record ordinals within a segment's `[lo, hi)`.
#[derive(Clone, Copy)]
enum PostingRun<'a> {
    Sealed(&'a [(u64, u32)]),
    Live(&'a [u32]),
}

impl<'a> PostingRun<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Sealed(s) => s.len(),
            Self::Live(s) => s.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn pop(&mut self, descending: bool) -> Option<u32> {
        match (self, descending) {
            (Self::Sealed(s), false) => {
                let (&(_, o), rest) = s.split_first()?;
                *s = rest;
                Some(o)
            }
            (Self::Sealed(s), true) => {
                let (&(_, o), rest) = s.split_last()?;
                *s = rest;
                Some(o)
            }
            (Self::Live(s), false) => {
                let (&o, rest) = s.split_first()?;
                *s = rest;
                Some(o)
            }
            (Self::Live(s), true) => {
                let (&o, rest) = s.split_last()?;
                *s = rest;
                Some(o)
            }
        }
    }

    fn contains(&self, ord: u32) -> bool {
        match self {
            Self::Sealed(s) => s.binary_search_by_key(&ord, |&(_, o)| o).is_ok(),
            Self::Live(s) => s.binary_search(&ord).is_ok(),
        }
    }
}

/// Streams distinct candidate record ordinals in ascending or descending order
/// without copying posting lists.
enum CandidateStream<'a> {
    Range {
        lo: u32,
        hi: u32,
        descending: bool,
    },
    Single {
        run: PostingRun<'a>,
        descending: bool,
    },
    Merge {
        runs: Vec<PostingRun<'a>>,
        heap: std::collections::BinaryHeap<(u32, usize)>,
        descending: bool,
        last: Option<u32>,
    },
}

impl<'a> CandidateStream<'a> {
    fn next_ord(
        &mut self,
        checked: bool,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<u32>> {
        match self {
            Self::Range { lo, hi, descending } => {
                if *lo >= *hi {
                    return Ok(None);
                }
                if *descending {
                    *hi -= 1;
                    Ok(Some(*hi))
                } else {
                    let o = *lo;
                    *lo += 1;
                    Ok(Some(o))
                }
            }
            Self::Single { run, descending } => Ok(run.pop(*descending)),
            Self::Merge {
                runs,
                heap,
                descending,
                last,
            } => {
                let mut dups = 0usize;
                while let Some((key, idx)) = heap.pop() {
                    if checked && dups != 0 && dups.is_multiple_of(CHECK_STRIDE) {
                        check()?;
                    }
                    let ord = if *descending { key } else { u32::MAX - key };
                    if let Some(next) = runs[idx].pop(*descending) {
                        let next_key = if *descending { next } else { u32::MAX - next };
                        heap.push((next_key, idx));
                    }
                    if *last != Some(ord) {
                        *last = Some(ord);
                        return Ok(Some(ord));
                    }
                    dups += 1;
                }
                Ok(None)
            }
        }
    }
}

fn hole_key(h: &Unrecorded) -> (u64, u8, u64) {
    (h.from, h.reason as u8, h.to)
}

fn reverse_holes_with<C: Control>(holes: &mut [Unrecorded], control: &C) -> Result<()> {
    let len = holes.len();
    for i in 0..(len / 2) {
        if C::CHECKS && i != 0 && i.is_multiple_of(CHECK_STRIDE) {
            control.check(0)?;
        }
        holes.swap(i, len - 1 - i);
    }
    Ok(())
}

pub(super) fn sort_holes_with<const PER_STEP: bool, C: Control, K: Ord>(
    holes: &mut [Unrecorded],
    control: &C,
    key: impl Fn(&Unrecorded) -> K,
) -> Result<()> {
    let len = holes.len();
    if len <= 1 {
        return Ok(());
    }
    let mut steps = 0usize;
    let mut sift_down = |slice: &mut [Unrecorded], mut root: usize, end: usize| -> Result<()> {
        loop {
            if C::CHECKS && (PER_STEP || (steps != 0 && steps.is_multiple_of(CHECK_STRIDE))) {
                control.check(0)?;
            }
            steps += 1;
            let left = root * 2 + 1;
            if left >= end {
                break;
            }
            let mut swap = root;
            if key(&slice[swap]) < key(&slice[left]) {
                swap = left;
            }
            let right = left + 1;
            if right < end && key(&slice[swap]) < key(&slice[right]) {
                swap = right;
            }
            if swap == root {
                break;
            }
            slice.swap(root, swap);
            root = swap;
        }
        Ok(())
    };
    for start in (0..(len / 2)).rev() {
        sift_down(holes, start, len)?;
    }
    for end in (1..len).rev() {
        holes.swap(0, end);
        sift_down(holes, 0, end)?;
    }
    if C::CHECKS && PER_STEP {
        control.check(0)?;
    }
    Ok(())
}

pub(super) fn dedup_holes_with<const PER_STEP: bool, C: Control>(
    holes: &mut Vec<Unrecorded>,
    control: &C,
) -> Result<()> {
    if holes.len() <= 1 {
        if C::CHECKS && PER_STEP {
            control.check(0)?;
        }
        return Ok(());
    }
    let mut write = 0usize;
    for read in 1..holes.len() {
        if C::CHECKS && (PER_STEP || read.is_multiple_of(CHECK_STRIDE)) {
            control.check(0)?;
        }
        let b = holes[read];
        let a = &mut holes[write];
        if a.reason == b.reason && b.from <= a.to.saturating_add(1) {
            a.to = a.to.max(b.to);
        } else {
            write += 1;
            holes[write] = b;
        }
    }
    holes.truncate(write + 1);
    if C::CHECKS && PER_STEP {
        control.check(0)?;
    }
    Ok(())
}

#[cfg(test)]
fn reverse_holes_checked(
    holes: &mut [Unrecorded],
    checked: bool,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    if checked {
        reverse_holes_with(holes, &FnMutControl::new(check))
    } else {
        reverse_holes_with(holes, &Unlimited)
    }
}

#[cfg(test)]
fn sort_holes_checked(
    holes: &mut [Unrecorded],
    checked: bool,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    if checked {
        sort_holes_with::<false, _, _>(holes, &FnMutControl::new(check), hole_key)
    } else {
        sort_holes_with::<false, _, _>(holes, &Unlimited, hole_key)
    }
}

#[cfg(test)]
fn dedup_holes_checked(
    holes: &mut Vec<Unrecorded>,
    checked: bool,
    check: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    if checked {
        dedup_holes_with::<false, _>(holes, &FnMutControl::new(check))
    } else {
        dedup_holes_with::<false, _>(holes, &Unlimited)
    }
}

/// Collects unrecorded ranges incrementally, merging adjacent/overlapping ranges of the
/// same reason on arrival and normalizing cooperatively on [`HoleCollector::finish`].
struct HoleCollector<'a> {
    holes: Vec<Unrecorded>,
    guard: Option<BudgetGuard<'a>>,
    descending: bool,
    ordered: bool,
}

impl<'a> HoleCollector<'a> {
    fn new(budget: Option<&'a MemoryBudget>, descending: bool) -> Self {
        Self {
            holes: Vec::new(),
            guard: budget.map(MemoryBudget::guard),
            descending,
            ordered: true,
        }
    }

    fn push(&mut self, hole: Unrecorded) -> Result<()> {
        if hole.from > hole.to {
            self.ordered = false;
        } else if self.ordered
            && let Some(last) = self.holes.last_mut()
        {
            if self.descending {
                if last.reason == hole.reason
                    && hole.to <= last.to
                    && hole.to.saturating_add(1) >= last.from
                {
                    last.from = last.from.min(hole.from);
                    return Ok(());
                }
                if hole.to >= last.from {
                    self.ordered = false;
                }
            } else {
                if last.reason == hole.reason
                    && hole.from >= last.from
                    && hole.from <= last.to.saturating_add(1)
                {
                    last.to = last.to.max(hole.to);
                    return Ok(());
                }
                if last.to >= hole.from {
                    self.ordered = false;
                }
            }
        }
        if self.holes.len() == self.holes.capacity()
            && let Some(guard) = self.guard.as_mut()
        {
            let size = std::mem::size_of::<Unrecorded>() as u64;
            let old = (self.holes.capacity() as u64).saturating_mul(size);
            let more = self.holes.capacity().max(16);
            let new = (self.holes.capacity().saturating_add(more) as u64).saturating_mul(size);
            guard.resize(old.saturating_add(new))?;
            self.holes.try_reserve_exact(more).map_err(|_| {
                Error::HistoryUnsupported("history unrecorded-range allocation was refused".into())
            })?;
            guard.resize((self.holes.capacity() as u64).saturating_mul(size))?;
        }
        self.holes.push(hole);
        Ok(())
    }

    fn finish(
        self,
        checked: bool,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Vec<Unrecorded>> {
        if checked {
            self.finish_with(&FnMutControl::new(check))
        } else {
            self.finish_with(&Unlimited)
        }
    }

    fn finish_with<C: Control>(mut self, control: &C) -> Result<Vec<Unrecorded>> {
        control.check(0)?;
        if self.ordered {
            if self.descending {
                reverse_holes_with(&mut self.holes, control)?;
            }
        } else {
            sort_holes_with::<false, _, _>(&mut self.holes, control, hole_key)?;
            dedup_holes_with::<false, _>(&mut self.holes, control)?;
        }
        control.check(0)?;
        Ok(self.holes)
    }
}

type DecodedSegIndex<'a> = (u64, u64, SegIndex, Option<BudgetGuard<'a>>);

/// The index of one segment.
#[derive(Clone, Default)]
struct SegIndex {
    recs: Vec<RecEntry>,
    /// (term hash, record number), sorted (sealed segments)
    postings: Vec<(u64, u32)>,
    /// term hash → record numbers, ascending (the open segment)
    live: FxHashMap<u64, Vec<u32>>,
}

impl SegIndex {
    fn note(&mut self, r: &Record, offset: u64) {
        let ord = self.recs.len() as u32;
        let hole = match r {
            Record::Changes(..) => None,
            Record::Summary(_) => Some((r.first(), UnrecordedReason::Bulk)),
            Record::Gap { from, .. } => Some((*from, UnrecordedReason::Gap)),
        };
        // a gap takes the timestamp before it, so that timestamps stay ordered
        let prev = self.recs.last().map_or(i64::MIN, |e| e.ts);
        self.recs.push(RecEntry {
            seq: r.last(),
            offset,
            ts: r.timestamp().unwrap_or(prev),
            hole,
        });
        if let Record::Changes(_, changes) = r {
            for (_, k) in changes {
                for (role, t) in ROLES.iter().zip(k) {
                    let v = self.live.entry(term_hash(*role, t)).or_default();
                    if v.last() != Some(&ord) {
                        v.push(ord);
                    }
                }
            }
        }
    }

    /// Move the live postings into the sorted list.
    fn seal(&mut self) {
        let mut p: Vec<(u64, u32)> = std::mem::take(&mut self.postings);
        for (h, ords) in self.live.drain() {
            p.extend(ords.into_iter().map(|o| (h, o)));
        }
        p.sort_unstable();
        p.dedup();
        self.postings = p;
    }

    /// Sorted, deduplicated posting runs for `hash` restricted to `lo..hi`.
    fn runs_in_range(&self, hash: u64, lo: u32, hi: u32) -> [PostingRun<'_>; 2] {
        let p_lo = self
            .postings
            .partition_point(|&(h, o)| h < hash || (h == hash && o < lo));
        let p_hi = if self
            .postings
            .get(p_lo)
            .is_some_and(|&(h, o)| h == hash && o < hi)
        {
            p_lo + self.postings[p_lo..].partition_point(|&(h, o)| h == hash && o < hi)
        } else {
            p_lo
        };
        let sealed = PostingRun::Sealed(&self.postings[p_lo..p_hi]);
        let live = match self.live.get(&hash) {
            Some(v) => {
                let l_lo = v.partition_point(|&o| o < lo);
                let l_hi = l_lo + v[l_lo..].partition_point(|&o| o < hi);
                PostingRun::Live(&v[l_lo..l_hi])
            }
            None => PostingRun::Live(&[]),
        };
        [sealed, live]
    }

    fn encode(&self, dataset_id: uuid::Uuid, first: u64, last: u64) -> Vec<u8> {
        let mut body = Vec::with_capacity(self.recs.len() * 33 + self.postings.len() * 12);
        for r in &self.recs {
            body.extend_from_slice(&r.seq.to_le_bytes());
            body.extend_from_slice(&r.offset.to_le_bytes());
            body.extend_from_slice(&r.ts.to_le_bytes());
            match r.hole {
                None => body.push(0),
                Some((from, reason)) => {
                    body.push(match reason {
                        UnrecordedReason::Bulk => 1,
                        _ => 2,
                    });
                    body.extend_from_slice(&from.to_le_bytes());
                }
            }
        }
        for (h, o) in &self.postings {
            body.extend_from_slice(&h.to_le_bytes());
            body.extend_from_slice(&o.to_le_bytes());
        }
        let mut out = Vec::with_capacity(IDX_HEADER + body.len());
        out.extend_from_slice(IDX_MAGIC);
        out.extend_from_slice(&FORMAT.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(dataset_id.as_bytes());
        out.extend_from_slice(&first.to_le_bytes());
        out.extend_from_slice(&last.to_le_bytes());
        out.extend_from_slice(&(self.recs.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.postings.len() as u32).to_le_bytes());
        out.extend_from_slice(&crc32(&body).to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        debug_assert_eq!(out.len(), IDX_HEADER);
        out.extend_from_slice(&body);
        out
    }

    /// Decode an index file: (first, last, index).
    fn decode(b: &[u8], dataset_id: uuid::Uuid) -> Option<(u64, u64, SegIndex)> {
        Self::decode_with(b, dataset_id, &Unlimited, None)
            .ok()
            .flatten()
            .map(|(first, last, ix, _)| (first, last, ix))
    }

    fn decode_with<'a, C: Control>(
        b: &[u8],
        dataset_id: uuid::Uuid,
        control: &C,
        budget: Option<&'a MemoryBudget>,
    ) -> Result<Option<DecodedSegIndex<'a>>> {
        if b.len() < IDX_HEADER || &b[0..8] != IDX_MAGIC {
            return Ok(None);
        }
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        if u32_at(8) != FORMAT || b[16..32] != *dataset_id.as_bytes() {
            return Ok(None);
        }
        let (first, last) = (u64_at(32), u64_at(40));
        let (nrecs, nposts) = (u32_at(48) as usize, u32_at(52) as usize);
        let body = &b[IDX_HEADER..];
        let actual_crc = if C::CHECKS {
            crc32_with(body, control)?
        } else {
            #[cfg(test)]
            open_tests::observe(open_tests::Event::IndexCrcChunk);
            crc32(body)
        };
        if actual_crc != u32_at(56) {
            return Ok(None);
        }
        let min_bytes = (nrecs as u64)
            .saturating_mul(25)
            .saturating_add((nposts as u64).saturating_mul(12));
        if min_bytes > body.len() as u64 {
            return Ok(None);
        }
        let mut c = Cur { b: body, i: 0 };
        let mut ix = SegIndex::default();
        let decoded_guard = if let Some(budget) = budget {
            let decoded = arc_slice_bytes(std::mem::size_of::<SegIndex>())
                .saturating_add(
                    (nrecs as u64).saturating_mul(std::mem::size_of::<RecEntry>() as u64),
                )
                .saturating_add(
                    (nposts as u64).saturating_mul(std::mem::size_of::<(u64, u32)>() as u64),
                );
            let mut guard = budget.reserve(decoded)?;
            ix.recs.try_reserve_exact(nrecs).map_err(|_| {
                Error::HistoryUnsupported("history-log index allocation was refused".into())
            })?;
            ix.postings.try_reserve_exact(nposts).map_err(|_| {
                Error::HistoryUnsupported("history-log index allocation was refused".into())
            })?;
            let actual = arc_slice_bytes(std::mem::size_of::<SegIndex>())
                .saturating_add(
                    (ix.recs.capacity() as u64)
                        .saturating_mul(std::mem::size_of::<RecEntry>() as u64),
                )
                .saturating_add(
                    (ix.postings.capacity() as u64)
                        .saturating_mul(std::mem::size_of::<(u64, u32)>() as u64),
                );
            guard.resize(actual)?;
            Some(guard)
        } else {
            None
        };
        #[cfg(test)]
        open_tests::observe(open_tests::Event::IndexRecords);
        #[cfg(feature = "failpoints")]
        observe_changelog_read(ChangeLogReadEvent::IndexDecode);
        for idx in 0..nrecs {
            if C::CHECKS && idx.is_multiple_of(CHECK_STRIDE) {
                control.check(0)?;
            }
            #[cfg(test)]
            open_tests::observe(open_tests::Event::IndexRecord);
            let Some(entry) = RecEntry::decode(&mut c) else {
                return Ok(None);
            };
            ix.recs.push(entry);
        }
        let mut prev_posting: Option<(u64, u32)> = None;
        for idx in 0..nposts {
            if C::CHECKS && idx.is_multiple_of(CHECK_STRIDE) {
                control.check(0)?;
            }
            #[cfg(test)]
            open_tests::observe(open_tests::Event::IndexPosting);
            let Some((h, raw)) = c.u64().zip(c.bytes(4)) else {
                return Ok(None);
            };
            let o = u32::from_le_bytes(raw.try_into().unwrap());
            if o as usize >= nrecs || prev_posting.is_some_and(|prev| prev >= (h, o)) {
                return Ok(None);
            }
            prev_posting = Some((h, o));
            ix.postings.push((h, o));
        }
        if c.i != body.len() {
            return Ok(None);
        }
        control.check(0)?;
        Ok(Some((first, last, ix, decoded_guard)))
    }
}

struct Segment {
    /// the first commit it covers
    first: u64,
    /// the last commit it covers
    last: u64,
    /// the newest commit timestamp it holds (`i64::MIN` for none)
    last_ts: i64,
    /// bytes, its header included
    bytes: u64,
    /// the file (persistent stores)
    path: Option<PathBuf>,
    /// the bytes (in-memory stores)
    mem: Vec<u8>,
    sealed: bool,
    /// the index: always for the open segment and in memory, loaded on demand for a
    /// sealed persistent one
    index: Option<Arc<SegIndex>>,
}

impl Segment {
    fn idx_path(&self) -> Option<PathBuf> {
        self.path.as_ref().map(|p| p.with_extension("idx"))
    }
}

fn seg_name(first: u64) -> String {
    format!("{first:020}.log")
}

fn seg_header(dataset_id: uuid::Uuid) -> [u8; SEG_HEADER] {
    let mut h = [0u8; SEG_HEADER];
    h[0..8].copy_from_slice(SEG_MAGIC);
    h[8..12].copy_from_slice(&FORMAT.to_le_bytes());
    h[16..32].copy_from_slice(dataset_id.as_bytes());
    h
}

/// Rewrite the dataset UUID in `<root>/changes/*.log` and `*.idx` headers from `old` to
/// `new` atomically (idempotent if already `new`; spec F10 §2.7).
pub(crate) fn reidentify_changelog_dir(
    root: &Path,
    old: uuid::Uuid,
    new: uuid::Uuid,
) -> Result<()> {
    let dir = root.join(CHANGES_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        let expected_magic = match ext {
            Some("log") => SEG_MAGIC,
            Some("idx") => IDX_MAGIC,
            _ => continue,
        };
        let mut buf = std::fs::read(&path)?;
        if buf.len() >= SEG_HEADER && &buf[0..8] == expected_magic && buf[16..32] == *old.as_bytes()
        {
            buf[16..32].copy_from_slice(new.as_bytes());
            write_atomic(&path, &buf)?;
        }
    }
    sync_dir(&dir)
}

/// The records of a segment's bytes: (record, offset), stopping at the first torn or
/// damaged one. Returns the records and the length of the good prefix.
fn scan_bytes(buf: &[u8]) -> (Vec<(Record, u64)>, usize) {
    let mut out = Vec::new();
    let mut at = SEG_HEADER;
    while let Some((body, next)) = frame(buf, at) {
        let Some(r) = decode(body) else { break };
        // records follow each other without holes
        if !consecutive(out.last().map(|(prev, _)| Record::last(prev)), r.first()) {
            break;
        }
        out.push((r, at as u64));
        at = next;
    }
    (out, at.min(buf.len()).max(SEG_HEADER.min(buf.len())))
}

// ------------------------------------------------------------------ the log ------

/// How the log is configured (from the store's options and the dataset's settings).
#[derive(Clone, Copy, Debug)]
pub(crate) struct LogLimits {
    pub segment_bytes: u64,
    pub default_max_bytes: u64,
    pub default_on: bool,
    pub bulk_max_quads: u64,
    /// the capacity of the store's history cache, which also bounds what a query for
    /// periods holds
    pub history_cache_bytes: u64,
}

struct Inner {
    segs: Vec<Segment>,
    /// the open segment's file
    file: Option<File>,
    /// the open segment file's length: records, then zeros written ahead of them
    alloc: u64,
    /// The last possible data byte, including a failed append.
    written_end: u64,
    /// unsynced bytes were written
    dirty: bool,
    /// the newest commit covered (`None`: nothing recorded yet)
    last: Option<u64>,
    /// the log stopped recording after an error
    failed: Option<String>,
    last_sync: Instant,
    /// recently used sealed indexes, by segment first commit
    cache: VecDeque<(u64, Arc<SegIndex>)>,
}

/// A dataset's change log (see the module documentation).
pub struct ChangeLog {
    /// A cold attachment owns descriptors only, never a writer or index sidecar.
    readonly: Option<readonly::ReadOnlyLog>,
    dataset_id: arc_swap::ArcSwap<uuid::Uuid>,
    /// `<root>/changes` (persistent stores)
    dir: Option<PathBuf>,
    root: Option<PathBuf>,
    limits: LogLimits,
    quota: Option<Arc<super::quota::Quota>>,
    settings: Mutex<ChangeLogSettings>,
    enabled: AtomicBool,
    inner: Mutex<Inner>,
    /// The first commits that history readers still need, with the number of readers
    /// pinning each (see [`LogPin`]). Retention keeps every segment at or after the
    /// oldest, and the log cannot be turned off while any is held. Lock order: `inner`
    /// before `pins`, and only `settings` is locked while `pins` is held, by
    /// [`ChangeLog::set_settings`].
    pins: Mutex<std::collections::BTreeMap<u64, usize>>,
    pending: Mutex<VecDeque<Pending>>,
    /// the background writer has been told about the queue
    scheduled: AtomicBool,
    /// hand queued commits to the background writer (tests turn it off)
    background: AtomicBool,
    /// lowest commit pinned by an active replay retention fence (`u64::MAX` when none)
    replay_floor: arc_swap::ArcSwapOption<AtomicU64>,
    /// number of segments whose index was opened by `unrecorded_in*` (telemetry / tests)
    unrecorded_segments_inspected: AtomicU64,
    /// number of segment headers visited by `unrecorded_in*` and `commits` (telemetry / tests)
    segment_headers_visited: AtomicU64,
    /// how many times the log dropped recorded commits (a trim, a reset or a reopen),
    /// counted after the drop, so readers can tell without a lock that commits it held
    /// may be gone
    drops: AtomicU64,
    /// How many times the log discarded all of its records and started again, counted
    /// under `inner`. Pins do not hold a reset back, so a paged reader compares the count
    /// and refuses to go on rather than read an empty log as the end of its range.
    resets: AtomicU64,
    me: Weak<ChangeLog>,
}

/// A summary of the log for status reports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeLogStatus {
    pub enabled: bool,
    /// the oldest and newest commits covered
    pub first: Option<u64>,
    pub last: Option<u64>,
    pub segments: usize,
    pub bytes: u64,
    /// commits queued and not yet appended
    pub pending: usize,
    pub settings: ChangeLogSettings,
    /// the effective size limit (0: unlimited)
    pub max_bytes: u64,
    /// why the log stopped recording, if it did
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `(author, message)` metadata recorded for one commit in the change log.
pub type CommitChangeMeta = (Option<Arc<str>>, Option<Arc<str>>);

impl ChangeLog {
    /// The capacity of the store's history cache.
    pub(super) fn history_cache_bytes(&self) -> u64 {
        self.limits.history_cache_bytes
    }

    pub(super) fn read_only_through(&self) -> Option<u64> {
        self.readonly.as_ref().map(|reader| reader.through)
    }

    /// An in-memory store's log.
    pub(crate) fn memory(dataset_id: uuid::Uuid, limits: LogLimits) -> Arc<ChangeLog> {
        Self::new(
            dataset_id,
            None,
            limits,
            ChangeLogSettings::default(),
            Inner::empty(),
            None,
            None,
        )
    }

    fn new(
        dataset_id: uuid::Uuid,
        root: Option<&Path>,
        limits: LogLimits,
        settings: ChangeLogSettings,
        inner: Inner,
        readonly: Option<readonly::ReadOnlyLog>,
        quota: Option<Arc<super::quota::Quota>>,
    ) -> Arc<ChangeLog> {
        let enabled = settings.enabled.unwrap_or(limits.default_on);
        Arc::new_cyclic(|me| ChangeLog {
            readonly,
            dataset_id: arc_swap::ArcSwap::from_pointee(dataset_id),
            dir: root.map(|r| r.join(CHANGES_DIR)),
            root: root.map(Path::to_path_buf),
            limits,
            quota,
            settings: Mutex::new(settings),
            enabled: AtomicBool::new(enabled),
            inner: Mutex::new(inner),
            pins: Mutex::new(std::collections::BTreeMap::new()),
            pending: Mutex::new(VecDeque::new()),
            scheduled: AtomicBool::new(false),
            background: AtomicBool::new(true),
            replay_floor: arc_swap::ArcSwapOption::empty(),
            unrecorded_segments_inspected: AtomicU64::new(0),
            segment_headers_visited: AtomicU64::new(0),
            drops: AtomicU64::new(0),
            resets: AtomicU64::new(0),
            me: me.clone(),
        })
    }

    /// Bind the store's shared atomic replay retention floor so segment pruning protects
    /// pinned replay positions lock-free.
    pub(crate) fn bind_replay_floor(&self, floor: Arc<AtomicU64>) {
        self.replay_floor.store(Some(floor));
    }

    /// Cumulative number of overlapping segment indexes opened by `unrecorded_in*`.
    #[doc(hidden)]
    pub fn unrecorded_segments_inspected(&self) -> u64 {
        self.unrecorded_segments_inspected.load(Ordering::Relaxed)
    }

    /// Cumulative number of segment headers visited by `unrecorded_in*` and `commits`.
    #[doc(hidden)]
    pub fn segment_headers_visited(&self) -> u64 {
        self.segment_headers_visited.load(Ordering::Relaxed)
    }

    /// Constant-time `(first, last)` commit bounds held by the change log, avoiding the
    /// full-segment byte sum in [`Self::status`].
    pub(crate) fn commit_bounds(&self) -> Option<(u64, u64)> {
        if let Some(reader) = &self.readonly {
            return reader.coverage().ok().and_then(|(f, l)| Some((f?, l?)));
        }
        let inner = self.inner.lock();
        Some((inner.segs.first()?.first, inner.last?))
    }

    /// Open a persistent store's log: sealed segments are listed (their indexes are
    /// read on demand, and rebuilt if missing), the open segment is read and a torn
    /// tail truncated. A log of another dataset is set aside.
    pub(crate) fn open(
        root: &Path,
        dataset_id: uuid::Uuid,
        limits: LogLimits,
        quota: Arc<super::quota::Quota>,
    ) -> Result<Arc<ChangeLog>> {
        let settings = read_settings(root)?;
        let dir = root.join(CHANGES_DIR);
        let inner = match Self::open_dir(&dir, dataset_id)? {
            Some(i) => i,
            None => Inner::empty(),
        };
        let log = Self::new(
            dataset_id,
            Some(root),
            limits,
            settings,
            inner,
            None,
            Some(quota),
        );
        if !log.enabled.load(Ordering::Relaxed) && dir.exists() {
            // turned off while the store was closed: nothing is kept
            log.remove_all()?;
        }
        Ok(log)
    }

    fn open_dir(dir: &Path, dataset_id: uuid::Uuid) -> Result<Option<Inner>> {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut logs: Vec<(u64, PathBuf)> = Vec::new();
        let mut idxs: Vec<(u64, PathBuf)> = Vec::new();
        for e in entries {
            let e = e?;
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".tmp") {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let Some((first, ext)) = segment_name(&name) else {
                continue;
            };
            match ext {
                "log" => logs.push((first, path)),
                "idx" => idxs.push((first, path)),
                _ => {}
            }
        }
        logs.sort();
        // an index whose segment is gone (retention removed the log first)
        for (first, p) in &idxs {
            if !logs.iter().any(|(f, _)| f == first) {
                let _ = std::fs::remove_file(p);
            }
        }
        let mut segs: Vec<Segment> = Vec::new();
        let n = logs.len();
        for (i, (first, path)) in logs.into_iter().enumerate() {
            let last_seg = i + 1 == n;
            let mut header = [0u8; SEG_HEADER];
            let len = {
                let mut f = File::open(&path)?;
                let len = f.metadata()?.len();
                if len < SEG_HEADER as u64 || f.read_exact(&mut header).is_err() {
                    // a segment cut short as it was created: nothing in it
                    drop(f);
                    if last_seg {
                        std::fs::remove_file(&path)?;
                        continue;
                    }
                    return Err(Error::Corrupt(format!(
                        "{}: a sealed change log segment without a header",
                        path.display()
                    )));
                }
                len
            };
            if &header[0..8] != SEG_MAGIC || header[16..32] != *dataset_id.as_bytes() {
                // another dataset's log (a copied directory): set it aside
                let aside =
                    dir.with_file_name(format!("{CHANGES_DIR}.stale-{}", crate::commit::now_ms()));
                tracing::warn!(
                    target: "sparkles::store::changelog",
                    dir = %dir.display(),
                    "the change log does not belong to this dataset; set aside as {}",
                    aside.display()
                );
                std::fs::rename(dir, &aside)?;
                return Ok(None);
            }
            let mut seg = Segment {
                first,
                last: first.saturating_sub(1),
                last_ts: i64::MIN,
                bytes: len,
                path: Some(path.clone()),
                mem: Vec::new(),
                sealed: !last_seg,
                index: None,
            };
            if !last_seg {
                // a sealed segment: its index file says what it covers
                let idx = std::fs::read(path.with_extension("idx"))
                    .ok()
                    .and_then(|b| SegIndex::decode(&b, dataset_id));
                match idx {
                    Some((f, l, ix)) if f == first => {
                        seg.last = l;
                        seg.last_ts = ix.recs.iter().map(|r| r.ts).max().unwrap_or(i64::MIN);
                    }
                    _ => {
                        // the index was never written (a crash while sealing): rebuild it
                        let buf = std::fs::read(&path)?;
                        let (recs, good) = scan_bytes(&buf);
                        let mut ix = SegIndex::default();
                        for (r, off) in &recs {
                            ix.note(r, *off);
                        }
                        ix.seal();
                        seg.last = recs.last().map_or(first.saturating_sub(1), |r| r.0.last());
                        seg.last_ts = ix.recs.iter().map(|r| r.ts).max().unwrap_or(i64::MIN);
                        if good < buf.len() {
                            tracing::warn!(
                                target: "sparkles::store::changelog",
                                "{}: damaged change log records from byte {good} are ignored",
                                path.display()
                            );
                        }
                        let idx_path = path.with_extension("idx");
                        write_synced_atomic(&idx_path, &ix.encode(dataset_id, first, seg.last))?;
                    }
                }
            } else {
                // the open segment: read it, truncate a torn tail, index it in memory
                let buf = std::fs::read(&path)?;
                let (recs, good) = scan_bytes(&buf);
                if good < buf.len() {
                    let f = OpenOptions::new().write(true).open(&path)?;
                    f.set_len(good as u64)?;
                    f.sync_all()?;
                    seg.bytes = good as u64;
                }
                let mut ix = SegIndex::default();
                for (r, off) in &recs {
                    ix.note(r, *off);
                }
                seg.last = recs.last().map_or(first.saturating_sub(1), |r| r.0.last());
                seg.last_ts = ix.recs.iter().map(|r| r.ts).max().unwrap_or(i64::MIN);
                seg.index = Some(Arc::new(ix));
                if recs.is_empty() {
                    // an empty open segment is created again with the next record
                    std::fs::remove_file(&path)?;
                    continue;
                }
            }
            segs.push(seg);
        }
        sync_dir(dir)?;
        let last = segs.last().map(|s| s.last);
        let file = match segs.last() {
            Some(s) if !s.sealed => Some(super::wal::open_for_append(
                s.path.as_ref().expect("persistent"),
                super::wal::PLAIN_VERSION,
            )?),
            _ => None,
        };
        let alloc = match &file {
            Some(f) => f.metadata()?.len(),
            None => 0,
        };
        Ok(Some(Inner {
            segs,
            file,
            alloc,
            written_end: alloc,
            dirty: false,
            last,
            failed: None,
            last_sync: Instant::now(),
            cache: VecDeque::new(),
        }))
    }

    /// How many times the log dropped recorded commits: a trim of its oldest segments,
    /// a reset or a reopen. It never moves back, and reads take no lock.
    #[doc(hidden)]
    pub fn drops(&self) -> u64 {
        self.drops.load(Ordering::Acquire)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn hold_inner_for_test(&self) -> impl Drop + '_ {
        self.inner.lock()
    }

    /// The newest commit recorded (queued commits not included).
    pub(crate) fn last(&self) -> Option<u64> {
        if self.readonly.is_some() {
            return self.status().last;
        }
        self.inner.lock().last
    }

    /// Hand queued commits to the background writer, or not (tests that look at the
    /// queue, or simulate a crash before anything was written).
    pub fn set_background(&self, on: bool) {
        self.background.store(on, Ordering::Relaxed);
    }

    /// Queue a commit (the commit path: no I/O).
    pub(crate) fn push(&self, p: Pending) {
        if self.readonly.is_some() || !self.is_enabled() {
            return;
        }
        self.pending.lock().push_back(p);
        if self.background.load(Ordering::Relaxed) && !self.scheduled.swap(true, Ordering::AcqRel) {
            worker().send(self.me.clone());
        }
    }

    /// Append every queued commit. With `sync`, the log is durable afterwards.
    pub(crate) fn flush(&self, sync: bool) -> Result<()> {
        if self.readonly.is_some() {
            // This mode cannot queue a record or own a writable file.
            return Ok(());
        }
        let mut inner = self.inner.lock();
        self.scheduled.store(false, Ordering::Release);
        loop {
            let batch: Vec<Pending> = self.pending.lock().drain(..).collect();
            if batch.is_empty() {
                break;
            }
            for p in batch {
                if inner.failed.is_some() {
                    continue;
                }
                if let Err(e) = self.append_pending(&mut inner, p) {
                    tracing::warn!(target: "sparkles::store::changelog", error = %e, "the change log stopped recording");
                    inner.failed = Some(e.to_string());
                }
            }
        }
        if sync || inner.last_sync.elapsed() >= SYNC_EVERY {
            self.sync_locked(&mut inner)?;
        }
        Ok(())
    }

    /// Like [`flush`](Self::flush), bounding log and pending-queue lock waits and
    /// backlog work to `o`'s deadline, cancellation, and `no_wait` controls.
    pub(crate) fn flush_until(&self, sync: bool, o: &crate::guard::WriteOptions) -> Result<()> {
        self.flush_with(sync, o, None)
    }

    /// [`flush_until`](Self::flush_until) under any control. `budget` admits what a
    /// record takes while it is built. A commit whose record the control or the budget
    /// refuses stays queued for the next flush, and the log goes on recording.
    pub(crate) fn flush_with<C: Control>(
        &self,
        sync: bool,
        o: &C,
        budget: Option<&MemoryBudget>,
    ) -> Result<()> {
        if self.readonly.is_some() {
            // This mode cannot queue a record or own a writable file.
            return Ok(());
        }
        o.check(0)?;
        let mut inner = o.lock(&self.inner)?;
        loop {
            o.check(0)?;
            let next = {
                let mut pending = o.lock(&self.pending)?;
                let item = pending.pop_front();
                if item.is_none() {
                    self.scheduled.store(false, Ordering::Release);
                }
                item
            };
            let Some(p) = next else {
                break;
            };
            if inner.failed.is_some() {
                continue;
            }
            let _held = match Self::prepare_pending(p, o, budget) {
                Ok((rec, held)) => {
                    if let Err(e) = self.append(&mut inner, rec) {
                        tracing::warn!(target: "sparkles::store::changelog", error = %e, "the change log stopped recording");
                        inner.failed = Some(e.to_string());
                    }
                    held
                }
                Err((p, e @ (Error::BudgetExceeded(_) | Error::Cancelled | Error::Timeout))) => {
                    // `inner` is held, so no later commit has been recorded meanwhile
                    self.pending.lock().push_front(p);
                    return Err(e);
                }
                Err((_, e)) => {
                    tracing::warn!(target: "sparkles::store::changelog", error = %e, "the change log stopped recording");
                    inner.failed = Some(e.to_string());
                    None
                }
            };
        }
        if sync {
            self.sync_locked(&mut inner)?;
        } else if inner.last_sync.elapsed() >= SYNC_EVERY {
            o.check(0)?;
            self.sync_locked(&mut inner)?;
        }
        Ok(())
    }

    /// Give back the unused space before the store closes, even when snapshots
    /// still hold the log for reads.
    pub(super) fn trim(&self) -> Result<()> {
        let mut inner = self.inner.lock();
        if let Some(file) = &inner.file
            && inner.failed.is_none()
            && inner.alloc > inner.written_end
        {
            self.withdraw_padding();
            let result = file.set_len(inner.written_end);
            if result.is_ok() {
                inner.alloc = inner.written_end;
            }
            // A quota walk may have cached the old length after padding was withdrawn.
            if let Some(quota) = &self.quota {
                quota.account_changes(self.dataset_id(), inner.alloc - inner.written_end, None);
            }
            result?;
            inner.file.as_ref().expect("open segment").sync_data()?;
        }
        // Retained readers open segments by path. Do not keep the writer
        // handle alive after shutdown on Windows.
        #[cfg(windows)]
        {
            inner.file = None;
        }
        Ok(())
    }

    fn dataset_id(&self) -> uuid::Uuid {
        **self.dataset_id.load()
    }

    /// Update the live change log's dataset id and reopen its directory after an atomic
    /// on-disk reidentification (spec F10 §2.7).
    pub(crate) fn reopen_after_reidentify(&self, new_id: uuid::Uuid) -> Result<()> {
        let mut inner = self.inner.lock();
        self.dataset_id.store(Arc::new(new_id));
        if let Some(dir) = &self.dir {
            inner.file = None;
            *inner = Self::open_dir(dir, new_id)?.unwrap_or_else(Inner::empty);
            self.drops.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    pub(super) fn open_segment_end(&self) -> Option<(PathBuf, u64)> {
        let inner = self.inner.lock();
        inner.file.as_ref()?;
        Some((inner.segs.last()?.path.clone()?, inner.written_end))
    }

    /// Unused preallocated tail bytes currently held in the open change-log segment.
    pub(crate) fn preallocated(&self) -> u64 {
        let inner = self.inner.lock();
        inner.alloc.saturating_sub(inner.written_end)
    }

    fn withdraw_padding(&self) {
        if let Some(quota) = &self.quota {
            quota.account_changes(self.dataset_id(), 0, None);
        }
    }

    fn sync_locked(&self, inner: &mut Inner) -> Result<()> {
        if inner.dirty
            && let Some(f) = &inner.file
        {
            f.sync_data()?;
        }
        inner.dirty = false;
        inner.last_sync = Instant::now();
        Ok(())
    }

    /// Turn a queued commit into a record and append it.
    fn append_pending(&self, inner: &mut Inner, p: Pending) -> Result<()> {
        let (rec, _) = Self::prepare_pending(p, &Unlimited, None).map_err(|(_, e)| e)?;
        self.append(inner, rec)
    }

    /// The record of a queued commit, with the charge of what it and its encoded form
    /// take. An error gives the commit back.
    #[allow(clippy::result_large_err)]
    fn prepare_pending<'a, C: Control>(
        p: Pending,
        control: &C,
        budget: Option<&'a MemoryBudget>,
    ) -> std::result::Result<(Record, Option<BudgetGuard<'a>>), (Pending, Error)> {
        let guard = std::cell::RefCell::new(budget.map(MemoryBudget::guard));
        let admit = |bytes: u64| match guard.borrow_mut().as_mut() {
            Some(guard) => guard.grow(bytes),
            None => Ok(()),
        };
        let sort = |v: &mut Vec<(bool, QuadKey)>| {
            if C::CHECKS {
                super::diff::sort_checked_with(v, || control.check(0))
            } else {
                v.sort_unstable();
                Ok(())
            }
        };
        let Pending { commit, body } = p;
        let rec = match body {
            PendingBody::Log {
                generation,
                changes,
            } => {
                let net = Self::net_changes(&generation, &changes, control, &admit, budget)
                    .and_then(|mut net| sort(&mut net).map(|()| net));
                match net {
                    Ok(net) => Record::Changes(Arc::new(commit), net),
                    Err(e) => {
                        let body = PendingBody::Log {
                            generation,
                            changes,
                        };
                        return Err((Pending { commit, body }, e));
                    }
                }
            }
            PendingBody::Keys(keys) => {
                // the encoded record holds each distinct term once more
                let bytes = |keys: &[(QuadKey, bool)]| -> u64 {
                    keys.iter()
                        .map(|(k, _)| k.iter().map(|t| t.len() as u64).sum::<u64>() + 32)
                        .sum()
                };
                if budget.is_some()
                    && let Err(e) = admit(bytes(&keys))
                {
                    let body = PendingBody::Keys(keys);
                    return Err((Pending { commit, body }, e));
                }
                let mut net: Vec<_> = keys.into_iter().map(|(k, add)| (add, k)).collect();
                if let Err(e) = sort(&mut net) {
                    let keys = net.into_iter().map(|(add, k)| (k, add)).collect();
                    let body = PendingBody::Keys(keys);
                    return Err((Pending { commit, body }, e));
                }
                Record::Changes(Arc::new(commit), net)
            }
            PendingBody::Summary => Record::Summary(Arc::new(commit)),
            PendingBody::Gap { from } => Record::Gap {
                from,
                through: commit.seq,
            },
        };
        Ok((rec, guard.into_inner()))
    }

    /// The net changes of a write-ahead log commit, as keys in no order. With a budget,
    /// `admit` is told what each step takes before it is taken.
    fn net_changes<C: Control>(
        generation: &Generation,
        changes: &[(u8, [Id; 4])],
        control: &C,
        admit: &dyn Fn(u64) -> Result<()>,
        budget: Option<&MemoryBudget>,
    ) -> Result<Vec<(bool, QuadKey)>> {
        let step = |i: usize| {
            if C::CHECKS && i.is_multiple_of(CHECK_STRIDE) {
                control.check(0)
            } else {
                Ok(())
            }
        };
        if budget.is_some() {
            // a table that grows holds the old one beside it
            admit(table_bytes(changes.len(), size_of::<([Id; 4], bool)>()).saturating_mul(2))?;
        }
        // a quad changed twice in one transaction cancels out
        let mut net: FxHashMap<[Id; 4], bool> = FxHashMap::default();
        for (i, (op, q)) in changes.iter().enumerate() {
            step(i)?;
            match net.entry(*q) {
                std::collections::hash_map::Entry::Occupied(e) => {
                    e.remove();
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(*op == WAL_INSERT);
                }
            }
        }
        let mut keys = if budget.is_some() {
            // the list, and the flags and term references of the encoded record
            admit(net.len() as u64 * (size_of::<(bool, QuadKey)>() as u64 + 32))?;
            Keys::with_admission(generation, Some(admit))
        } else {
            Keys::new(generation)
        };
        let mut out = Vec::with_capacity(net.len());
        for (i, (q, add)) in net.into_iter().enumerate() {
            step(i)?;
            out.push((add, keys.quad(&q)?));
        }
        Ok(out)
    }

    fn append(&self, inner: &mut Inner, rec: Record) -> Result<()> {
        let Some(quota) = &self.quota else {
            return self.append_record(inner, rec);
        };
        let open = |inner: &Inner| {
            inner
                .file
                .as_ref()
                .and_then(|_| inner.segs.last().map(|s| (s.first, inner.alloc)))
        };
        let before = open(inner);
        let last = inner.last;
        let measures = quota.measures();
        let result = self.append_record(inner, rec);
        let after = open(inner);
        if last != inner.last || result.is_err() {
            let growth = match (before, after) {
                (Some((first, alloc)), Some((next, new_alloc)))
                    if first == next && result.is_ok() =>
                {
                    Some((new_alloc - alloc, measures))
                }
                _ => None,
            };
            let padding = after.map_or(0, |(_, alloc)| alloc.saturating_sub(inner.written_end));
            quota.account_changes(self.dataset_id(), padding, growth);
        }
        result
    }

    fn append_record(&self, inner: &mut Inner, rec: Record) -> Result<()> {
        // records follow each other: a hole becomes a gap, a repeat is skipped
        if let Some(last) = inner.last {
            if rec.last() <= last {
                return Ok(());
            }
            if rec.first() > last + 1 {
                self.append_record(
                    inner,
                    Record::Gap {
                        from: last + 1,
                        through: rec.first() - 1,
                    },
                )?;
            }
        }
        let rec = match rec {
            // part of a gap may already be recorded
            Record::Gap { from, through } if inner.last.is_some_and(|l| from <= l) => Record::Gap {
                from: inner.last.unwrap() + 1,
                through,
            },
            r => r,
        };
        let bytes = try_encode(&rec)?;
        if inner.segs.last().is_none_or(|s| s.sealed) {
            self.start_segment(inner, rec.first())?;
        }
        let seg = inner.segs.last_mut().expect("started above");
        let offset = seg.bytes;
        match &inner.file {
            Some(f) => {
                // records overwrite zeros written ahead of them, so that a sync of
                // the file needs no journal commit (as the write-ahead log does)
                let end = offset + bytes.len() as u64;
                inner.written_end = inner.written_end.max(end);
                super::wal::write_commit(f, offset, &mut inner.alloc, &bytes, PREALLOC)?;
                inner.dirty = true;
            }
            None => seg.mem.extend_from_slice(&bytes),
        }
        seg.bytes += bytes.len() as u64;
        seg.last = rec.last();
        if let Some(ts) = rec.timestamp() {
            seg.last_ts = seg.last_ts.max(ts);
        }
        Arc::make_mut(seg.index.get_or_insert_with(Default::default)).note(&rec, offset);
        inner.last = Some(rec.last());
        if seg.bytes >= self.limits.segment_bytes {
            self.seal(inner)?;
            self.enforce_locked(inner, None)?;
        }
        Ok(())
    }

    fn start_segment(&self, inner: &mut Inner, first: u64) -> Result<()> {
        let header = seg_header(self.dataset_id());
        let mut seg = Segment {
            first,
            last: first.saturating_sub(1),
            last_ts: i64::MIN,
            bytes: SEG_HEADER as u64,
            path: None,
            mem: Vec::new(),
            sealed: false,
            index: Some(Arc::new(SegIndex::default())),
        };
        match &self.dir {
            Some(dir) => {
                // The store directory must still exist. A queued record from a
                // deleted branch must not recreate it after the branch is unlinked.
                match std::fs::create_dir(dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
                let path = dir.join(seg_name(first));
                let mut f = OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(&path)?;
                f.write_all(&header)?;
                f.sync_all()?;
                sync_dir(dir)?;
                if let Some(root) = &self.root {
                    sync_dir(root)?;
                }
                seg.path = Some(path);
                inner.alloc = SEG_HEADER as u64;
                inner.written_end = inner.alloc;
                inner.file = Some(f);
            }
            None => seg.mem.extend_from_slice(&header),
        }
        inner.segs.push(seg);
        Ok(())
    }

    /// Seal the open segment: its index is written next to it, and both are durable.
    fn seal(&self, inner: &mut Inner) -> Result<()> {
        let Some(seg) = inner.segs.last_mut().filter(|s| !s.sealed) else {
            return Ok(());
        };
        let mut ix = seg
            .index
            .take()
            .map(|a| Arc::try_unwrap(a).unwrap_or_else(|a| (*a).clone()))
            .unwrap_or_default();
        ix.seal();
        if let (Some(f), Some(idx)) = (&inner.file, seg.idx_path()) {
            // a sealed segment ends with its last record
            self.withdraw_padding();
            f.set_len(seg.bytes)?;
            inner.alloc = seg.bytes;
            f.sync_data()?;
            write_synced_atomic(&idx, &ix.encode(self.dataset_id(), seg.first, seg.last))?;
            if let Some(dir) = &self.dir {
                sync_dir(dir)?;
            }
        }
        seg.sealed = true;
        let ix = Arc::new(ix);
        if seg.path.is_some() {
            // the sealed index is read from its file from now on (and cached)
            inner.cache.push_front((seg.first, ix));
            inner.cache.truncate(INDEX_CACHE);
        } else {
            seg.index = Some(ix);
        }
        inner.file = None;
        inner.dirty = false;
        Ok(())
    }

    /// The index of segment `i`.
    fn index(&self, inner: &mut Inner, i: usize) -> Result<Arc<SegIndex>> {
        Ok(self.index_with(inner, i, &Unlimited, None)?.0)
    }

    fn index_with<'a, C: Control>(
        &self,
        inner: &mut Inner,
        i: usize,
        control: &C,
        budget: Option<&'a MemoryBudget>,
    ) -> Result<(Arc<SegIndex>, Option<BudgetGuard<'a>>)> {
        if let Some(ix) = &inner.segs[i].index {
            return Ok((ix.clone(), None));
        }
        let first = inner.segs[i].first;
        if let Some(p) = inner.cache.iter().position(|c| c.0 == first) {
            let c = inner.cache.remove(p).expect("found");
            let ix = c.1.clone();
            inner.cache.push_front(c);
            return Ok((ix, None));
        }
        let path = inner.segs[i]
            .idx_path()
            .expect("a sealed persistent segment");
        let (b, raw_guard) = Self::read_index_with(&path, control, budget)?;
        let (_, _, ix, decoded_guard) =
            SegIndex::decode_with(&b, self.dataset_id(), control, budget)?
                .ok_or_else(|| Error::Corrupt(format!("{}: damaged index", path.display())))?;
        drop(b);
        drop(raw_guard);
        let ix = Arc::new(ix);
        if budget.is_none_or(|b| b.shares_indexes) {
            inner.cache.push_front((first, ix.clone()));
            inner.cache.truncate(INDEX_CACHE);
        }
        Ok((ix, decoded_guard))
    }

    /// Read the entire sidecar under `control`. Under [`Unlimited`], reads in one pass;
    /// under a checked control, polls before each read chunk and every interrupted retry.
    fn read_index_with<'a, C: Control>(
        path: &Path,
        control: &C,
        budget: Option<&'a MemoryBudget>,
    ) -> Result<(Vec<u8>, Option<BudgetGuard<'a>>)> {
        if !C::CHECKS {
            #[cfg(test)]
            open_tests::observe(open_tests::Event::IndexReadAttempt);
            let bytes = std::fs::read(path)?;
            #[cfg(test)]
            open_tests::observe(open_tests::Event::IndexReadChunk);
            #[cfg(feature = "failpoints")]
            observe_changelog_read(ChangeLogReadEvent::IndexReadChunk);
            let guard = match budget {
                Some(budget) => Some(budget.reserve(bytes.capacity() as u64)?),
                None => None,
            };
            return Ok((bytes, guard));
        }
        control.check(0)?;
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let mut bytes = Vec::new();
        let mut guard = match budget {
            Some(budget) => {
                let cap = usize::try_from(file_len).map_err(|_| {
                    memory_budget(budget.limit(), budget.used().saturating_add(file_len))
                })?;
                let mut guard = budget.reserve(file_len)?;
                if cap > 0 {
                    bytes.try_reserve_exact(cap).map_err(|error| {
                        std::io::Error::new(std::io::ErrorKind::OutOfMemory, error)
                    })?;
                    guard.resize(bytes.capacity() as u64)?;
                }
                Some(guard)
            }
            None => None,
        };
        let mut chunk = [0; 64 << 10];
        loop {
            control.check(0)?;
            #[cfg(test)]
            open_tests::observe(open_tests::Event::IndexReadAttempt);
            match file.read(&mut chunk) {
                Ok(0) => return Ok((bytes, guard)),
                Ok(n) => {
                    if bytes.capacity() - bytes.len() < n {
                        let next_len = (bytes.len() as u64).saturating_add(n as u64);
                        if let Some(guard) = guard.as_mut() {
                            let old_cap = bytes.capacity() as u64;
                            // Growing reallocates while holding both old and new buffers.
                            guard.resize(old_cap.saturating_add(next_len))?;
                            bytes.try_reserve_exact(n).map_err(|error| {
                                std::io::Error::new(std::io::ErrorKind::OutOfMemory, error)
                            })?;
                            guard.resize(bytes.capacity() as u64)?;
                        } else {
                            bytes.try_reserve(n).map_err(|error| {
                                std::io::Error::new(std::io::ErrorKind::OutOfMemory, error)
                            })?;
                        }
                    }
                    bytes.extend_from_slice(&chunk[..n]);
                    #[cfg(test)]
                    open_tests::observe(open_tests::Event::IndexReadChunk);
                    #[cfg(feature = "failpoints")]
                    observe_changelog_read(ChangeLogReadEvent::IndexReadChunk);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Read the record of segment `i` at `offset`.
    fn read(&self, inner: &Inner, i: usize, offset: u64) -> Result<Record> {
        let mut no_admit = |_| Ok(());
        self.read_with(inner, i, offset, &mut no_admit, &Unlimited)
    }

    /// Read the record of segment `i` at `offset` under `control`. Under [`Unlimited`],
    /// reads and decodes directly; under a checked control, admits each allocation before
    /// it is made (item 829) and polls `control` across reads, CRC chunks, admissions,
    /// footprint scanning and decoding.
    fn read_with<C: Control>(
        &self,
        inner: &Inner,
        i: usize,
        offset: u64,
        admit: &mut Admit<'_>,
        control: &C,
    ) -> Result<Record> {
        control.check(0)?;
        let seg = &inner.segs[i];
        let damaged = || {
            Error::Corrupt(format!(
                "change log segment {}: damaged record at byte {offset}",
                seg.first
            ))
        };
        let decode_body =
            |body: &[u8], frame_bytes: u64, admit: &mut Admit<'_>| -> Result<(Record, u64)> {
                let held = if C::CHECKS {
                    let f = footprint_with(body, control)?.ok_or_else(damaged)?;
                    let held = f.meta + f.terms + f.changes;
                    control.check(0)?;
                    admit(frame_bytes + held)?;
                    control.check(0)?;
                    held
                } else {
                    0
                };
                #[cfg(feature = "failpoints")]
                observe_changelog_read(ChangeLogReadEvent::RecordDecode);
                let r = decode_record_with(body, control, OwnedRecordSink::default())?
                    .ok_or_else(damaged)?;
                Ok((r, held))
            };
        if seg.path.is_none() {
            let (body, _) = frame_with(&seg.mem, offset as usize, control)?.ok_or_else(damaged)?;
            if !C::CHECKS {
                #[cfg(feature = "failpoints")]
                observe_changelog_read(ChangeLogReadEvent::RecordReadChunk);
            }
            return Ok(decode_body(body, 0, admit)?.0);
        }
        let path = seg.path.as_ref().expect("checked");
        let f = File::open(path)?;
        let body =
            read_file_frame_with::<false, _>(&f, offset, None, true, true, control, &mut |b| {
                admit(b)
            })?
            .ok_or_else(damaged)?;
        let frame_bytes = if C::CHECKS {
            8 + body.capacity() as u64
        } else {
            0
        };
        let (r, held) = decode_body(&body, frame_bytes, admit)?;
        drop(body);
        if C::CHECKS {
            admit(held)?;
            control.check(0)?;
        }
        Ok(r)
    }

    /// Drop sealed segments that retention no longer keeps. `now_ms` applies the age
    /// limit (none without it).
    pub(crate) fn enforce(&self, now_ms: Option<i64>) -> Result<usize> {
        self.require_writable()?;
        let mut inner = self.inner.lock();
        self.enforce_locked(&mut inner, now_ms)
    }

    fn enforce_locked(&self, inner: &mut Inner, now_ms: Option<i64>) -> Result<usize> {
        let s = *self.settings.lock();
        let max = s.max_bytes.unwrap_or(self.limits.default_max_bytes);
        let head = inner.last.unwrap_or(0);
        let mut total: u64 = inner.segs.iter().map(|s| s.bytes).sum();
        let replay_floor = self
            .replay_floor
            .load()
            .as_deref()
            .map_or(u64::MAX, |a| a.load(Ordering::Acquire));
        let mut dropped = 0;
        // a history reader's pin keeps its commits, past the size limit too
        let pinned = self.pins.lock().first_key_value().map(|(c, _)| *c);
        while inner.segs.len() > 1 && inner.segs[0].sealed {
            let seg = &inner.segs[0];
            // A live replay fence or active history reader pin protects every segment
            // from its floor upward until released, advanced, or expired.
            if pinned.is_some_and(|c| seg.last >= c)
                || (replay_floor != u64::MAX && seg.last >= replay_floor)
            {
                break;
            }
            // a segment some limit keeps stays, unless the size limit needs the room
            let kept_by_count = s
                .keep_commits
                .is_some_and(|n| seg.last.saturating_add(n) > head);
            let kept_by_age = match (s.keep_age_ms, now_ms) {
                (Some(age), Some(now)) => {
                    seg.last_ts >= now.saturating_sub(age.min(i64::MAX as u64) as i64)
                }
                (Some(_), None) => true,
                _ => false,
            };
            let over = max > 0 && total > max;
            let windowed = s.keep_commits.is_some() || s.keep_age_ms.is_some();
            let drop = over || (windowed && !kept_by_count && !kept_by_age);
            if !drop {
                break;
            }
            let seg = inner.segs.remove(0);
            self.drops.fetch_add(1, Ordering::Release);
            total -= seg.bytes;
            inner.cache.retain(|c| c.0 != seg.first);
            if let Some(p) = &seg.path {
                // the log first: an index without its log is removed at the next open
                std::fs::remove_file(p)?;
                let _ = std::fs::remove_file(p.with_extension("idx"));
            }
            dropped += 1;
        }
        if dropped > 0 {
            if let Some(quota) = &self.quota {
                quota.invalidate();
            }
            if let Some(dir) = &self.dir {
                sync_dir(dir)?;
            }
        }
        Ok(dropped)
    }

    pub(super) fn remove_all(&self) -> Result<()> {
        self.require_writable()?;
        self.pending.lock().clear();
        let mut inner = self.inner.lock();
        self.withdraw_padding();
        *inner = Inner::empty();
        self.drops.fetch_add(1, Ordering::Release);
        self.resets.fetch_add(1, Ordering::Release);
        if let Some(dir) = &self.dir {
            let removed = std::fs::remove_dir_all(dir);
            if let Some(quota) = &self.quota {
                quota.invalidate();
            }
            match removed {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            if let Some(root) = &self.root {
                sync_dir(root)?;
            }
        }
        Ok(())
    }

    pub fn settings(&self) -> ChangeLogSettings {
        *self.settings.lock()
    }

    /// Change the settings: turning the log off removes it, and turning it on starts it
    /// at the next commit (`head` is the current one).
    pub(crate) fn set_settings(&self, s: ChangeLogSettings, head: u64) -> Result<()> {
        self.require_writable()?;
        let on = s.enabled.unwrap_or(self.limits.default_on);
        // Turning the log off waits for no reader: it is refused while a history
        // reader pins the log, before the settings are written. The pins stay locked
        // until the log is off, so a reader pinning later sees it off.
        let pins = (!on).then(|| self.pins.lock());
        if pins.as_ref().is_some_and(|p| !p.is_empty()) {
            return Err(Error::Conflict(
                "the change log cannot be turned off while a history query reads it".into(),
            ));
        }
        if let Some(root) = &self.root {
            write_settings(root, &s)?;
        }
        let was = self.enabled.swap(on, Ordering::AcqRel);
        *self.settings.lock() = s;
        drop(pins);
        if was && !on {
            self.remove_all()?;
        } else if !was && on {
            // the commits up to now were not recorded
            let mut inner = self.inner.lock();
            if head > 0 {
                self.append(
                    &mut inner,
                    Record::Gap {
                        from: 1,
                        through: head,
                    },
                )?;
            }
        }
        if on {
            self.enforce(None)?;
        }
        Ok(())
    }

    pub fn status(&self) -> ChangeLogStatus {
        if let Some(reader) = &self.readonly {
            let settings = *self.settings.lock();
            let (first, last, error) = match reader.coverage() {
                Ok((first, last)) => (first, last, None),
                Err(error) => (None, None, Some(error.to_string())),
            };
            return ChangeLogStatus {
                enabled: self.is_enabled(),
                first,
                last,
                segments: reader.segments.len(),
                bytes: self.bytes(),
                pending: 0,
                settings,
                max_bytes: settings.max_bytes.unwrap_or(self.limits.default_max_bytes),
                error,
            };
        }
        let pending = self.pending.lock().len();
        let inner = self.inner.lock();
        let s = *self.settings.lock();
        ChangeLogStatus {
            enabled: self.is_enabled(),
            first: inner.segs.first().map(|s| s.first),
            last: inner.last,
            segments: inner.segs.len(),
            bytes: inner.segs.iter().map(|s| s.bytes).sum(),
            pending,
            settings: s,
            max_bytes: s.max_bytes.unwrap_or(self.limits.default_max_bytes),
            error: inner.failed.clone(),
        }
    }

    /// The newest recorded commit at or before `ms`, with cooperative checks.
    pub(crate) fn commit_at_time_checked(
        &self,
        ms: i64,
        check: &mut dyn FnMut() -> Result<()>,
        budget: Option<&MemoryBudget>,
    ) -> Result<Option<u64>> {
        if let Some(reader) = &self.readonly {
            return reader.commit_at_time(ms, budget, check);
        }
        check()?;
        let mut inner = FnMutControl::new(check).lock(&self.inner)?;
        let mut best = None;
        for i in 0..inner.segs.len() {
            check()?;
            #[cfg(test)]
            open_tests::observe(open_tests::Event::TimestampIndex);
            // Keep the decoded index guard bound before `ix` so `ix` always drops before
            // its budget charge is released on every exit path.
            let (_ix_guard, ix) = {
                let control = FnMutControl::new(check);
                let (ix, guard) = self.index_with(&mut inner, i, &control, budget)?;
                (guard, ix)
            };
            let n = ix.recs.partition_point(|r| r.ts <= ms);
            // a gap tells no time of its own
            for (idx, r) in ix.recs[..n].iter().rev().enumerate() {
                if idx != 0 && idx.is_multiple_of(CHECK_STRIDE) {
                    check()?;
                }
                #[cfg(test)]
                open_tests::observe(open_tests::Event::TimestampRecord);
                if !matches!(r.hole, Some((_, UnrecordedReason::Gap))) {
                    best = Some(r.seq);
                    break;
                }
            }
            #[cfg(test)]
            open_tests::observe(open_tests::Event::TimestampIndexed);
            let done = n < ix.recs.len();
            drop(ix);
            drop(_ix_guard);
            if done {
                break;
            }
        }
        check()?;
        Ok(best)
    }

    /// Read the changes of commits `from` through `to` that match `filter`, in commit
    /// order (newest first with `descending`), calling `visit` for each until it
    /// returns `false`. Returns the commits in the range whose changes are not
    /// recorded, and without `holes_after_stop` only those found before the scan stops.
    /// With `paged`, each record is read by [`ChangeLog::read_with`] and released
    /// (an admission of 0) once its changes are visited, and the scan stops where the
    /// page is full, before the index of a segment is loaded and before a record is
    /// read; a read-only log is not read so.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scan(
        &self,
        from: u64,
        to: u64,
        filter: &LogFilter,
        descending: bool,
        holes_after_stop: bool,
        no_wait: bool,
        budget: Option<&MemoryBudget>,
        check: &mut dyn FnMut() -> Result<()>,
        paged: Option<&mut PageHooks<'_, '_>>,
        visit: &mut Visit<'_>,
    ) -> Result<Vec<Unrecorded>> {
        self.scan_with_control(
            from,
            to,
            filter,
            descending,
            holes_after_stop,
            no_wait,
            None,
            budget,
            check,
            paged,
            visit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scan_with_control(
        &self,
        from: u64,
        to: u64,
        filter: &LogFilter,
        descending: bool,
        holes_after_stop: bool,
        no_wait: bool,
        lock_control: Option<&crate::guard::WriteOptions>,
        budget: Option<&MemoryBudget>,
        check: &mut dyn FnMut() -> Result<()>,
        mut paged: Option<&mut PageHooks<'_, '_>>,
        visit: &mut Visit<'_>,
    ) -> Result<Vec<Unrecorded>> {
        if let Some(reader) = &self.readonly {
            return reader.scan(from, to, filter, descending, budget, check, visit);
        }
        let checked = no_wait || lock_control.is_some() || paged.is_some() || budget.is_some();
        if let Some(wo) = lock_control {
            wo.check()?;
        }
        if checked {
            check()?;
        }
        let mut inner = if no_wait {
            self.inner.try_lock().ok_or(Error::WriterBusy)?
        } else if let Some(wo) = lock_control {
            crate::budgeted::Control::lock(wo, &self.inner)?
        } else if budget.is_some() {
            FnMutControl::new(check).lock(&self.inner)?
        } else {
            self.inner.lock()
        };
        if checked {
            check()?;
        }
        let mut holes = HoleCollector::new(budget, descending);
        if from > to {
            if checked {
                check()?;
            }
            return Ok(Vec::new());
        }
        let Some(newest) = inner.last else {
            holes.push(Unrecorded {
                from,
                to,
                reason: UnrecordedReason::BeforeLog,
            })?;
            return holes.finish(checked, check);
        };
        let oldest = inner
            .segs
            .first()
            .map_or_else(|| newest.saturating_add(1), |s| s.first);
        if !descending && from < oldest {
            holes.push(Unrecorded {
                from,
                to: to.min(oldest - 1),
                reason: UnrecordedReason::BeforeLog,
            })?;
        }
        if descending && to > newest {
            holes.push(Unrecorded {
                from: from.max(newest + 1),
                to,
                reason: UnrecordedReason::Gap,
            })?;
        }
        let hashes = filter.hashes();
        let n = inner.segs.len();
        let mut stop = false;
        'segs: for step in 0..n {
            let i = if descending { n - 1 - step } else { step };
            if checked {
                check()?;
            }
            let (sf, sl) = (inner.segs[i].first, inner.segs[i].last);
            // holes between segments (damage) are reported as gaps even when the queried
            // range lies entirely inside the intersegment gap
            if !descending
                && i > 0
                && let Some(gap) = segment_gap(inner.segs[i - 1].last, sf, from, to)
            {
                holes.push(gap)?;
            }
            if sl < from || sf > to {
                if descending
                    && i > 0
                    && let Some(gap) = segment_gap(inner.segs[i - 1].last, sf, from, to)
                {
                    holes.push(gap)?;
                }
                continue;
            }
            // a full page stops before it loads the next segment's index; a commit is
            // one record, so the segment holds no part of the commit read last
            if !stop
                && let Some(p) = paged.as_deref_mut()
                && (p.full)(if descending { sl.min(to) } else { sf.max(from) })
            {
                stop = true;
            }
            if stop && !holes_after_stop {
                break;
            }
            // Keep the decoded index guard bound before `ix` so `ix` always drops before
            // its budget charge is released on every exit path.
            let (_ix_guard, ix) = if checked {
                let control = FnMutControl::new(check);
                let (ix, guard) = self.index_with(&mut inner, i, &control, budget)?;
                (guard, ix)
            } else {
                (None, self.index(&mut inner, i)?)
            };
            let lo = ix.recs.partition_point(|r| r.seq < from);
            let hi = ix.recs.partition_point(|r| r.seq <= to);
            // A gap can begin in the requested window but end after it. That
            // first overhanging record has no candidate changes, yet its unknown
            // range still intersects the query and must not look complete.
            let hole_hi = hi
                + usize::from(
                    ix.recs
                        .get(hi)
                        .is_some_and(|record| record.hole.is_some_and(|(first, _)| first <= to)),
                );
            if descending {
                for (idx, r) in ix.recs[lo..hole_hi].iter().rev().enumerate() {
                    if checked && idx != 0 && idx.is_multiple_of(CHECK_STRIDE) {
                        check()?;
                    }
                    if let Some((f, reason)) = r.hole {
                        holes.push(Unrecorded {
                            from: f.max(from),
                            to: r.seq.min(to),
                            reason,
                        })?;
                    }
                }
                if i > 0
                    && let Some(gap) = segment_gap(inner.segs[i - 1].last, sf, from, to)
                {
                    holes.push(gap)?;
                }
            } else {
                for (idx, r) in ix.recs[lo..hole_hi].iter().enumerate() {
                    if checked && idx != 0 && idx.is_multiple_of(CHECK_STRIDE) {
                        check()?;
                    }
                    if let Some((f, reason)) = r.hole {
                        holes.push(Unrecorded {
                            from: f.max(from),
                            to: r.seq.min(to),
                            reason,
                        })?;
                    }
                }
            }
            if stop {
                continue;
            }
            // Stream candidate ordinals without copying posting lists: short-circuit
            // immediately if any constrained role has zero postings in lo..hi, and
            // drive traversal from the smallest constrained role.
            let mut cand_guard = budget.map(MemoryBudget::guard);
            let mut cand_fixed_bytes = 0u64;
            let (mut cands, other_roles) = match &hashes {
                None => (
                    CandidateStream::Range {
                        lo: lo as u32,
                        hi: hi as u32,
                        descending,
                    },
                    Vec::new(),
                ),
                Some(roles) => {
                    let mut role_runs: Vec<Vec<PostingRun<'_>>> = Vec::new();
                    if let Some(guard) = cand_guard.as_mut() {
                        let outer = (roles.len() as u64)
                            .saturating_mul(std::mem::size_of::<Vec<PostingRun<'_>>>() as u64);
                        guard.resize(outer)?;
                    }
                    role_runs.try_reserve_exact(roles.len()).map_err(|_| {
                        Error::HistoryUnsupported(
                            "history candidate role allocation was refused".into(),
                        )
                    })?;
                    if let Some(guard) = cand_guard.as_mut() {
                        cand_fixed_bytes = (role_runs.capacity() as u64)
                            .saturating_mul(std::mem::size_of::<Vec<PostingRun<'_>>>() as u64);
                        guard.resize(cand_fixed_bytes)?;
                    }
                    let mut drive_idx = 0usize;
                    let mut drive_count = usize::MAX;
                    let mut empty_role = false;
                    for (role_i, hs) in roles.iter().enumerate() {
                        if checked {
                            check()?;
                        }
                        let mut runs: Vec<PostingRun<'_>> = Vec::new();
                        let mut count = 0usize;
                        for (h_i, &h) in hs.iter().enumerate() {
                            if checked && h_i != 0 && h_i.is_multiple_of(CHECK_STRIDE) {
                                check()?;
                            }
                            for run in ix.runs_in_range(h, lo as u32, hi as u32) {
                                if !run.is_empty() {
                                    count = count.saturating_add(run.len());
                                    if runs.len() == runs.capacity() {
                                        let size = std::mem::size_of::<PostingRun<'_>>() as u64;
                                        let old = (runs.capacity() as u64).saturating_mul(size);
                                        let more = runs.capacity().max(4);
                                        let new = (runs.capacity().saturating_add(more) as u64)
                                            .saturating_mul(size);
                                        if let Some(guard) = cand_guard.as_mut() {
                                            guard.resize(
                                                cand_fixed_bytes
                                                    .saturating_add(old)
                                                    .saturating_add(new),
                                            )?;
                                        }
                                        runs.try_reserve_exact(more).map_err(|_| {
                                            Error::HistoryUnsupported(
                                                "history candidate cursor allocation was refused"
                                                    .into(),
                                            )
                                        })?;
                                        if let Some(guard) = cand_guard.as_mut() {
                                            let actual =
                                                (runs.capacity() as u64).saturating_mul(size);
                                            guard
                                                .resize(cand_fixed_bytes.saturating_add(actual))?;
                                        }
                                    }
                                    runs.push(run);
                                }
                            }
                        }
                        if count == 0 {
                            empty_role = true;
                            break;
                        }
                        cand_fixed_bytes = cand_fixed_bytes.saturating_add(
                            (runs.capacity() as u64)
                                .saturating_mul(std::mem::size_of::<PostingRun<'_>>() as u64),
                        );
                        if count < drive_count {
                            drive_count = count;
                            drive_idx = role_i;
                        }
                        role_runs.push(runs);
                    }
                    if empty_role {
                        continue 'segs;
                    }
                    let mut drive_runs = role_runs.swap_remove(drive_idx);
                    let stream = if drive_runs.len() == 1 {
                        CandidateStream::Single {
                            run: drive_runs[0],
                            descending,
                        }
                    } else {
                        let mut entries: Vec<(u32, usize)> = Vec::new();
                        let entry_size = std::mem::size_of::<(u32, usize)>() as u64;
                        if let Some(guard) = cand_guard.as_mut() {
                            let need = (drive_runs.len() as u64).saturating_mul(entry_size);
                            guard.resize(cand_fixed_bytes.saturating_add(need))?;
                        }
                        entries.try_reserve_exact(drive_runs.len()).map_err(|_| {
                            Error::HistoryUnsupported(
                                "history candidate heap allocation was refused".into(),
                            )
                        })?;
                        if let Some(guard) = cand_guard.as_mut() {
                            let actual = (entries.capacity() as u64).saturating_mul(entry_size);
                            guard.resize(cand_fixed_bytes.saturating_add(actual))?;
                        }
                        for (idx, run) in drive_runs.iter_mut().enumerate() {
                            if checked && idx != 0 && idx.is_multiple_of(CHECK_STRIDE) {
                                check()?;
                            }
                            if let Some(ord) = run.pop(descending) {
                                let key = if descending { ord } else { u32::MAX - ord };
                                entries.push((key, idx));
                            }
                        }
                        CandidateStream::Merge {
                            runs: drive_runs,
                            heap: std::collections::BinaryHeap::from(entries),
                            descending,
                            last: None,
                        }
                    };
                    (stream, role_runs)
                }
            };
            let mut cand_steps = 0usize;
            while let Some(o) = cands.next_ord(checked, check)? {
                if checked && cand_steps.is_multiple_of(CHECK_STRIDE) {
                    #[cfg(test)]
                    open_tests::observe(open_tests::Event::CandidateCheck);
                    #[cfg(feature = "failpoints")]
                    observe_changelog_read(ChangeLogReadEvent::CandidateCheck);
                    check()?;
                }
                cand_steps += 1;
                if !other_roles.is_empty() {
                    let mut matched = true;
                    for other in &other_roles {
                        let mut hit = false;
                        for (r_idx, run) in other.iter().enumerate() {
                            if checked && r_idx != 0 && r_idx.is_multiple_of(CHECK_STRIDE) {
                                check()?;
                            }
                            if run.contains(o) {
                                hit = true;
                                break;
                            }
                        }
                        if !hit {
                            matched = false;
                            break;
                        }
                    }
                    if !matched {
                        continue;
                    }
                }
                check()?;
                let e = ix.recs[o as usize];
                if e.hole.is_some() {
                    continue;
                }
                if let Some(p) = paged.as_deref_mut()
                    && (p.full)(e.seq)
                {
                    stop = true;
                    break;
                }
                let mut record_guard = budget.map(MemoryBudget::guard);
                let record = match paged.as_deref_mut() {
                    Some(p) => {
                        let control = FnMutControl::new(check);
                        self.read_with(&inner, i, e.offset, p.admit, &control)?
                    }
                    None if checked => {
                        let control = FnMutControl::new(check);
                        let mut admit = |bytes: u64| {
                            if let Some(guard) = record_guard.as_mut() {
                                guard.resize(bytes)
                            } else {
                                Ok(())
                            }
                        };
                        self.read_with(&inner, i, e.offset, &mut admit, &control)?
                    }
                    None => self.read(&inner, i, e.offset)?,
                };
                if let Record::Changes(c, changes) = &record {
                    #[cfg(test)]
                    let is_paged = paged.is_some();
                    for (idx, (add, k)) in changes.iter().enumerate() {
                        if checked && idx.is_multiple_of(CHECK_STRIDE) {
                            check()?;
                        }
                        #[cfg(test)]
                        if is_paged {
                            settings_format_tests::observe_paged_filter();
                        }
                        if filter.matches(k) && !visit(c, *add, k)? {
                            stop = true;
                            break;
                        }
                    }
                }
                drop(record);
                drop(record_guard);
                if let Some(p) = paged.as_deref_mut() {
                    (p.admit)(0)?;
                    check()?;
                }
                if stop {
                    if descending {
                        break 'segs;
                    }
                    break;
                }
            }
            drop(cands);
            drop(other_roles);
            drop(cand_guard);
            drop(ix);
            drop(_ix_guard);
            if stop && !holes_after_stop {
                break;
            }
        }
        if !descending && to > newest {
            holes.push(Unrecorded {
                from: from.max(newest + 1),
                to,
                reason: UnrecordedReason::Gap,
            })?;
        }
        if descending && from < oldest {
            holes.push(Unrecorded {
                from,
                to: to.min(oldest - 1),
                reason: UnrecordedReason::BeforeLog,
            })?;
        }
        holes.finish(checked, check)
    }

    /// Return all unrecorded commit ranges (`BeforeLog`, `Gap`, `Bulk` summaries) inside
    /// `from..=to`, inspecting only segment headers and indexes without decoding quad
    /// bodies.
    pub(crate) fn unrecorded_in(&self, from: u64, to: u64) -> Result<Vec<Unrecorded>> {
        self.unrecorded_in_checked(from, to, &mut || Ok(()))
    }

    /// Like [`Self::unrecorded_in`], polling `check` while it waits for the log lock,
    /// before loading each overlapping segment index, and periodically within the scan.
    pub(crate) fn unrecorded_in_checked(
        &self,
        from: u64,
        to: u64,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Vec<Unrecorded>> {
        self.unrecorded_in_with(from, to, &FnMutControl::new(check), None)
    }

    /// [`Self::unrecorded_in_checked`] under any control, with the indexes and the ranges
    /// charged to `budget`.
    pub(crate) fn unrecorded_in_with<C: Control>(
        &self,
        from: u64,
        to: u64,
        control: &C,
        budget: Option<&MemoryBudget>,
    ) -> Result<Vec<Unrecorded>> {
        control.check(0)?;
        if let Some(reader) = &self.readonly {
            return reader.scan(
                from,
                to,
                &LogFilter::default(),
                false,
                budget,
                &mut || control.check(0),
                &mut |_, _, _| Ok(false),
            );
        }
        if from > to {
            return Ok(Vec::new());
        }
        let mut inner = control.lock(&self.inner)?;
        let mut holes = HoleCollector::new(budget, false);
        let Some(newest) = inner.last else {
            holes.push(Unrecorded {
                from,
                to,
                reason: UnrecordedReason::BeforeLog,
            })?;
            return holes.finish_with(control);
        };
        let oldest = inner
            .segs
            .first()
            .map_or_else(|| newest.saturating_add(1), |s| s.first);
        if from < oldest {
            holes.push(Unrecorded {
                from,
                to: to.min(oldest - 1),
                reason: UnrecordedReason::BeforeLog,
            })?;
        }
        let start = inner.segs.partition_point(|s| s.last < from);
        for i in start..inner.segs.len() {
            control.check(0)?;
            self.segment_headers_visited.fetch_add(1, Ordering::Relaxed);
            let (sf, sl) = (inner.segs[i].first, inner.segs[i].last);
            // Check intersegment gaps before skipping a following segment so a query
            // entirely enclosed between two segments still reports the gap.
            if i > 0
                && let Some(gap) = segment_gap(inner.segs[i - 1].last, sf, from, to)
            {
                holes.push(gap)?;
            }
            if sf > to {
                break;
            }
            self.unrecorded_segments_inspected
                .fetch_add(1, Ordering::Relaxed);
            // the index drops before its charge
            let (_ix_guard, ix) = {
                let (ix, guard) = self.index_with(&mut inner, i, control, budget)?;
                (guard, ix)
            };
            let lo = ix.recs.partition_point(|r| r.seq < from);
            let hi = ix.recs.partition_point(|r| r.seq <= to);
            let hole_hi = hi
                + usize::from(
                    ix.recs
                        .get(hi)
                        .is_some_and(|record| record.hole.is_some_and(|(first, _)| first <= to)),
                );
            for (idx, r) in ix.recs[lo..hole_hi].iter().enumerate() {
                if idx.is_multiple_of(CHECK_STRIDE) {
                    control.check(0)?;
                }
                if let Some((f, reason)) = r.hole {
                    holes.push(Unrecorded {
                        from: f.max(from),
                        to: r.seq.min(to),
                        reason,
                    })?;
                }
            }
            if sl >= to {
                break;
            }
        }
        if to > newest {
            holes.push(Unrecorded {
                from: from.max(newest + 1),
                to,
                reason: UnrecordedReason::Gap,
            })?;
        }
        holes.finish_with(control)
    }

    /// Read the records of commits `from` through `to` in commit order, calling `visit`
    /// for each until it returns `false`. The first commit the log has no record of is
    /// visited as [`LogCommit::Missing`], and ends the read. The caller must not touch
    /// the log from `visit`, which runs under its lock.
    pub(crate) fn commits(
        &self,
        from: u64,
        to: u64,
        check: &mut dyn FnMut() -> Result<()>,
        visit: &mut dyn FnMut(LogCommit) -> Result<bool>,
    ) -> Result<()> {
        check()?;
        if let Some(reader) = &self.readonly {
            return reader.commits(from, to, check, visit);
        }
        if from > to {
            return Ok(());
        }
        let mut inner = self.inner.lock();
        self.commits_locked(&mut inner, from, to, check, visit)
    }

    /// Like [`commits`](Self::commits), bounding the log lock wait to `o`'s deadline,
    /// cancellation, and `no_wait` controls.
    pub(crate) fn commits_until(
        &self,
        from: u64,
        to: u64,
        o: &crate::guard::WriteOptions,
        check: &mut dyn FnMut() -> Result<()>,
        visit: &mut dyn FnMut(LogCommit) -> Result<bool>,
    ) -> Result<()> {
        o.check()?;
        check()?;
        if let Some(reader) = &self.readonly {
            return reader.commits(from, to, check, visit);
        }
        if from > to {
            return Ok(());
        }
        let mut inner = crate::budgeted::Control::lock(o, &self.inner)?;
        self.commits_locked(&mut inner, from, to, check, visit)
    }

    fn commits_locked(
        &self,
        inner: &mut Inner,
        from: u64,
        to: u64,
        check: &mut dyn FnMut() -> Result<()>,
        visit: &mut dyn FnMut(LogCommit) -> Result<bool>,
    ) -> Result<()> {
        let mut next = from;
        let start = inner.segs.partition_point(|s| s.last < next);
        for i in start..inner.segs.len() {
            check()?;
            self.segment_headers_visited.fetch_add(1, Ordering::Relaxed);
            let (sf, sl) = (inner.segs[i].first, inner.segs[i].last);
            if sl < next {
                continue;
            }
            if sf > next {
                // older than the log, or a hole between segments
                visit(LogCommit::Missing)?;
                return Ok(());
            }
            let ix = self.index(inner, i)?;
            let lo = ix.recs.partition_point(|r| r.seq < next);
            let hi = ix.recs.partition_point(|r| r.seq <= to);
            for e in &ix.recs[lo..hi] {
                check()?;
                let item = match e.hole {
                    Some((_, UnrecordedReason::Gap)) => LogCommit::Missing,
                    _ => match self.read(inner, i, e.offset)? {
                        Record::Changes(c, changes) => LogCommit::Changes(c, changes),
                        Record::Summary(c) => LogCommit::Summary(c),
                        Record::Gap { .. } => LogCommit::Missing,
                    },
                };
                next = e.seq + 1;
                if !visit(item)? {
                    return Ok(());
                }
            }
            if next > to {
                return Ok(());
            }
        }
        if next <= to {
            visit(LogCommit::Missing)?;
        }
        Ok(())
    }

    /// Read only the commit metadata `(author, message)` for the requested commit
    /// sequence numbers without decoding term tables or quad changes. Flushes pending
    /// queued entries first so recent commits are visible immediately, and covers both
    /// change records (including 0-quad commits) and summary-only bulk commits.
    pub(crate) fn commit_metas(&self, seqs: &[u64]) -> Result<HashMap<u64, CommitChangeMeta>> {
        let mut out = HashMap::new();
        if seqs.is_empty() || !self.is_enabled() || self.readonly.is_some() {
            return Ok(out);
        }
        self.flush(false)?;
        let mut wanted: Vec<u64> = seqs.to_vec();
        wanted.sort_unstable();
        wanted.dedup();

        let mut inner = self.inner.lock();
        let seg_count = inner.segs.len();
        let mut wi = 0usize;
        for seg_idx in 0..seg_count {
            while wi < wanted.len() && wanted[wi] < inner.segs[seg_idx].first {
                wi += 1;
            }
            if wi >= wanted.len() {
                break;
            }
            let seg_last = inner.segs[seg_idx].last;
            if wanted[wi] > seg_last {
                continue;
            }
            let start_wi = wi;
            while wi < wanted.len() && wanted[wi] <= seg_last {
                wi += 1;
            }
            let ix = self.index(&mut inner, seg_idx)?;
            let seg = &inner.segs[seg_idx];
            let file = match &seg.path {
                Some(path) => Some(File::open(path)?),
                None => None,
            };
            for &seq in &wanted[start_wi..wi] {
                let pos = ix.recs.partition_point(|r| r.seq < seq);
                let Some(rec) = ix.recs.get(pos) else {
                    continue;
                };
                if rec.seq != seq {
                    continue;
                }
                if matches!(rec.hole, Some((_, UnrecordedReason::Gap))) {
                    continue;
                }
                let meta = match (&file, &seg.mem) {
                    (Some(f), _) => read_record_meta_from_file(f, rec.offset, seq)?,
                    (None, mem) => read_record_meta_from_mem(mem, rec.offset as usize, seq)?,
                };
                if meta.author.is_some() || meta.message.is_some() {
                    out.insert(seq, (meta.author, meta.message));
                }
            }
        }
        Ok(out)
    }

    /// The bytes on disk (or in memory).
    pub fn bytes(&self) -> u64 {
        if let Some(reader) = &self.readonly {
            return reader.segments.iter().map(|s| s.extent).sum();
        }
        self.inner.lock().segs.iter().map(|s| s.bytes).sum()
    }
}

impl Inner {
    fn empty() -> Inner {
        Inner {
            segs: Vec::new(),
            file: None,
            alloc: 0,
            written_end: 0,
            dirty: false,
            last: None,
            failed: None,
            last_sync: Instant::now(),
            cache: VecDeque::new(),
        }
    }
}

/// Order net changes as records hold them: removals first, then additions, each by
/// graph, subject, predicate and object.
fn decode_record_meta_prefix(prefix: &[u8], expected_seq: u64) -> Option<ChangeCommit> {
    let mut c = Cur { b: prefix, i: 0 };
    let ty = c.u8()?;
    let seq = c.u64()?;
    if seq != expected_seq {
        return None;
    }
    match ty {
        REC_CHANGES | REC_SUMMARY => decode_meta_with(&mut c, seq, &Unlimited)
            .ok()
            .flatten()
            .map(Arc::unwrap_or_clone),
        _ => None,
    }
}

fn read_record_meta_from_mem(mem: &[u8], offset: usize, expected_seq: u64) -> Result<ChangeCommit> {
    let Some((body, _)) = frame(mem, offset) else {
        return Err(Error::Corrupt(format!(
            "corrupt change-log record frame for commit {expected_seq} at offset {offset}"
        )));
    };
    decode_record_meta_prefix(body, expected_seq).ok_or_else(|| {
        Error::Corrupt(format!(
            "corrupt change-log record metadata for commit {expected_seq} at offset {offset}"
        ))
    })
}

fn read_record_meta_from_file(f: &File, offset: u64, expected_seq: u64) -> Result<ChangeCommit> {
    const INITIAL_PREFIX: usize = 4096;
    const MAX_META_PREFIX: usize = 1 << 20;
    const CRC_CHUNK: usize = 64 << 10;
    let map_eof = |e: Error| {
        if matches!(&e, Error::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof) {
            Error::Corrupt(format!(
                "truncated change-log record for commit {expected_seq} at offset {offset}"
            ))
        } else {
            e
        }
    };
    let mut h = [0u8; 8];
    read_exact_at_with(f, &mut h, offset, &Unlimited).map_err(map_eof)?;
    let len = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
    let expected_crc = u32::from_le_bytes(h[4..8].try_into().unwrap());
    if len == 0 {
        return Err(Error::Corrupt(format!(
            "zero-length change-log record for commit {expected_seq} at offset {offset}"
        )));
    }
    let first_read = len.min(INITIAL_PREFIX);
    let mut buf = vec![0u8; first_read];
    read_exact_at_with(f, &mut buf, offset + 8, &Unlimited).map_err(map_eof)?;

    let mut crc = flate2::Crc::new();
    crc.update(&buf);
    let mut hashed = first_read;

    let meta = if let Some(meta) = decode_record_meta_prefix(&buf, expected_seq) {
        meta
    } else {
        // Check record header type and seq before expanding the read buffer.
        let mut header_cur = Cur { b: &buf, i: 0 };
        let header_ok = matches!(header_cur.u8(), Some(REC_CHANGES | REC_SUMMARY))
            && header_cur.u64() == Some(expected_seq);
        if len > first_read && header_ok {
            let cap = len.min(MAX_META_PREFIX);
            buf.resize(cap, 0);
            read_exact_at_with(
                f,
                &mut buf[first_read..],
                offset + 8 + first_read as u64,
                &Unlimited,
            )
            .map_err(map_eof)?;
            crc.update(&buf[first_read..]);
            hashed = cap;
            decode_record_meta_prefix(&buf, expected_seq).ok_or_else(|| {
                Error::Corrupt(format!(
                    "corrupt change-log record metadata for commit {expected_seq} at offset {offset}"
                ))
            })?
        } else {
            return Err(Error::Corrupt(format!(
                "corrupt change-log record metadata for commit {expected_seq} at offset {offset}"
            )));
        }
    };

    // Stream any remaining record body bytes in bounded chunks to verify the full frame
    // CRC-32 without loading large change-log records into memory.
    if hashed < len {
        let mut chunk = vec![0u8; (len - hashed).min(CRC_CHUNK)];
        while hashed < len {
            let n = (len - hashed).min(chunk.len());
            read_exact_at_with(f, &mut chunk[..n], offset + 8 + hashed as u64, &Unlimited)
                .map_err(map_eof)?;
            crc.update(&chunk[..n]);
            hashed += n;
        }
    }
    if crc.sum() != expected_crc {
        return Err(Error::Corrupt(format!(
            "corrupt change-log record CRC for commit {expected_seq} at offset {offset}"
        )));
    }
    Ok(meta)
}

/// Write a file through a temporary one, durably.
fn write_synced_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    Ok(crate::fsutil::write_atomic_via(
        path,
        &path.with_extension("idx.tmp"),
        bytes,
    )?)
}

/// Positional reads do not share a cursor across concurrent queries. Under a checked
/// control, every kernel request is at most 64 KiB and an interrupted syscall polls
/// controls before retry. Under [`Unlimited`], reads the whole buffer directly.
pub(super) fn read_exact_at_loop_with<C: Control>(
    mut output: &mut [u8],
    mut offset: u64,
    control: &C,
    mut read_at: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
) -> Result<()> {
    while !output.is_empty() {
        control.check(0)?;
        let length = if C::CHECKS {
            output.len().min(64 << 10)
        } else {
            output.len()
        };
        match read_at(&mut output[..length], offset) {
            Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into()),
            Ok(count) => {
                offset = offset
                    .checked_add(count as u64)
                    .ok_or_else(|| Error::Corrupt("history-log offset overflow".into()))?;
                output = &mut output[count..];
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    control.check(0)
}

pub(super) fn read_exact_at_with<C: Control>(
    file: &File,
    output: &mut [u8],
    offset: u64,
    control: &C,
) -> Result<()> {
    #[cfg(unix)]
    if !C::CHECKS {
        return Ok(std::os::unix::fs::FileExt::read_exact_at(
            file, output, offset,
        )?);
    }
    read_exact_at_loop_with(output, offset, control, |buf, at| {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_at(file, buf, at)
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::FileExt::seek_read(file, buf, at)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (file, buf, at);
            Err(std::io::ErrorKind::Unsupported.into())
        }
    })
}

/// What a scan calls for each change: its commit, `true` for an addition, and its quad.
/// Returning `false` stops the scan.
pub(crate) type Visit<'a> = dyn FnMut(&Arc<ChangeCommit>, bool, &QuadKey) -> Result<bool> + 'a;
/// Told the bytes a record being read holds now, before each allocation (item 829).
pub(crate) type Admit<'a> = dyn FnMut(u64) -> Result<()> + 'a;

/// What a paged history read gives [`ChangeLog::scan`] (item 829).
pub(crate) struct PageHooks<'a, 'b> {
    /// told the bytes a record being read holds now, before each allocation
    pub(crate) admit: &'a mut Admit<'b>,
    /// whether the page is full before a record of commit `seq` is read, or before a
    /// segment whose next commit is `seq` is opened: the scan stops there
    pub(crate) full: &'a mut dyn FnMut(u64) -> bool,
}

/// Which changes a scan returns: for each of graph, subject, predicate and object, the
/// keys it may have (`None`: any).
#[derive(Clone, Debug, Default)]
pub(crate) struct LogFilter {
    pub keys: [Option<Vec<Vec<u8>>>; 4],
}

impl LogFilter {
    /// The term hashes to look up, per constrained role (`None`: no constraint).
    fn hashes(&self) -> Option<Vec<Vec<u64>>> {
        let v: Vec<Vec<u64>> = ROLES
            .iter()
            .zip(&self.keys)
            .filter_map(|(role, ks)| {
                ks.as_ref()
                    .map(|ks| ks.iter().map(|k| term_hash(*role, k)).collect())
            })
            .collect();
        (!v.is_empty()).then_some(v)
    }

    fn matches(&self, k: &QuadKey) -> bool {
        self.keys.iter().zip(k).all(|(ks, t)| {
            ks.as_ref()
                .is_none_or(|ks| ks.iter().any(|x| x[..] == t[..]))
        })
    }
}

// ------------------------------------------------------- the background writer ------

struct Worker {
    tx: Mutex<std::sync::mpsc::Sender<Weak<ChangeLog>>>,
}

impl Worker {
    fn send(&self, w: Weak<ChangeLog>) {
        let _ = self.tx.lock().send(w);
    }
}

/// One thread appends the queued commits of every store's log.
fn worker() -> &'static Worker {
    static W: std::sync::OnceLock<Worker> = std::sync::OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Weak<ChangeLog>>();
        std::thread::Builder::new()
            .name("sparkles-changelog".into())
            .spawn(move || {
                crate::threads::started();
                while let Ok(first) = rx.recv() {
                    std::thread::sleep(DEBOUNCE);
                    let mut batch = vec![first];
                    while let Ok(w) = rx.try_recv() {
                        batch.push(w);
                    }
                    for w in batch {
                        if let Some(log) = w.upgrade()
                            && let Err(e) = log.flush(false)
                        {
                            tracing::warn!(target: "sparkles::store::changelog", error = %e, "change log write failed");
                        }
                    }
                }
            })
            .expect("spawn the change log writer");
        Worker { tx: Mutex::new(tx) }
    })
}

// --------------------------------------------------------------- the store side ------

impl Store {
    /// The store's change log.
    pub fn change_log(&self) -> Option<&Arc<ChangeLog>> {
        self.changelog.as_ref()
    }

    /// The limits of a store's change log, from its options.
    pub(crate) fn log_limits(opts: &StoreOptions) -> LogLimits {
        LogLimits {
            segment_bytes: opts.change_log_segment_bytes.max(4096),
            default_max_bytes: opts.change_log_max_bytes,
            default_on: opts.change_log,
            bulk_max_quads: opts.change_log_bulk_max_quads,
            history_cache_bytes: opts
                .shared
                .as_ref()
                .map_or(opts.history_cache_bytes, |scope| {
                    scope.caches.history().capacity()
                }),
        }
    }

    /// Record what the open found: the commits after the last recorded one, read from
    /// the write-ahead logs that still have them. A commit no log has is a gap.
    pub(crate) fn recover_change_log(&self) -> Result<()> {
        let Some(log) = &self.changelog else {
            return Ok(());
        };
        if !log.is_enabled() || self.history.is_none() {
            return Ok(());
        }
        let head = self.head_commit().seq;
        let recorded = match log.last() {
            Some(l) if l > head => {
                // records past the head belong to a state this dataset no longer has
                // (files copied from elsewhere): start over
                tracing::warn!(
                    target: "sparkles::store::changelog",
                    last = l,
                    head,
                    "the change log is ahead of the data; it starts again"
                );
                log.remove_all()?;
                None
            }
            l => l,
        };
        let last = match recorded {
            Some(l) => l,
            None => {
                // a new log: it starts where the current generation's log does
                let base = {
                    let live = self.snapshot();
                    let current = commit::generation_number(&live.generation.name);
                    let h = self.history.as_ref().expect("persistent").lock();
                    h.gens.get(&current).map_or(head, |g| g.base.seq)
                };
                if base > 0 {
                    let head = self.head_commit();
                    log.push(Pending {
                        commit: ChangeCommit {
                            seq: base,
                            ..ChangeCommit::of(&head, None, None)
                        },
                        body: PendingBody::Gap { from: 1 },
                    });
                }
                base
            }
        };
        if last >= head {
            return log.flush(true);
        }
        let t0 = Instant::now();
        let mut n = 0u64;
        for step in self.diff_plan(last, head)? {
            match step {
                super::diff::Step::Log {
                    generation,
                    after,
                    through,
                } => {
                    let (gen_, mut cursor) = self.open_log(generation, after)?;
                    while let Some((seq, txn)) = cursor.next()? {
                        if seq > after && seq <= through {
                            let changes: Vec<(u8, [Id; 4])> = txn
                                .as_chunks::<WAL_REC>()
                                .0
                                .iter()
                                .filter(|record| wal_is_quad(record[0]))
                                .map(|d| (d[0], super::wal::record_quad(d)))
                                .collect();
                            log.push(Pending {
                                commit: self.change_commit(seq),
                                body: PendingBody::Log {
                                    generation: gen_.clone(),
                                    changes,
                                },
                            });
                            n += 1;
                        }
                        if seq >= through {
                            break;
                        }
                    }
                }
                super::diff::Step::Compare { a, b } => {
                    // a bulk commit (or a collected generation): compare when both
                    // states are still readable and small enough
                    let bulk = b == a + 1 && self.commit(b).is_some_and(|c| c.bulk);
                    let body = if bulk {
                        self.bulk_change_keys(a, b, log.limits.bulk_max_quads)
                            .map_or(PendingBody::Summary, PendingBody::Keys)
                    } else {
                        PendingBody::Gap { from: a + 1 }
                    };
                    log.push(Pending {
                        commit: self.change_commit(b),
                        body,
                    });
                }
            }
        }
        log.flush(true)?;
        tracing::info!(
            target: "sparkles::store::changelog",
            commits = n,
            ms = t0.elapsed().as_secs_f64() * 1e3,
            "recovered the change log from the write-ahead log"
        );
        Ok(())
    }

    /// A commit as the change log records it, from the catalog and its annotation.
    fn change_commit(&self, seq: u64) -> ChangeCommit {
        let c = self.commit(seq).unwrap_or(CommitInfo {
            seq,
            timestamp_ms: 0,
            kind: CommitKind::Unknown,
            inserted: 0,
            deleted: 0,
            quads: 0,
            generation: 0,
            bulk: false,
            exact: false,
            reconstructed: true,
            default_graph: true,
            unvalidated: false,
        });
        let message = self.annotation(seq).and_then(|a| a.message);
        ChangeCommit::of(&c, None, message)
    }

    /// The net changes from readable commit `a` to `b` as keys, when the two states are
    /// small enough to compare (`None` otherwise, or when either is gone).
    fn bulk_change_keys(&self, a: u64, b: u64, max: u64) -> Option<Vec<(QuadKey, bool)>> {
        // Recovery is writing the log, so these reads must not reconstruct from it.
        let o = crate::history::HistoryOptions::default();
        let state = |seq| self.snapshot_at_retained(&crate::history::At::Commit(seq), &o);
        let (sa, _) = state(a).ok()?;
        let (sb, _) = state(b).ok()?;
        state_change_keys(&sa, &sb, max, change_bytes_for(&self.opts.build))
    }

    /// The most quads a bulk build is to collect for the change log (`None` when the log
    /// is off).
    pub(super) fn bulk_change_cap(&self) -> Option<u64> {
        let log = self.changelog.as_ref().filter(|l| l.is_enabled())?;
        Some(log.limits.bulk_max_quads)
    }

    /// The change log's record of bulk commit `c`, from state `before` to `after`, when
    /// the log is on (writer lock held, before the commit is published). `candidates` are
    /// the quads that the build found can have changed, for a commit into a dataset too
    /// large to compare.
    pub(super) fn bulk_change(
        &self,
        c: &CommitInfo,
        message: Option<Arc<str>>,
        author: Option<Arc<str>>,
        before: &Snapshot,
        after: &Snapshot,
        candidates: BulkCandidates<'_>,
    ) -> Option<Pending> {
        let log = self.changelog.as_ref().filter(|l| l.is_enabled())?;
        let max = log.limits.bulk_max_quads;
        let total = candidates.byte_limit;
        let remaining = candidates.remaining_bytes;
        let compare = |bytes| state_change_keys(before, after, max, bytes);
        let changes = if candidates.sources.is_none() || candidates.dropped.is_none() {
            // Incomplete evidence cannot be replayed. Release even rows kept
            // only for the guard before comparing the distinct states.
            drop(candidates);
            compare(total)
        } else {
            // Both attempts exclude live evidence. Replay consumes the source
            // keys, dropped rows, staged ids and runs, so a failed replay can
            // leave more room for one bounded comparison of the same states.
            let changes =
                compare(remaining).or_else(|| candidate_changes(before, after, candidates, max));
            if changes.is_none() && remaining < total {
                compare(total)
            } else {
                changes
            }
        };
        let body = changes.map_or(PendingBody::Summary, PendingBody::Keys);
        Some(Pending {
            commit: ChangeCommit::of(c, author, message),
            body,
        })
    }

    /// Write every queued commit to the change log and sync it (the background writer
    /// does this on its own shortly after each commit).
    pub fn flush_change_log(&self) -> Result<()> {
        self.sync_change_log()
    }

    /// Read `(author, message)` commit metadata for the given `seqs` from this store's
    /// change log without decoding quad changes. Flushes pending queued entries first so
    /// recent writes are immediately visible.
    pub fn commit_change_metas(&self, seqs: &[u64]) -> Result<HashMap<u64, CommitChangeMeta>> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        match &self.changelog {
            Some(log) if log.is_enabled() => log.commit_metas(seqs),
            _ => Ok(HashMap::new()),
        }
    }

    /// Append what is queued and sync, before the generation whose write-ahead log holds
    /// the queued changes may go.
    pub(super) fn sync_change_log(&self) -> Result<()> {
        match &self.changelog {
            Some(log) if log.is_enabled() => log.flush(true),
            _ => Ok(()),
        }
    }

    /// The dataset's change log settings.
    pub fn change_log_settings(&self) -> ChangeLogSettings {
        self.changelog
            .as_ref()
            .map(|l| l.settings())
            .unwrap_or_default()
    }

    /// Change the dataset's change log settings (see [`ChangeLogSettings`]).
    pub fn set_change_log_settings(&self, s: ChangeLogSettings) -> Result<ChangeLogStatus> {
        let Some(log) = &self.changelog else {
            return Err(Error::HistoryUnsupported(
                "this store has no change log".into(),
            ));
        };
        if s.max_bytes.is_some_and(|b| b > 0 && b < 4096) {
            return Err(Error::Invalid(
                "changeLog.maxBytes must be 0 (unlimited) or at least 4096".into(),
            ));
        }
        // the writer lock keeps commits out while the log starts or stops
        let w = self.admitted_writer()?;
        let turning_off = log.is_enabled() && !s.enabled.unwrap_or(log.limits.default_on);
        if turning_off {
            // Synchronize with replay fence admission so disabling the log cannot
            // erase a log-only suffix protected by an active fence.
            let _fences = self.lock_fences_for_changelog_disable(w.head.seq)?;
            log.flush(false)?;
            log.set_settings(s, w.head.seq)?;
            drop(_fences);
        } else {
            log.flush(false)?;
            log.set_settings(s, w.head.seq)?;
        }
        drop(w);
        self.quota.invalidate();
        Ok(log.status())
    }

    /// The change log's state (`None` for a store without one).
    pub fn change_log_status(&self) -> Option<ChangeLogStatus> {
        self.changelog.as_ref().map(|l| l.status())
    }
}

#[cfg(test)]
thread_local! {
    static TEST_CHANGE_BYTES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_change_bytes<T>(bytes: usize, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_CHANGE_BYTES.set(self.0);
        }
    }
    let _reset = Reset(TEST_CHANGE_BYTES.replace(Some(bytes)));
    f()
}

pub(super) fn change_bytes_for(opts: &crate::builder::BuildOptions) -> usize {
    #[cfg(test)]
    if let Some(bytes) = TEST_CHANGE_BYTES.get() {
        return bytes;
    }
    crate::builder::change_log_bytes_for(opts)
}

// The pending vector and the writer's reordered vector can overlap.
fn output_charge(rows: u64) -> u64 {
    rows.saturating_mul(2 * size_of::<(QuadKey, bool)>() as u64)
}

// The writer's encode() keeps the term table, ordered terms and growing
// body together, then frames the body in a second allocation. Charge the
// incremental detail over a summary, allowing for vector growth and up to
// ten bytes per varint. A repeated long term is written just once.
fn admit_record_detail(budget: &MemoryBudget, changes: &[(QuadKey, bool)]) -> Option<()> {
    let mut terms: rustc_hash::FxHashSet<&[u8]> = Default::default();
    budget
        .charge((changes.len() as u64).saturating_mul(3 * (1 + 4 * 10)))
        .ok()?;
    for (quad, _) in changes {
        for key in quad {
            if !terms.contains(key.as_ref()) {
                // Covers this temporary set or the writer's larger map and
                // ordering vector, including spare buckets during growth.
                budget.charge(192 + 3 * (10 + key.len() as u64)).ok()?;
                terms.insert(key.as_ref());
            }
        }
    }
    Some(())
}

/// The net changes from state `a` to state `b` as keys, if both together hold at most
/// `max` quads, or `a` is empty and `b` holds at most `max` (`None` otherwise).
fn state_change_keys(
    a: &Snapshot,
    b: &Snapshot,
    max: u64,
    bytes: usize,
) -> Option<Vec<(QuadKey, bool)>> {
    let budget = MemoryBudget::new(bytes as u64);
    let admit = |n| budget.charge(n);
    if a.is_empty() {
        if b.len() > max {
            return None;
        }
        budget.charge(output_charge(b.len())).ok()?;
        let mut keys = Keys::with_admission(&b.generation, Some(&admit));
        let mut out = Vec::with_capacity(b.len() as usize);
        b.for_each_quad(|q| {
            out.push((keys.quad(q)?, true));
            Ok(())
        })
        .ok()?;
        admit_record_detail(&budget, &out)?;
        return Some(out);
    }
    if a.len().saturating_add(b.len()) > max {
        return None;
    }
    let changes =
        super::diff::compare_change_keys(a, b, &DiffOptions::default(), Some(&admit)).ok()?;
    admit_record_detail(&budget, &changes)?;
    Some(changes)
}

/// The quads that a bulk build found can have changed. Every change of the commit is one
/// of them, and the log checks each against both states.
pub(super) struct BulkCandidates<'a> {
    /// Full allowance available once all optional evidence has been dropped.
    pub byte_limit: usize,
    /// Remaining allowance after retained source keys and candidate ids.
    pub remaining_bytes: usize,
    /// All source keys, or `None` when any evidence is missing.
    pub sources: Option<Vec<QuadKey>>,
    /// the quads of the graphs the build dropped, `None` when there were more than the limit
    pub dropped: Option<Vec<[Id; 4]>>,
    /// the snapshot whose ids `dropped`, `log`, `bulk` and `bulk_runs` use
    pub view: &'a Snapshot,
    /// the changes of the transaction before its bulk batch, if it had one
    pub log: &'a [(u8, [Id; 4])],
    /// the quads of the transaction's bulk batch
    pub bulk: Vec<[Id; 4]>,
    /// replayable bounded sorted-run replacements streamed directly without materializing a
    /// full-graph `Vec<[Id; 4]>`
    pub bulk_runs: Vec<super::SortedQuadRuns>,
}

/// The net changes from `before` to `after` of a bulk commit whose changed quads are among
/// `k`, if there are at most `max` of those (`None` otherwise).
fn candidate_changes(
    before: &Snapshot,
    after: &Snapshot,
    k: BulkCandidates<'_>,
    max: u64,
) -> Option<Vec<(QuadKey, bool)>> {
    let mut quads = k.sources?;
    let dropped = k.dropped?;
    let mut total = (quads.len() as u64)
        .saturating_add(dropped.len() as u64)
        .saturating_add(k.log.len() as u64)
        .saturating_add(k.bulk.len() as u64);
    if total > max {
        return None;
    }
    let runs_min = k.bulk_runs.iter().fold(0u64, |acc, r| {
        acc.saturating_add(r.exact_len().unwrap_or_else(|| r.min_len()))
    });
    if total.saturating_add(runs_min) > max {
        return None;
    }
    let budget = MemoryBudget::new(k.remaining_bytes as u64);
    let admit = |n| budget.charge(n);
    let mut keys = Keys::with_admission(&k.view.generation, Some(&admit));
    // The tap already covered its rows. Charge additional rows before
    // appending, including spare capacity and temporary growth allocations.
    let row_bytes = (4 * size_of::<QuadKey>()) as u64;
    budget
        .charge((total - quads.len() as u64).saturating_mul(row_bytes))
        .ok()?;
    for q in dropped
        .iter()
        .chain(&k.bulk)
        .chain(k.log.iter().map(|(_, q)| q))
    {
        quads.push(keys.quad(q).ok()?);
    }
    for runs in &k.bulk_runs {
        // Memory-backed runs are already charged. Only one spilled replay
        // needs decoder buffers at a time.
        let _replay = if runs.is_spilled() {
            Some(
                budget
                    .reserve(runs.replay_working_set_bytes() as u64)
                    .ok()?,
            )
        } else {
            None
        };
        for q in runs.iter().ok()? {
            let q = q.ok()?;
            total = total.saturating_add(1);
            if total > max {
                return None;
            }
            budget.charge(row_bytes).ok()?;
            quads.push(keys.quad(&q).ok()?);
        }
    }
    // Source batches have already been merged in key order. Re-sort only
    // when the transaction or the replaced graphs supplied additional rows.
    if !quads.is_sorted() {
        quads.sort_unstable();
    }
    quads.dedup();
    // a term missing from a state's dictionary means the quad is absent there; a read
    // error means nothing is known, and the commit becomes a summary
    let holds = |s: &Snapshot, q: &QuadKey| -> Option<bool> {
        let ids: Option<Vec<Id>> = [1, 2, 3, 0]
            .iter()
            .map(|&i| super::diff::key_id(s, &q[i]))
            .collect();
        match ids {
            None => Some(false),
            Some(i) => s.contains(&[i[0], i[1], i[2], i[3]]).ok(),
        }
    };
    budget.charge(output_charge(quads.len() as u64)).ok()?;
    let mut out = Vec::with_capacity(quads.len());
    for q in quads {
        // Resolving inline literal ids can decode one term at a time.
        let _scratch = budget.reserve(quad_bytes(&q)).ok()?;
        match (holds(before, &q)?, holds(after, &q)?) {
            (false, true) => out.push((q, true)),
            (true, false) => out.push((q, false)),
            _ => {}
        }
    }
    admit_record_detail(&budget, &out)?;
    Some(out)
}

#[cfg(test)]
#[path = "changelog_tests.rs"]
mod settings_format_tests;
