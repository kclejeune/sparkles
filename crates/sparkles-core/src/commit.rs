//! Durable commit identity.
//!
//! Every database has a **dataset id** (a UUID created with it, in `dataset.json`) and a
//! gap-free **commit sequence**: every committed write that changes data gets the next
//! `seq`. Commit 0 is the root, written when the database is created, or when a database
//! made by an older version is first opened (a `baseline` commit). The id, timestamp and
//! kind of a WAL commit live in the WAL commit record itself, so a commit id is durable
//! exactly when its data is, and replay reproduces it. A bulk commit (a rebuilt
//! generation) records its commit in `gen-NNNN/commit.json`, written before `CURRENT`
//! switches.
//!
//! `commits.bin` is a catalog of fixed 64-byte records, one per commit, for listing and
//! lookup. It is derived data: appended without fsync, rebuilt from the WAL and
//! `commit.json` on open, and synced before a generation (and its WAL) is replaced.

use crate::error::{Error, Result};
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[cfg(test)]
thread_local! {
    static CATALOG_SYNCS: std::cell::RefCell<Vec<(PathBuf, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static FAIL_NEXT_CATALOG_SYNC_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn take_catalog_syncs() -> Vec<(PathBuf, u64)> {
    CATALOG_SYNCS.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

#[cfg(test)]
pub(crate) fn fail_next_catalog_sync_all(fail: bool) {
    FAIL_NEXT_CATALOG_SYNC_ALL.with(|f| f.set(fail));
}

/// A dataset id (a version 4 UUID), named here for crates that do not depend on `uuid`.
pub type DatasetId = uuid::Uuid;

/// What produced a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommitKind {
    /// root commit of a new database
    Create,
    /// root commit written when a database from an older version is first opened
    Baseline,
    /// SPARQL Update (including LOAD)
    Update,
    GspPut,
    GspPost,
    GspDelete,
    Upload,
    /// bulk load (`sparkles load`, `Dataset::load_*`, `Store::load`)
    Load,
    /// inference materialization
    Reason,
    /// removal of materialized inferences
    ReasonClear,
    /// library write transaction
    Transaction,
    /// vectors written by a vector index's embedding worker
    Embed,
    /// an RDF Patch applied (`POST /{ds}/patch`, `sparkles patch`, `Store::apply_patch`)
    Patch,
    /// a merge of another branch's changes (`POST /$/merge/{ds}`, `Store::merge`)
    Merge,
    /// a revert of an earlier commit (`POST /$/revert/{ds}`, `Store::revert`)
    Revert,
    /// another branch's commit applied again (`POST /$/cherry-pick/{ds}`,
    /// `Store::cherry_pick`)
    CherryPick,
    /// community reports written by a GraphRAG build (spec C22 §4). An older release
    /// reads the code as [`Unknown`](CommitKind::Unknown).
    Graphrag,
    /// the changes of the `graph` views' output graphs (spec F13 §2.3). An older release
    /// reads the code as [`Unknown`](CommitKind::Unknown).
    View,
    /// a WAL commit written by an older version after this one had upgraded the database
    Unknown,
}

impl CommitKind {
    const ALL: [CommitKind; 19] = [
        CommitKind::Create,
        CommitKind::Baseline,
        CommitKind::Update,
        CommitKind::GspPut,
        CommitKind::GspPost,
        CommitKind::GspDelete,
        CommitKind::Upload,
        CommitKind::Load,
        CommitKind::Reason,
        CommitKind::ReasonClear,
        CommitKind::Transaction,
        CommitKind::Embed,
        CommitKind::Patch,
        CommitKind::Merge,
        CommitKind::Revert,
        CommitKind::CherryPick,
        CommitKind::Graphrag,
        CommitKind::View,
        CommitKind::Unknown,
    ];

    /// On-disk code.
    pub fn code(self) -> u8 {
        match self {
            CommitKind::Create => 0,
            CommitKind::Baseline => 1,
            CommitKind::Update => 2,
            CommitKind::GspPut => 3,
            CommitKind::GspPost => 4,
            CommitKind::GspDelete => 5,
            CommitKind::Upload => 6,
            CommitKind::Load => 7,
            CommitKind::Reason => 8,
            CommitKind::ReasonClear => 9,
            CommitKind::Transaction => 10,
            CommitKind::Embed => 11,
            CommitKind::Patch => 12,
            CommitKind::Merge => 13,
            CommitKind::Revert => 14,
            CommitKind::CherryPick => 15,
            CommitKind::Graphrag => 16,
            CommitKind::View => 17,
            CommitKind::Unknown => 255,
        }
    }

    pub fn from_code(c: u8) -> CommitKind {
        Self::ALL
            .into_iter()
            .find(|k| k.code() == c)
            .unwrap_or(CommitKind::Unknown)
    }

    /// JSON / display name.
    pub fn name(self) -> &'static str {
        match self {
            CommitKind::Create => "create",
            CommitKind::Baseline => "baseline",
            CommitKind::Update => "update",
            CommitKind::GspPut => "gsp-put",
            CommitKind::GspPost => "gsp-post",
            CommitKind::GspDelete => "gsp-delete",
            CommitKind::Upload => "upload",
            CommitKind::Load => "load",
            CommitKind::Reason => "reason",
            CommitKind::ReasonClear => "reason-clear",
            CommitKind::Transaction => "transaction",
            CommitKind::Embed => "embed",
            CommitKind::Patch => "patch",
            CommitKind::Merge => "merge",
            CommitKind::Revert => "revert",
            CommitKind::CherryPick => "cherry-pick",
            CommitKind::Graphrag => "graphrag",
            CommitKind::View => "view",
            CommitKind::Unknown => "unknown",
        }
    }

    pub fn from_name(s: &str) -> Option<CommitKind> {
        Self::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// One commit: the state after a write that changed data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitInfo {
    pub seq: u64,
    /// milliseconds since the Unix epoch (non-decreasing along the sequence)
    pub timestamp_ms: i64,
    pub kind: CommitKind,
    /// quads added, relative to the parent commit
    pub inserted: u64,
    /// quads removed, relative to the parent commit
    pub deleted: u64,
    /// quads in the dataset after this commit
    pub quads: u64,
    /// generation number the commit was made in (`gen-NNNN`; 0 for in-memory stores)
    pub generation: u32,
    /// made by rebuilding the generation rather than through the WAL
    pub bulk: bool,
    /// `inserted` / `deleted` are exact (a bulk commit that also deleted quads may count
    /// a quad deleted and re-added as both)
    pub exact: bool,
    /// rebuilt from a WAL record without commit metadata
    pub reconstructed: bool,
    /// the commit may have changed the default graph (`false` only when it is known to
    /// have changed named graphs alone)
    pub default_graph: bool,
    /// the write skipped the write-time validation the dataset requires (a bypass)
    pub unvalidated: bool,
}

impl CommitInfo {
    pub fn parent(&self) -> Option<u64> {
        self.seq.checked_sub(1)
    }

    /// RFC 3339 timestamp in UTC with milliseconds.
    pub fn timestamp(&self) -> String {
        rfc3339_ms(self.timestamp_ms)
    }

    pub fn generation_name(&self) -> String {
        generation_name(self.generation)
    }

    /// The reference form `commit:<seq>`.
    pub fn reference(&self) -> String {
        format!("commit:{}", self.seq)
    }

    /// Whether `self` immediately follows `previous` in the gap-free commit sequence
    /// with a non-decreasing timestamp.
    pub fn is_contiguous_after(&self, previous: &CommitInfo) -> bool {
        previous.seq.checked_add(1) == Some(self.seq) && self.timestamp_ms >= previous.timestamp_ms
    }

    /// Construct a [`RetainedPosition`](crate::history::RetainedPosition) at this commit
    /// under `epoch`, attaching its generation number when persistent (`generation > 0`)
    /// and an optional control keyspace sequence number.
    pub fn retained_position(
        &self,
        epoch: crate::history::PositionEpoch,
        control_seq: Option<u64>,
    ) -> crate::history::RetainedPosition {
        let mut pos = crate::history::RetainedPosition::at_commit(epoch, self.seq);
        if let Some(ctrl) = control_seq {
            pos = pos.with_control_seq(ctrl);
        }
        if self.generation > 0 {
            pos = pos.with_generation(self.generation);
        }
        pos
    }
}

/// Which durability and publication fence path a store write takes.
///
/// Used by the write/publication baseline (`X06`, `600`, `1490`, `996`), durable job
/// control frames (`339`) and commit-time table view maintenance (`421`) to describe
/// exact group-commit drain and sequence advancement invariants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WritePathMode {
    /// Caller-led durable prefix fence (`store/group.rs`): shares one synchronization
    /// across writers and publishes through `Store::publish_committed` in commit order.
    GroupCommit,
    /// Single-writer serial commit: drains any grouped prefix first, synchronizes its
    /// WAL record (including any WAL v3 control frame), then publishes snapshot before
    /// control state. Commit-time table views (`421`) and C26 quad+control commits use
    /// this boundary.
    Serial,
    /// Control-only frame (`control.log`, C26 §7.1): drains any grouped prefix first,
    /// appends to `control.log` with `follows == head`, advances `control_seq`, and
    /// leaves `commit_seq` unchanged (`committed: false`).
    ControlOnly,
    /// Full generation rebuild (`commit.json` + `CURRENT` switch): drains any grouped
    /// prefix and checkpoints control state before switching generations.
    BulkRebuild,
    /// Compaction generation switch (`Publication::Switch`): drains any grouped prefix,
    /// checkpoints control state, switches `CURRENT`, and rekeys the guard without
    /// advancing `commit_seq`.
    CompactionSwitch,
}

impl WritePathMode {
    pub fn as_str(self) -> &'static str {
        match self {
            WritePathMode::GroupCommit => "group-commit",
            WritePathMode::Serial => "serial",
            WritePathMode::ControlOnly => "control-only",
            WritePathMode::BulkRebuild => "bulk-rebuild",
            WritePathMode::CompactionSwitch => "compaction-switch",
        }
    }

    /// Whether this path drains any in-flight group-commit prefix before taking its fence.
    pub fn drains_group_commit(self) -> bool {
        !matches!(self, WritePathMode::GroupCommit)
    }

    /// Whether this path allocates and publishes the next business commit sequence.
    pub fn advances_commit_seq(self) -> bool {
        matches!(
            self,
            WritePathMode::GroupCommit | WritePathMode::Serial | WritePathMode::BulkRebuild
        )
    }

    /// Whether this path may advance the control keyspace sequence (`ControlState::seq`).
    pub fn may_advance_control_seq(self) -> bool {
        matches!(self, WritePathMode::Serial | WritePathMode::ControlOnly)
    }
}

pub(crate) fn generation_name(n: u32) -> String {
    if n == 0 {
        "mem".to_string()
    } else {
        format!("gen-{n:04}")
    }
}

/// Generation number of a generation directory name (`gen-0007` → 7; 0 otherwise).
pub(crate) fn generation_number(name: &str) -> u32 {
    name.strip_prefix("gen-")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

impl Serialize for CommitInfo {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(None)?;
        self.serialize_fields(&mut m)?;
        m.end()
    }
}

impl CommitInfo {
    fn serialize_fields<M: serde::ser::SerializeMap>(
        &self,
        m: &mut M,
    ) -> std::result::Result<(), M::Error> {
        m.serialize_entry("seq", &self.seq)?;
        m.serialize_entry("parent", &self.parent())?;
        m.serialize_entry("ref", &self.reference())?;
        m.serialize_entry("timestamp", &self.timestamp())?;
        m.serialize_entry("kind", self.kind.name())?;
        m.serialize_entry("inserted", &self.inserted)?;
        m.serialize_entry("deleted", &self.deleted)?;
        m.serialize_entry("quads", &self.quads)?;
        m.serialize_entry("generation", &self.generation_name())?;
        m.serialize_entry("bulk", &self.bulk)?;
        m.serialize_entry("exact", &self.exact)?;
        if self.reconstructed {
            m.serialize_entry("reconstructed", &true)?;
        }
        if self.unvalidated {
            m.serialize_entry("unvalidated", &true)?;
        }
        Ok(())
    }
}

/// A commit with its annotation, serialized as the commit's members plus `message` and
/// `digest` (hex) when it has them.
#[derive(Clone, Copy, Debug)]
pub struct AnnotatedCommit<'a> {
    pub commit: &'a CommitInfo,
    pub annotation: Option<&'a crate::annotations::Annotation>,
}

impl Serialize for AnnotatedCommit<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(None)?;
        self.commit.serialize_fields(&mut m)?;
        if let Some(a) = self.annotation {
            if let Some(msg) = &a.message {
                m.serialize_entry("message", msg.as_ref())?;
            }
            if let Some(d) = a.digest_hex() {
                m.serialize_entry("digest", &d)?;
            }
        }
        m.end()
    }
}

/// The outcome of a write: the new commit, or the unchanged head when the write had no
/// net effect.
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    pub dataset_id: uuid::Uuid,
    pub committed: bool,
    pub commit: CommitInfo,
    /// what a write guard found (write-time validation), when one ran
    pub validation: Option<std::sync::Arc<crate::guard::ValidationSummary>>,
    /// the commit's message and change digest (serialized inside `commit`)
    pub annotation: crate::annotations::Annotation,
}

impl Serialize for Receipt {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("datasetId", &self.dataset_id)?;
        m.serialize_entry("committed", &self.committed)?;
        m.serialize_entry(
            "commit",
            &AnnotatedCommit {
                commit: &self.commit,
                annotation: Some(&self.annotation),
            },
        )?;
        if let Some(v) = &self.validation {
            m.serialize_entry("validation", v.as_ref())?;
        }
        m.end()
    }
}

/// A page of the commit catalog.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitPage {
    pub commits: Vec<CommitInfo>,
    /// oldest commit whose metadata is still available
    pub first_retained: u64,
    /// false while the catalog lags the WAL after a write error
    pub complete: bool,
}

/// Which commits to list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitRange {
    /// newest first
    Latest,
    /// newest first, with `seq` below this one
    Before(u64),
    /// oldest first, with `seq` above this one
    After(u64),
}

// ------------------------------------------------------------------- time ------

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// `2026-09-30T14:03:11.482Z`
pub fn rfc3339_ms(ms: i64) -> String {
    sparkles_evidence::write::rfc3339_ms(ms)
}

/// Parse the timestamps written by [`rfc3339_ms`] (and the same form without
/// milliseconds).
pub(crate) fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || *b.last()? != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let ms = if b[19] == b'.' { num(20..23)? } else { 0 };
    // days-from-civil (Howard Hinnant)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + sec) * 1000) + ms)
}

/// Parse an RFC 3339 date-time with any offset (`Z`, `+02:00`, `-05:30`), to
/// milliseconds; digits beyond milliseconds are truncated. A space where the offset's
/// sign belongs is read as `+` (a `+` in a query string decodes to a space).
pub(crate) fn parse_rfc3339_offset(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || !matches!(b[10], b'T' | b't') || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    let (_year, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if b[13] != b':' || b[16] != b':' || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    if h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut ms = 0;
    if b[i] == b'.' {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let frac = &s[start..i.min(start + 3)];
        ms = frac.parse::<i64>().ok()? * 10i64.pow(3 - frac.len() as u32);
    }
    let offset_min = match b.get(i)? {
        b'Z' | b'z' if i + 1 == b.len() => 0,
        sign @ (b'+' | b'-' | b' ') if i + 6 == b.len() && b[i + 3] == b':' => {
            let (oh, om) = (num(i + 1..i + 3)?, num(i + 4..i + 6)?);
            let m = oh * 60 + om;
            if *sign == b'-' { -m } else { m }
        }
        _ => return None,
    };
    let z = format!("{}Z", &s[..19]);
    let base = parse_rfc3339_ms(&z)?;
    Some(base + ms - offset_min * 60_000)
}

// ------------------------------------------------------------- dataset.json ------

/// The `format` of `dataset.json` this build writes and reads. Format 2 marks the
/// first-release cutoff (spec X16 Phase 1). Format 1 is every pre-release form, which
/// this build refuses with the dump-and-reload message, and a file without the member
/// reads as format 1.
pub const DATASET_FORMAT: u32 = 2;

/// The dataset reader capabilities this build has (5: write-ahead logs with a header
/// record, see [`crate::store::wal`], 6: protected managed graphs, `managed.json`, see
/// [`crate::managed`], 7: durable source holds, `holds.json`, see [`crate::holds`], 8:
/// configuration history, see [`crate::store::managed_history`], 9: the durable job
/// ledger, see [`crate::jobs`], 10: version 2 staged prefix recovery with control-only
/// sequence tracking, see `prefixes.staged.tmp`, and 11: imported configuration history
/// origins, see [`crate::store::configuration_history`], and 12: the C26 outbox and recurring
/// jobs, 13: private analysis records, and 14: source checkpoints, see
/// [`crate::store::source_manifests`], 15: shared `partitioned` ownership, 16: cold segment
/// references, 17: binary characteristic sets, 18: BP01 column frames, 19: virtual default
/// GSPO, 20: immutable runs, and 21: the output graphs of views and their marks, see
/// [`crate::view_contract::graphs`]). Readers 1 to 4 named the pre-release
/// forms, a dataset without branches, relinked generations, framed delta vocabularies or
/// log headers, and [`OLDEST_DATASET_READER`] is the first one this build reads.
/// [`crate::formats::DATASET`] lists them.
pub const DATASET_READER: u32 = crate::view_contract::graphs::READER;

/// The reader an imported destination (clones and new-identity restores of stores with
/// activated configuration history) requires: reader 11, so releases before format 2
/// origin descriptors refuse the dataset before opening it.
pub(crate) const IMPORTED_DESTINATION_READER: u32 = 11;

/// The oldest dataset reader this build reads: every store of the first release writes
/// a log with a header record, so a `format` 2 dataset requires at least this reader.
pub const OLDEST_DATASET_READER: u32 = crate::store::wal::HEADER_READER;

/// The reader of a `dataset.json` without a `minimumReader` member, which no release
/// that writes `format` 2 produces.
fn absent_reader() -> u32 {
    1
}

/// Parse the content of a `dataset.json` under `control`. The version members are checked
/// on the raw JSON first, so that a file from a newer release whose other members changed
/// shape is refused as [`Error::Unsupported`] and not reported as damaged. When
/// `PROJECT_FIELDS` is true, unknown extensions are discarded cooperatively under
/// accounting control rather than materialized into `extra`.
fn parse_dataset_with<C: crate::budgeted::BudgetControl, const PROJECT_FIELDS: bool>(
    bytes: &[u8],
    control: &mut C,
) -> Result<(DatasetFile, u64)> {
    control.check(0)?;
    let start = control.used();
    let result = (|| {
        let raw: crate::store::cold::Loaded<serde_json::Value> =
            control.json(bytes, "dataset.json")?;
        check_dataset_value(&raw.value)?;
        let parsed: DatasetFile = if PROJECT_FIELDS {
            control.value_fields(raw.value, DATASET_FIELDS, "dataset.json")?
        } else {
            control.value(raw.value, "dataset.json")?
        };
        parsed.check_reader_contract()?;
        control.check(0)?;
        Ok((parsed, raw.charge))
    })();
    if result.is_err() {
        control.release(control.used() - start);
    }
    result
}

fn parse_dataset(bytes: &[u8]) -> Result<DatasetFile> {
    Ok(parse_dataset_with::<_, false>(bytes, &mut crate::budgeted::Unlimited)?.0)
}

/// Share version refusal with the bounded read-only decoder. This check grants
/// no profile authority and does not publish or raise any reader requirement.
fn check_dataset_value(v: &serde_json::Value) -> Result<()> {
    check_dataset_value_as(v, DATASET_READER)
}

/// [`check_dataset_value`] as a build that reads up to dataset reader `reader` applies
/// it, so tests can show what an older release does with a dataset.
pub(crate) fn check_dataset_value_as(v: &serde_json::Value, reader: u32) -> Result<()> {
    let member = |name: &str| -> Result<u64> {
        match v.get(name) {
            None | Some(serde_json::Value::Null) => Ok(1),
            Some(n) => n
                .as_u64()
                .ok_or_else(|| Error::Corrupt(format!("dataset.json: {name} is not a version"))),
        }
    };
    let format = member("format")?;
    let minimum_reader = member("minimumReader")?;
    let newer = format > u64::from(DATASET_FORMAT) || minimum_reader > u64::from(reader);
    let older =
        format < u64::from(DATASET_FORMAT) || minimum_reader < u64::from(OLDEST_DATASET_READER);
    if !newer && !older {
        return Ok(());
    }
    let written_by = v
        .get("writtenBy")
        .and_then(|w| w.as_str())
        // A damaged header must not format an unbounded native string.
        .filter(|value| value.len() <= 256);
    let by = written_by
        .map(|v| format!(", written by Sparkles {v}"))
        .unwrap_or_default();
    let head = format!(
        "dataset.json{by} has format {format} and requires reader {minimum_reader}; Sparkles {} reads format {DATASET_FORMAT} with readers {OLDEST_DATASET_READER} to {reader}",
        crate::formats::SPARKLES_VERSION,
    );
    // A file that is newer in one member and older in the other was written by no
    // release, and the newer release is the one to ask about it.
    if newer {
        return Err(Error::Unsupported(format!(
            "{head}. It was written by a newer release: open it with that release or a later one"
        )));
    }
    Err(Error::Unsupported(format!(
        "{head}. {}",
        crate::formats::dump_and_reload(written_by)
    )))
}

/// Decode the dataset identity and version contract under `control`. Under
/// [`crate::budgeted::Unlimited`], all accounting and chunking compile away.
pub(crate) fn read_dataset_file_with<C: crate::budgeted::BudgetControl>(
    root: &Path,
    control: &mut C,
) -> Result<Option<uuid::Uuid>> {
    let start = control.used();
    control.charge(
        (root.as_os_str().len() as u64)
            .saturating_mul(2)
            .saturating_add(128),
    )?;
    let result = (|| {
        let bytes = match control.read_file(&root.join("dataset.json")) {
            Ok(bytes) => bytes,
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let (id, _, _) = dataset_identity_reader_and_history_with(&bytes, control)?;
        control.drop_vec(bytes);
        control.check(0)?;
        Ok(Some(id))
    })();
    // Closure-owned paths, parser scratch and containers have dropped even on
    // interruption or version refusal. Only a scalar UUID escapes this scope.
    control.release(control.used() - start);
    result.and_then(|value| {
        control.check(0)?;
        Ok(value)
    })
}

pub(crate) fn dataset_identity_reader_and_history_with<C: crate::budgeted::BudgetControl>(
    bytes: &[u8],
    control: &mut C,
) -> Result<(uuid::Uuid, u32, ConfigurationHistoryRequirement)> {
    let (parsed, charge) = parse_dataset_with::<_, true>(bytes, control)?;
    let identity = (
        parsed.id,
        parsed.minimum_reader,
        parsed.configuration_history(),
    );
    drop(parsed);
    control.release(charge);
    control.check(0)?;
    Ok(identity)
}

/// Exercise the actual closed scalar reader with caller-attributed allocation
/// instrumentation. This returns no source, access or managed-admission authority.
#[doc(hidden)]
#[cfg(feature = "failpoints")]
pub fn read_dataset_identity_limited_for_test(
    root: &Path,
    options: &crate::history::HistoryOptions,
    max_memory_bytes: u64,
) -> Result<Option<uuid::Uuid>> {
    let mut budget = crate::store::cold::ColdBudget::new(crate::history::ReadLimit {
        options,
        memory: Some(max_memory_bytes),
        held: 0,
    })?;
    read_dataset_file_with(root, &mut budget)
}

/// The versions `<root>/dataset.json` records, if it exists and this build reads it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetVersions {
    pub format: u32,
    pub minimum_reader: u32,
    /// the release that last opened the database for writing, when one recorded it
    pub written_by: Option<String>,
}

/// Read the version barrier from authenticated backup bytes before restore.
#[doc(hidden)]
pub fn captured_dataset_reader(bytes: &[u8]) -> Result<u32> {
    Ok(dataset_identity_reader_and_history_with(bytes, &mut crate::budgeted::Unlimited)?.1)
}

/// The versions of `<root>/dataset.json` (`None` without one).
pub fn read_dataset_versions(root: &Path) -> Result<Option<DatasetVersions>> {
    Ok(read_dataset(root)?.map(|f| DatasetVersions {
        format: f.format,
        minimum_reader: f.minimum_reader,
        written_by: f.written_by,
    }))
}

/// Whether the identity file itself requires configuration history or an imported origin.
pub(crate) fn dataset_configuration_history(
    root: &Path,
) -> Result<ConfigurationHistoryRequirement> {
    Ok(
        read_dataset(root)?.map_or(ConfigurationHistoryRequirement::None, |file| {
            file.configuration_history()
        }),
    )
}

/// The codec gates for the whole store and for configuration history.
pub(crate) struct DatasetReaderRequirements {
    pub minimum: u32,
    pub configuration: u32,
}

pub(crate) fn dataset_reader_requirements(
    root: &Path,
) -> Result<Option<DatasetReaderRequirements>> {
    Ok(read_dataset(root)?.map(|file| DatasetReaderRequirements {
        minimum: file.minimum_reader,
        configuration: match file.configuration_requirement {
            None => file.minimum_reader,
            Some(ConfigurationHistoryRequirement::None) => OLDEST_DATASET_READER,
            Some(ConfigurationHistoryRequirement::Native) => crate::store::managed_history::READER,
            Some(ConfigurationHistoryRequirement::Imported) => IMPORTED_DESTINATION_READER,
        },
    }))
}

/// `writtenBy` of `<root>/dataset.json` without checking its reader, for messages about
/// a database this build may not read.
pub fn read_written_by(root: &Path) -> Option<String> {
    let b = std::fs::read(root.join("dataset.json")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
    v.get("writtenBy")?.as_str().map(str::to_string)
}

/// Record that this release opens the database at `root` for writing: `writtenBy`
/// becomes this release. `dataset.json` is rewritten only when it changes. Every
/// dataset this build reads already requires the reader of the files a plain store
/// creates, [`OLDEST_DATASET_READER`], so the reader stays.
pub(crate) fn note_writer(root: &Path) -> Result<()> {
    let Some(mut ds) = read_dataset(root)? else {
        return Ok(());
    };
    let version = crate::formats::SPARKLES_VERSION;
    if ds.written_by.as_deref() == Some(version) {
        return Ok(());
    }
    ds.written_by = Some(version.to_string());
    write_dataset(root, &ds)
}

/// Check compatibility without changing any database files.
pub fn check_dataset_compatibility(root: &Path) -> Result<()> {
    read_dataset(root).map(|_| ())
}

/// The bytes of a `dataset.json` with its `minimumReader` raised to at least `reader`,
/// for a copy that holds files that reader needs.
pub(crate) fn with_reader(bytes: &[u8], reader: u32) -> Result<Vec<u8>> {
    let mut ds = parse_dataset(bytes)?;
    if !ds.raise_reader(reader) {
        return Ok(bytes.to_vec());
    }
    Ok(serde_json::to_vec_pretty(&ds).unwrap())
}

pub(crate) fn require_reader(root: &Path, reader: u32) -> Result<()> {
    require_reader_with_history(root, reader, false)
}

pub(crate) fn require_reader_with_history(root: &Path, reader: u32, activated: bool) -> Result<()> {
    // Callers under different locks, such as a managed-graph enablement under the
    // writer lock and a source hold under the holds' lock, share `dataset.tmp`.
    static RAISING: parking_lot::Mutex<()> = parking_lot::const_mutex(());
    let _raising = RAISING.lock();
    let Some(mut ds) = read_dataset(root)? else {
        return Ok(());
    };
    let mut changed = ds.raise_reader(reader);
    if activated && ds.minimum_reader >= crate::jobs::DELIVERY_READER {
        changed |= ds.raise_reader(crate::store::managed_history::READER);
    }
    if changed {
        write_dataset(root, &ds)?;
    }
    Ok(())
}

// The declaration owns both the ordinary schema and the read-only projection's
// field names. A newly typed field cannot silently become an ignored extra there.
macro_rules! dataset_file {
    ($($(#[$attr:meta])* $field:ident: $ty:ty => $wire:literal),* $(,)?) => {
        #[derive(Debug, serde::Serialize, serde::Deserialize)]
        struct DatasetFile {
            $($(#[$attr])* #[serde(rename = $wire)] $field: $ty,)*
            // Ordinary readers preserve extensions on subsequent writes.
            #[serde(flatten)]
            extra: serde_json::Map<String, serde_json::Value>,
        }
        const DATASET_FIELDS: &[&str] = &[$($wire,)*];
    };
}

dataset_file! {
    format: u32 => "format",
    #[serde(default = "absent_reader")]
    minimum_reader: u32 => "minimumReader",
    #[serde(default, skip_serializing_if = "Option::is_none")]
    configuration_requirement: Option<ConfigurationHistoryRequirement> => "configurationRequirement",
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written_by: Option<String> => "writtenBy",
    id: uuid::Uuid => "id",
    created: String => "created",
    origin: String => "origin",
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forked_from: Option<ForkedFrom> => "forkedFrom",
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored_from: Option<RestoredFrom> => "restoredFrom",
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lineage: Vec<crate::replication::LineageEntry> => "lineage",
}

/// Configuration history proofs required independently of the minimum codec reader.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConfigurationHistoryRequirement {
    None,
    Native,
    Imported,
}

impl ConfigurationHistoryRequirement {
    fn from_legacy_reader(reader: u32) -> Self {
        match reader {
            crate::store::managed_history::READER => Self::Native,
            IMPORTED_DESTINATION_READER => Self::Imported,
            _ => Self::None,
        }
    }
}

impl DatasetFile {
    fn check_reader_contract(&self) -> Result<()> {
        if (self.minimum_reader >= crate::jobs::DELIVERY_READER)
            != self.configuration_requirement.is_some()
        {
            return Err(Error::Corrupt(format!(
                "dataset.json: reader {} disagrees with configurationRequirement",
                self.minimum_reader
            )));
        }
        Ok(())
    }

    fn configuration_history(&self) -> ConfigurationHistoryRequirement {
        self.configuration_requirement.unwrap_or_else(|| {
            ConfigurationHistoryRequirement::from_legacy_reader(self.minimum_reader)
        })
    }

    /// Preserve independently required proofs when a new feature raises the reader.
    fn raise_reader(&mut self, reader: u32) -> bool {
        let minimum_reader = self.minimum_reader.max(reader);
        let requirement = (minimum_reader >= crate::jobs::DELIVERY_READER).then(|| {
            self.configuration_history()
                .max(ConfigurationHistoryRequirement::from_legacy_reader(reader))
        });
        let changed =
            minimum_reader != self.minimum_reader || requirement != self.configuration_requirement;
        self.minimum_reader = minimum_reader;
        self.configuration_requirement = requirement;
        changed
    }
}

/// Where a cloned dataset came from: the source's dataset id and the commit (`seq`) of
/// the snapshot it copied. The clone is a new lineage with its own commit sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForkedFrom {
    pub id: uuid::Uuid,
    pub seq: u64,
}

/// Where a restored dataset came from (`restoredFrom` of `dataset.json` and of the
/// server's dataset info): the backup repository and backup, and the source dataset id
/// and commit (`seq`) the backup captured.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoredFrom {
    /// the repository's name on the server (or CLI configuration) that restored it
    pub repository: String,
    /// the backup's name in that repository
    pub backup: String,
    pub dataset_id: uuid::Uuid,
    pub seq: u64,
}

/// Give a closed database directory `root` a new dataset id: rewrite `dataset.json`
/// (`origin: "restore"`, `forkedFrom: forked_from`, a new `created`), the `datasetId`
/// of the current `gen-NNNN/commit.json`, and the `commits.bin` header (the UUID and the
/// header CRC). Commit metadata and sequence numbers are kept, so the next commit is
/// `forked_from.seq + 1` under `new_id`. WAL records carry no dataset id and are left
/// alone. Every rewritten file is replaced atomically and synced.
///
/// Used by restores whose identity rule mints a new id; the directory must not be open.
pub fn reidentify(root: &Path, new_id: uuid::Uuid, forked_from: ForkedFrom) -> Result<()> {
    let lineage_entry = (new_id != forked_from.id).then(|| crate::replication::LineageEntry {
        id: forked_from.id,
        end: forked_from.seq,
        promoted_ms: now_ms(),
    });
    reidentify_with_origin(root, new_id, forked_from, "restore", lineage_entry)
}

/// Reidentify a database directory with an explicit `origin` (`"restore"`, `"promote"`,
/// `"lineage"`) and optional new [`LineageEntry`](crate::replication::LineageEntry) to
/// append (or full lineage slice to install).
///
/// Idempotent: if `dataset.json` already carries `new_id`, rewrites any remaining files
/// still stamped with `forked_from.id` and ensures `dataset.json` has the lineage entry,
/// supporting crash recovery across interrupted promotions (spec F10 §6).
pub fn reidentify_with_origin(
    root: &Path,
    new_id: uuid::Uuid,
    forked_from: ForkedFrom,
    origin: &str,
    append_lineage: Option<crate::replication::LineageEntry>,
) -> Result<()> {
    reidentify_with_lineage(
        root,
        new_id,
        forked_from,
        origin,
        append_lineage.as_slice(),
        false,
    )
}

/// Reidentify a database directory, either appending `lineage_entries` or replacing the
/// lineage list when `replace_lineage` is true (used when a replica follows a promoted
/// primary's lineage).
pub(crate) fn reidentify_with_lineage(
    root: &Path,
    new_id: uuid::Uuid,
    forked_from: ForkedFrom,
    origin: &str,
    lineage_entries: &[crate::replication::LineageEntry],
    replace_lineage: bool,
) -> Result<()> {
    // a generation version that this dataset does not admit refuses before any rewrite
    crate::formats::check_configuration_versions(root)?;
    if crate::store::managed_history::activation_recorded(root)? {
        return Err(Error::Invalid(
            "activated configuration history requires reidentify_configuration_history".into(),
        ));
    }
    let mut ds = read_dataset(root)?
        .ok_or_else(|| Error::Invalid(format!("{} has no dataset.json", root.display())))?;
    let old_id = if ds.id == new_id {
        forked_from.id
    } else {
        ds.id
    };
    // every generation of the old lineage
    for e in std::fs::read_dir(root)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        let digits = name.strip_prefix("gen-").unwrap_or("");
        if !e.file_type()?.is_dir()
            || digits.is_empty()
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let path = e.path().join("commit.json");
        let b = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let mut f = parse_gen_commit_with(&path, &b, &mut crate::budgeted::Unlimited)?.value;
        if f.dataset_id == old_id {
            f.dataset_id = new_id;
            crate::store::write_atomic(&path, &serde_json::to_vec_pretty(&f).unwrap())?;
        }
    }
    // the catalog header (records carry no dataset id)
    let catalog = root.join("commits.bin");
    match std::fs::read(&catalog) {
        Ok(mut buf) => match decode_header(&buf) {
            Some((id, first)) if id == old_id => {
                buf[..REC].copy_from_slice(&encode_header(new_id, first));
                crate::store::write_atomic(&catalog, &buf)?;
            }
            Some((id, _)) if id == new_id => {}
            Some((id, _)) => {
                return Err(Error::Corrupt(format!(
                    "{}: belongs to dataset {id}, not {old_id}",
                    catalog.display()
                )));
            }
            // rebuilt from the WAL and commit.json at the next open
            None => {}
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    crate::history::reidentify_file(root, old_id, new_id)?;
    crate::annotations::reidentify(root, old_id, new_id)?;
    crate::store::reidentify_changelog_dir(root, old_id, new_id)?;
    // dataset.json last: its id is what the other files are checked against
    if replace_lineage {
        ds.lineage = lineage_entries.to_vec();
    } else {
        for entry in lineage_entries {
            if !ds.lineage.iter().any(|e| e.id == entry.id) {
                ds.lineage.push(*entry);
            }
        }
    }
    if ds.id != new_id {
        ds.id = new_id;
        ds.origin = origin.to_string();
        ds.created = rfc3339_ms(now_ms());
        ds.forked_from = Some(forked_from);
    }
    write_dataset(root, &ds)?;
    crate::store::sync_dir(root)
}

/// Reidentify a closed, already-validated, single-generation standalone restored
/// database directory whose configuration history is activated: preserve the
/// source's provenance under `evidence-history/imports/`, establish a new
/// destination configuration-history root and format 2
/// `evidence-history/origin.json`, and rewrite its primary identity files under
/// `new_id`. Refuses directories with extra generations or branch-table state.
pub fn reidentify_configuration_history(
    root: &Path,
    new_id: uuid::Uuid,
    forked_from: ForkedFrom,
    control: &crate::task::Control,
) -> Result<()> {
    crate::store::configuration_history::reidentify_activated_dir(
        root,
        new_id,
        forked_from,
        control,
    )
}

/// Preserve the blank-node ordinal space of a standalone branch restore.
pub fn reserve_branch_ordinals(root: &Path, id: uuid::Uuid, next: u64) -> Result<()> {
    crate::store::write_initial_table(root, id, next)
}

/// `restoredFrom` of `<root>/dataset.json`, if the database was restored from a backup.
pub fn read_restored_from(root: &Path) -> Result<Option<RestoredFrom>> {
    Ok(read_dataset(root)?.and_then(|f| f.restored_from))
}

/// Record in `<root>/dataset.json` (replaced atomically) the backup a restored database
/// was made from. The directory must not be open.
pub fn set_restored_from(root: &Path, from: &RestoredFrom) -> Result<()> {
    let mut ds = read_dataset(root)?
        .ok_or_else(|| Error::Invalid(format!("{} has no dataset.json", root.display())))?;
    ds.restored_from = Some(from.clone());
    write_dataset(root, &ds)
}

fn read_dataset(root: &Path) -> Result<Option<DatasetFile>> {
    match std::fs::read(root.join("dataset.json")) {
        Ok(b) => parse_dataset(&b).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write_dataset(root: &Path, ds: &DatasetFile) -> Result<()> {
    crate::store::write_atomic(
        &root.join("dataset.json"),
        &serde_json::to_vec_pretty(ds).unwrap(),
    )
}

/// Pure receiving-owned metadata for an unpublished imported destination. The
/// closed producer separately supplies its genuine old owner and selected data
/// sequence. These bytes grant no Store/source/replay or current permission.
/// The destination records [`IMPORTED_DESTINATION_READER`] to require support for
/// its published origin descriptor and imported history closure.
pub(crate) fn reidentified_dataset_bytes(
    bytes: &[u8],
    old: uuid::Uuid,
    new: uuid::Uuid,
    seq: u64,
    created_ms: i64,
    preparation: &crate::access::Preparation,
) -> Result<crate::store::managed_history::Bytes> {
    use crate::store::{cold::ColdBudget, managed_history};
    preparation.check()?;
    if old.is_nil() || new.is_nil() {
        return Err(Error::invalid(
            "dataset identity transformation has a nil owner",
        ));
    }
    if bytes.len() > managed_history::MAX_BYTES {
        return Err(preparation.exhausted());
    }
    // Fixed replacement strings and encoder scratch precede all mutation/copy.
    let _scratch = preparation.reserve(8192)?;
    let allowance = preparation.room();
    let mut held = preparation.reserve(allowance)?;
    let options = crate::history::HistoryOptions {
        cancel: Some(preparation.control().cancel.flag()),
        deadline: preparation.control().deadline,
    };
    let mut budget = ColdBudget::new(crate::history::ReadLimit {
        options: &options,
        memory: Some(allowance),
        held: 0,
    })?;
    let raw: crate::store::cold::Loaded<serde_json::Value> = budget.json(bytes)?;
    check_dataset_value(&raw.value)?;
    // Keep additive original fields. The scalar-only identity helper omits
    // extensions intentionally, so it is not used to rewrite this document.
    let mut file: DatasetFile = budget.value(raw.value)?;
    file.check_reader_contract()?;
    if file.id != old {
        return Err(Error::Corrupt(
            "original dataset belongs to another logical source".into(),
        ));
    }
    file.id = new;
    file.origin = "restore".to_owned();
    file.created = rfc3339_ms(created_ms);
    file.forked_from = Some(ForkedFrom { id: old, seq });
    file.written_by = Some(crate::formats::SPARKLES_VERSION.to_owned());
    file.raise_reader(IMPORTED_DESTINATION_READER);
    held.release_to(budget.used());
    preparation.check()?;
    managed_history::encode_pretty(&file, preparation)
}

/// `lineage` of `<root>/dataset.json` (spec F10 §4.7).
pub fn read_dataset_lineage(root: &Path) -> Result<Vec<crate::replication::LineageEntry>> {
    Ok(read_dataset(root)?.map_or_else(Vec::new, |f| f.lineage))
}

/// `forkedFrom` of `<root>/dataset.json`, if the database is a clone.
pub(crate) fn read_forked_from(root: &Path) -> Result<Option<ForkedFrom>> {
    Ok(read_dataset(root)?.and_then(|f| f.forked_from))
}

/// `dataset.json` of a clone.
pub(crate) fn clone_dataset_file_bytes(
    id: uuid::Uuid,
    created_ms: i64,
    from: ForkedFrom,
) -> Vec<u8> {
    serde_json::to_vec_pretty(&DatasetFile {
        format: DATASET_FORMAT,
        minimum_reader: OLDEST_DATASET_READER,
        configuration_requirement: None,
        written_by: Some(crate::formats::SPARKLES_VERSION.to_string()),
        id,
        created: rfc3339_ms(created_ms),
        origin: "clone".to_string(),
        forked_from: Some(from),
        restored_from: None,
        lineage: Vec::new(),
        extra: Default::default(),
    })
    .unwrap()
}

/// The dataset id of `dataset.json`'s content.
pub(crate) fn dataset_id_of(bytes: &[u8]) -> Result<uuid::Uuid> {
    Ok(parse_dataset(bytes)?.id)
}

/// When `<root>/dataset.json` says the dataset was created (milliseconds since the
/// epoch), if it can be read.
pub(crate) fn read_dataset_created(root: Option<&Path>) -> Option<i64> {
    read_dataset(root?)
        .ok()
        .flatten()
        .and_then(|f| parse_rfc3339_ms(&f.created))
}

/// `<root>/dataset.json`: the dataset id, if the database has one yet.
pub(crate) fn read_dataset_file(root: &Path) -> Result<Option<uuid::Uuid>> {
    read_dataset_file_with(root, &mut crate::budgeted::Unlimited)
}

pub(crate) fn dataset_file_bytes(id: uuid::Uuid, origin: &str, created_ms: i64) -> Vec<u8> {
    serde_json::to_vec_pretty(&DatasetFile {
        format: DATASET_FORMAT,
        minimum_reader: OLDEST_DATASET_READER,
        configuration_requirement: None,
        written_by: Some(crate::formats::SPARKLES_VERSION.to_string()),
        id,
        created: rfc3339_ms(created_ms),
        origin: origin.to_string(),
        forked_from: None,
        restored_from: None,
        lineage: Vec::new(),
        extra: Default::default(),
    })
    .unwrap()
}

// ---------------------------------------------------------- gen/commit.json ------

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenCommitFile {
    format: u32,
    dataset_id: uuid::Uuid,
    base_seq: u64,
    /// `create`, `baseline`, `bulk`, `compaction` or `clone`
    origin: String,
    commit: CommitJson,
    /// The configuration history binding of the generation's base
    /// ([`crate::history::ConfigurationBinding`]). Absent in the files of a store
    /// without configuration history, which reads as the legacy unbound binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    configuration_binding: Option<crate::history::ConfigurationBinding>,
    /// Members this build does not know, added by a later release under the additive
    /// rule of X12 section 4.3. They are kept when the file is rewritten.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CommitJson {
    seq: u64,
    timestamp: String,
    kind: String,
    inserted: u64,
    deleted: u64,
    quads: u64,
    generation: String,
    bulk: bool,
    exact: bool,
    #[serde(default)]
    reconstructed: bool,
    /// absent in files written before the flag existed: assume the default graph changed
    #[serde(default = "yes")]
    default_graph: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unvalidated: bool,
    /// members a later release added, kept on rewrite (see [`GenCommitFile`])
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

fn yes() -> bool {
    true
}

pub(crate) fn gen_commit_bytes(dataset_id: uuid::Uuid, origin: &str, c: &CommitInfo) -> Vec<u8> {
    serde_json::to_vec_pretty(&gen_commit_file(dataset_id, origin, c)).unwrap()
}

fn gen_commit_file(dataset_id: uuid::Uuid, origin: &str, c: &CommitInfo) -> GenCommitFile {
    GenCommitFile {
        format: 1,
        dataset_id,
        base_seq: c.seq,
        origin: origin.to_string(),
        configuration_binding: None,
        extra: Default::default(),
        commit: CommitJson {
            seq: c.seq,
            timestamp: c.timestamp(),
            kind: c.kind.name().to_string(),
            inserted: c.inserted,
            deleted: c.deleted,
            quads: c.quads,
            generation: c.generation_name(),
            bulk: c.bulk,
            exact: c.exact,
            reconstructed: c.reconstructed,
            default_graph: c.default_graph,
            unvalidated: c.unvalidated,
            extra: Default::default(),
        },
    }
}

/// A generation's `commit.json`: format 2 with `binding` in a store whose
/// configuration history is activated, and the format 1 that older releases
/// read in any other store.
pub(crate) fn gen_commit_bytes_for(
    dataset_id: uuid::Uuid,
    origin: &str,
    c: &CommitInfo,
    activated: bool,
    binding: crate::history::ConfigurationBinding,
) -> Vec<u8> {
    if activated {
        gen_commit_bytes_with_binding(dataset_id, origin, c, binding)
    } else {
        gen_commit_bytes(dataset_id, origin, c)
    }
}

pub(crate) fn gen_commit_bytes_with_binding(
    dataset_id: uuid::Uuid,
    origin: &str,
    c: &CommitInfo,
    binding: crate::history::ConfigurationBinding,
) -> Vec<u8> {
    let mut file = gen_commit_file(dataset_id, origin, c);
    file.format = 2;
    file.configuration_binding = Some(binding);
    serde_json::to_vec_pretty(&file).expect("generation commit serializes")
}

/// The commit a generation's base index holds, from `gen-NNNN/commit.json`, with the
/// dataset id and the file's origin (`create`, `baseline`, `bulk`, `compaction`).
pub(crate) fn read_gen_commit(dir: &Path) -> Result<Option<(uuid::Uuid, CommitInfo, String)>> {
    Ok(read_gen_commit_full(dir)?
        .map(|physical| (physical.dataset_id, physical.commit, physical.origin)))
}

pub(crate) fn read_gen_commit_full(dir: &Path) -> Result<Option<RetainedGenerationCommit>> {
    Ok(read_gen_commit_with(dir, &mut crate::budgeted::Unlimited)?.map(|loaded| loaded.value))
}

/// Physical generation identity decoded without opening or recovering a Store.
/// This is historical metadata, not a managed-admission or authenticity token.
pub(crate) struct RetainedGenerationCommit {
    pub(crate) dataset_id: uuid::Uuid,
    pub(crate) commit: CommitInfo,
    pub(crate) origin: String,
    pub(crate) configuration: crate::history::ConfigurationBinding,
}

fn decode_gen_commit_file(f: GenCommitFile, path: &Path) -> Result<RetainedGenerationCommit> {
    let bad = |m: &str| Error::Corrupt(format!("{}: {m}", path.display()));
    let c = f.commit;
    Ok(RetainedGenerationCommit {
        dataset_id: f.dataset_id,
        commit: CommitInfo {
            seq: c.seq,
            timestamp_ms: parse_rfc3339_ms(&c.timestamp).ok_or_else(|| bad("timestamp"))?,
            kind: CommitKind::from_name(&c.kind).unwrap_or(CommitKind::Unknown),
            inserted: c.inserted,
            deleted: c.deleted,
            quads: c.quads,
            generation: generation_number(&c.generation),
            bulk: c.bulk,
            exact: c.exact,
            reconstructed: c.reconstructed,
            default_graph: c.default_graph,
            unvalidated: c.unvalidated,
        },
        origin: f.origin,
        configuration: f.configuration_binding.unwrap_or_default(),
    })
}

pub(crate) fn read_gen_commit_with<C: crate::budgeted::BudgetControl>(
    dir: &Path,
    control: &mut C,
) -> Result<Option<crate::store::cold::Loaded<RetainedGenerationCommit>>> {
    let start = control.used();
    let result = (|| {
        let path = dir.join("commit.json");
        let bytes = match control.read_file(&path) {
            Ok(bytes) => bytes,
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                control.check(0)?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let decoded = decode_gen_commit_bytes_with(&path, &bytes, control)?;
        control.drop_vec(bytes);
        Ok(Some(decoded))
    })();
    if result.is_err() {
        control.release(control.used() - start);
    }
    result
}

/// Decode the generation commit codec from borrowed bytes under `control`. The
/// path labels diagnostics only; this never opens or recovers a source. A caller
/// retains its input owner/charge until this call returns.
pub(crate) fn decode_gen_commit_bytes_with<C: crate::budgeted::BudgetControl>(
    path: &Path,
    bytes: &[u8],
    control: &mut C,
) -> Result<crate::store::cold::Loaded<RetainedGenerationCommit>> {
    let start = control.used();
    let result = (|| {
        let parsed = parse_gen_commit_with(path, bytes, control)?;
        let value = decode_gen_commit_file(parsed.value, path)?;
        let charge = if C::ACCOUNTS {
            let charge = std::mem::size_of::<RetainedGenerationCommit>() as u64
                + value.origin.capacity() as u64;
            if charge > parsed.charge {
                control.charge(charge - parsed.charge)?;
            } else {
                control.release(parsed.charge - charge);
            }
            charge
        } else {
            0
        };
        control.check(0)?;
        Ok(crate::store::cold::Loaded { value, charge })
    })();
    if result.is_err() {
        // Only this decoder's temporaries dropped; caller-held input survives.
        control.release(control.used() - start);
    }
    result
}

/// Parse `gen-NNNN/commit.json` under `control`, refusing a `format` this build does not
/// read before interpreting the payload schema.
fn parse_gen_commit_with<C: crate::budgeted::BudgetControl>(
    path: &Path,
    bytes: &[u8],
    control: &mut C,
) -> Result<crate::store::cold::Loaded<GenCommitFile>> {
    let parsed: crate::store::cold::Loaded<serde_json::Value> =
        control.json(bytes, path.display())?;
    check_gen_commit_value(path, &parsed.value)?;
    let file: GenCommitFile = control.value(parsed.value, path.display())?;
    check_gen_binding(path, &file, bytes)?;
    Ok(crate::store::cold::Loaded {
        value: file,
        charge: parsed.charge,
    })
}

/// Pure small-document transformation for a genuine closed import producer.
/// Preserve every original field, including additive legacy fields and strict
/// framing, while changing only the logical owner and native-binding tag. This
/// codec alone supplies no physical source, publication or import authority.
pub(crate) fn reidentified_generation_bytes(
    bytes: &[u8],
    old: uuid::Uuid,
    new: uuid::Uuid,
    preparation: &crate::access::Preparation,
) -> Result<crate::store::managed_history::Bytes> {
    Ok(reidentified_generation_bytes_with_base(bytes, old, new, preparation)?.1)
}

/// Like [`reidentified_generation_bytes`], additionally returning the parsed
/// base commit sequence from the same single controlled parse.
pub(crate) fn reidentified_generation_bytes_with_base(
    bytes: &[u8],
    old: uuid::Uuid,
    new: uuid::Uuid,
    preparation: &crate::access::Preparation,
) -> Result<(u64, crate::store::managed_history::Bytes)> {
    use crate::store::{cold::ColdBudget, managed_history};
    preparation.check()?;
    if old.is_nil() || new.is_nil() {
        return Err(Error::invalid(
            "generation identity transformation has a nil owner",
        ));
    }
    if bytes.len() > managed_history::MAX_BYTES {
        return Err(preparation.exhausted());
    }
    let _canonical = preparation.reserve(
        (bytes.len() as u64)
            .checked_mul(2)
            .and_then(|n| n.checked_add(4096))
            .ok_or_else(|| preparation.exhausted())?,
    )?;
    let allowance = preparation.room();
    let mut held = preparation.reserve(allowance)?;
    let options = crate::history::HistoryOptions {
        cancel: Some(preparation.control().cancel.flag()),
        deadline: preparation.control().deadline,
    };
    let mut budget = ColdBudget::new(crate::history::ReadLimit {
        options: &options,
        memory: Some(allowance),
        held: 0,
    })?;
    let label = Path::new("original-import/commit.json");
    let mut file = parse_gen_commit_with(label, bytes, &mut budget)?.value;
    if parse_rfc3339_ms(&file.commit.timestamp).is_none() {
        return Err(Error::Corrupt(format!("{}: timestamp", label.display())));
    }
    if file.dataset_id != old {
        return Err(Error::Corrupt(
            "original generation belongs to another physical source".into(),
        ));
    }
    let base_seq = file.commit.seq;
    if let Some(binding) = &mut file.configuration_binding {
        let publisher = binding
            .configuration()
            .map_or(old, |identity| identity.dataset_id());
        binding.validate(publisher)?;
        if let crate::history::ConfigurationBinding::Known { configuration } = *binding {
            *binding = crate::history::ConfigurationBinding::ImportedUnbound {
                source: configuration,
            };
        }
    }
    file.dataset_id = new;
    held.release_to(budget.used());
    preparation.check()?;
    Ok((
        base_seq,
        managed_history::encode_pretty(&file, preparation)?,
    ))
}

/// Rewrite only an already validated captured catalog header. The producer
/// streams the unchanged record suffix from its same retained descriptor.
pub(crate) fn reidentified_catalog_header(
    header: &[u8; REC],
    old: uuid::Uuid,
    new: uuid::Uuid,
) -> Result<[u8; REC]> {
    if &header[..8] == MAGIC && header[8..12] != 1u32.to_le_bytes() {
        return Err(Error::Unsupported(
            "original catalog header has an unknown format".into(),
        ));
    }
    let (owner, first) = decode_header(header)
        .ok_or_else(|| Error::Corrupt("original catalog header is invalid".into()))?;
    if old.is_nil() || new.is_nil() || owner != old {
        return Err(Error::Corrupt(
            "original catalog belongs to another source".into(),
        ));
    }
    Ok(encode_header(new, first))
}

fn check_gen_binding(path: &Path, file: &GenCommitFile, bytes: &[u8]) -> Result<()> {
    if file.format == 1 {
        if file.configuration_binding.is_some() {
            return Err(Error::Corrupt(format!(
                "{}: a legacy generation cannot certify configuration",
                path.display()
            )));
        }
        return Ok(());
    }
    // The new authority document has a small closed schema. Bound before an
    // independent canonical copy, including on the controlled historical path.
    if bytes.len() > 16 << 10
        || file.base_seq != file.commit.seq
        || file.configuration_binding.is_none()
        || !file.extra.is_empty()
        || !file.commit.extra.is_empty()
        || file.origin.len() > 128
        || file.commit.kind.len() > 64
        || file.commit.generation.len() > 64
        || file.commit.timestamp.len() > 64
        || serde_json::to_vec_pretty(file)
            .map_err(|_| Error::Corrupt("generation metadata does not encode".into()))?
            != bytes
    {
        return Err(Error::Corrupt(format!(
            "{}: invalid canonical generation configuration binding",
            path.display()
        )));
    }
    Ok(())
}

/// A recognizable future version is refused before interpreting the supported
/// payload schema, which a newer writer is allowed to change.
fn check_gen_commit_value(path: &Path, value: &serde_json::Value) -> Result<()> {
    let format = value
        .get("format")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| Error::Corrupt(format!("{}: format is not a version", path.display())))?;
    if !crate::formats::GENERATION_COMMIT.reads(format as u32) || format > u32::MAX as u64 {
        return Err(Error::Unsupported(format!(
            "{} has format {}; this release reads formats 1 and 2",
            path.display(),
            format
        )));
    }

    Ok(())
}

// ----------------------------------------------------------------- catalog ------

const MAGIC: &[u8; 8] = b"SPKCMTS\0";
pub(crate) const REC: usize = 64;

/// The CRC-32 of `parts` in order, as the write-ahead log and the control log use it.
pub(crate) fn crc32_of(parts: &[&[u8]]) -> u32 {
    crc32(parts)
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = flate2::Crc::new();
    for p in parts {
        c.update(p);
    }
    c.sum()
}

fn encode_record(c: &CommitInfo) -> [u8; REC] {
    let mut r = [0u8; REC];
    r[0..8].copy_from_slice(&c.seq.to_le_bytes());
    r[8..16].copy_from_slice(&c.timestamp_ms.to_le_bytes());
    r[16..24].copy_from_slice(&c.inserted.to_le_bytes());
    r[24..32].copy_from_slice(&c.deleted.to_le_bytes());
    r[32..40].copy_from_slice(&c.quads.to_le_bytes());
    r[40..44].copy_from_slice(&c.generation.to_le_bytes());
    r[44] = c.kind.code();
    // bit 3 is set when the default graph is known to be unchanged, so records written
    // before the flag existed read as "may have changed it"
    r[45] = c.exact as u8
        | (c.bulk as u8) << 1
        | (c.reconstructed as u8) << 2
        | (!c.default_graph as u8) << 3
        | (c.unvalidated as u8) << 4;
    let crc = crc32(&[&r[..60]]);
    r[60..64].copy_from_slice(&crc.to_le_bytes());
    r
}

pub(crate) fn decode_record(r: &[u8]) -> Option<CommitInfo> {
    let crc = u32::from_le_bytes(r[60..64].try_into().unwrap());
    if crc != crc32(&[&r[..60]]) {
        return None;
    }
    let u = |i: usize| u64::from_le_bytes(r[i..i + 8].try_into().unwrap());
    Some(CommitInfo {
        seq: u(0),
        timestamp_ms: u(8) as i64,
        inserted: u(16),
        deleted: u(24),
        quads: u(32),
        generation: u32::from_le_bytes(r[40..44].try_into().unwrap()),
        kind: CommitKind::from_code(r[44]),
        exact: r[45] & 1 != 0,
        bulk: r[45] & 2 != 0,
        reconstructed: r[45] & 4 != 0,
        default_graph: r[45] & 8 == 0,
        unvalidated: r[45] & 16 != 0,
    })
}

fn encode_header(id: uuid::Uuid, first_seq: u64) -> [u8; REC] {
    let mut h = [0u8; REC];
    h[0..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&1u32.to_le_bytes());
    h[12..16].copy_from_slice(&(REC as u32).to_le_bytes());
    h[16..32].copy_from_slice(id.as_bytes());
    h[32..40].copy_from_slice(&first_seq.to_le_bytes());
    let crc = crc32(&[&h[..60]]);
    h[60..64].copy_from_slice(&crc.to_le_bytes());
    h
}

/// `(dataset id, first seq)` of a valid header.
pub(crate) fn decode_header(h: &[u8]) -> Option<(uuid::Uuid, u64)> {
    (h.len() >= REC
        && &h[0..8] == MAGIC
        && h[8..12] == 1u32.to_le_bytes()
        && h[12..16] == (REC as u32).to_le_bytes()
        && u32::from_le_bytes(h[60..64].try_into().unwrap()) == crc32(&[&h[..60]]))
    .then(|| {
        (
            uuid::Uuid::from_bytes(h[16..32].try_into().unwrap()),
            u64::from_le_bytes(h[32..40].try_into().unwrap()),
        )
    })
}

/// Read the valid, consecutive records of a catalog file without modifying it (used by
/// lock-free readers such as `sparkles log` and by [`Catalog::open`] before
/// reconciliation). Returns [`Error::Unsupported`] when the file begins with `MAGIC`
/// followed by a future format version (`> 1`), even for a 12-byte truncated header,
/// so reconciliation never overwrites a future catalog. A zero version or bad version-1
/// header returns `Ok(None)`.
pub fn read_catalog(path: &Path) -> Result<Option<(uuid::Uuid, Vec<CommitInfo>)>> {
    let mut out = Vec::new();
    let Some((id, _, _)) = walk_catalog_with(path, &mut crate::budgeted::Unlimited, |c, _| {
        out.push(c);
        Ok(())
    })?
    else {
        return Ok(None);
    };
    Ok(Some((id, out)))
}

/// Stream the valid consecutive prefix of a commit catalog under `control`. A caller can
/// retain only the requested commit and head instead of copying an entire catalog.
pub(crate) fn walk_catalog_with<C: crate::budgeted::BudgetControl>(
    path: &Path,
    control: &mut C,
    mut visit: impl FnMut(CommitInfo, &mut C) -> Result<()>,
) -> Result<Option<(uuid::Uuid, u64, Option<CommitInfo>)>> {
    use std::io::BufReader;
    control.check(0)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            control.check(0)?;
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let capacity = if C::ACCOUNTS {
        let cap = (control.remaining() / 8).clamp(REC as u64, 64 << 10);
        control.charge(cap)?;
        cap
    } else {
        64 << 10
    };
    let mut reader = BufReader::with_capacity(capacity as usize, file);
    let result = (|| {
        let mut record = [0; REC];
        match reader.read_exact(&mut record[..12]) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        control.check(0)?;
        // A known primary-file magic with a future version must refuse before
        // any valid-prefix/reconciliation path can treat it as a missing catalog.
        // Under `!C::ACCOUNTS`, `version == 0` stays reconcilable (`Ok(None)`) so
        // `Catalog::open` can recover from torn or zero-filled header writes, while
        // read-only controlled decoding (`C::ACCOUNTS`) refuses any unknown version.
        if &record[..8] == MAGIC {
            let version = u32::from_le_bytes(record[8..12].try_into().unwrap());
            if C::ACCOUNTS || version > 1 {
                crate::formats::COMMITS.check("retained commit catalog", version, None)?;
            }
        }
        match reader.read_exact(&mut record[12..]) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        control.check(0)?;
        let Some((id, first)) = decode_header(&record) else {
            return Ok(None);
        };
        let mut last = None;
        let mut offset = 0u64;
        loop {
            control.check(0)?;
            match reader.read_exact(&mut record) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => return Err(error.into()),
            }
            let Some(commit) = decode_record(&record) else {
                break;
            };
            if first.checked_add(offset) != Some(commit.seq) {
                break;
            }
            visit(commit, control)?;
            last = Some(commit);
            let Some(next) = offset.checked_add(1) else {
                break;
            };
            offset = next;
        }
        control.check(0)?;
        Ok(Some((id, first, last)))
    })();
    drop(reader);
    if C::ACCOUNTS {
        control.release(capacity);
    }
    result.and_then(|value| {
        control.check(0)?;
        Ok(value)
    })
}

/// Scalar result shared by writable recovery and the bounded retained-origin
/// reader. Only the writer may set a file aside or append missing records.
pub(crate) struct CatalogPrefix {
    pub(crate) first: u64,
    pub(crate) restart: bool,
    pub(crate) add_base: bool,
}

pub(crate) fn catalog_prefix(first: u64, last: Option<u64>, base: u64) -> CatalogPrefix {
    let restart = match last {
        None => first != base,
        Some(last) => last.saturating_add(1) < base,
    };
    CatalogPrefix {
        first: if restart { base } else { first },
        restart,
        add_base: last.is_none_or(|seq| seq < base),
    }
}

/// Existing records win over replay, and replay cannot undo prefix pruning.
pub(crate) fn missing_tail(first: u64, last: Option<u64>, seq: u64) -> bool {
    seq >= first && last.is_none_or(|last| seq > last)
}

/// The commit catalog: every retained commit record, in memory, backed by `commits.bin`
/// for persistent stores and bounded to the newest `ring` entries for in-memory ones.
pub(crate) struct Catalog {
    path: Option<PathBuf>,
    file: Option<File>,
    /// seq of `records[0]`
    first: u64,
    records: std::collections::VecDeque<CommitInfo>,
    /// records not yet written to the file after a write error
    pending: Vec<CommitInfo>,
    ring: Option<usize>,
    /// the newest commit that may have changed the default graph: exact while the
    /// records reach back to it, otherwise the commit before the first record
    last_default: u64,
    /// Retained commits that can break source provenance, in sequence order.
    provenance_breaks: std::collections::VecDeque<u64>,
    /// test hook: appends to the file fail
    #[cfg(any(test, feature = "failpoints"))]
    pub(crate) fail_writes: bool,
}

pub(crate) fn breaks_provenance(commit: &CommitInfo) -> bool {
    commit.reconstructed
        || matches!(
            commit.kind,
            CommitKind::Merge | CommitKind::CherryPick | CommitKind::Revert
        )
}

impl Catalog {
    pub fn memory(root: CommitInfo, ring: usize) -> Catalog {
        Catalog {
            path: None,
            file: None,
            first: root.seq,
            records: [root].into(),
            pending: Vec::new(),
            ring: Some(ring.max(1)),
            last_default: root.seq,
            provenance_breaks: breaks_provenance(&root)
                .then_some(root.seq)
                .into_iter()
                .collect(),
            #[cfg(any(test, feature = "failpoints"))]
            fail_writes: false,
        }
    }

    /// Open `commits.bin` and reconcile it with the commits established by the
    /// generation and the WAL: `base` (the generation's commit) and `replayed` (WAL
    /// commits after it, in order). Records beyond the head are dropped, missing ones are
    /// appended; if the file cannot supply history up to `base`, a new one starts at
    /// `base` (the old file is kept aside). A recognized primary header with a future
    /// version (`> 1`) is refused with [`Error::Unsupported`] before reconciliation.
    #[cfg(test)]
    pub fn open(
        path: &Path,
        dataset_id: uuid::Uuid,
        base: CommitInfo,
        replayed: &[CommitInfo],
    ) -> Result<Catalog> {
        let existing = read_catalog(path)?;
        Self::open_with_existing(path, dataset_id, base, replayed, existing)
    }

    /// Reconcile `commits.bin` reusing an already-validated `read_catalog(path)` result
    /// so callers that inspect catalog durability evidence before WAL repair avoid a
    /// duplicate full catalog scan on healthy opens.
    pub(crate) fn open_with_existing(
        path: &Path,
        dataset_id: uuid::Uuid,
        base: CommitInfo,
        replayed: &[CommitInfo],
        existing: Option<(uuid::Uuid, Vec<CommitInfo>)>,
    ) -> Result<Catalog> {
        let head = replayed.last().map_or(base.seq, |c| c.seq);
        let (first, mut records) = match existing {
            Some((id, _)) if id != dataset_id => {
                return Err(Error::Corrupt(format!(
                    "{}: belongs to dataset {id}, not {dataset_id}",
                    path.display()
                )));
            }
            Some((_, recs)) => {
                let first = recs.first().map_or(base.seq, |c| c.seq);
                (first, recs)
            }
            None => (base.seq, Vec::new()),
        };
        let valid_len = records.len();
        records.retain(|c| c.seq <= head);
        let dropped = valid_len - records.len();
        if dropped > 0 {
            tracing::warn!(
                target: "sparkles::commit",
                "{}: dropped {dropped} commit records beyond the head {head}",
                path.display()
            );
        }
        let prefix = catalog_prefix(first, records.last().map(|c| c.seq), base.seq);
        let first = prefix.first;
        let mut intact = !existing_is_invalid(path)? && dropped == 0;
        if prefix.restart {
            // history between the catalog and the generation's base is gone
            if path.exists() {
                let aside = path.with_extension(format!("bin.corrupt-{}", now_ms()));
                tracing::warn!(
                    target: "sparkles::commit",
                    "{}: history before commit {} is missing; keeping the old catalog as {}",
                    path.display(),
                    base.seq,
                    aside.display()
                );
                std::fs::rename(path, aside)?;
            }
            records.clear();
            intact = false;
        }
        if prefix.add_base {
            records.push(base);
        }
        for c in replayed {
            let last = records.last().map(|l| l.seq);
            if missing_tail(first, last, c.seq)
                && last.is_none_or(|seq| seq.checked_add(1) == Some(c.seq))
            {
                records.push(*c);
            }
        }
        // the file is kept and appended to only if it is exactly the valid records read
        let mut buf = Vec::with_capacity((records.len() + 1) * REC);
        buf.extend_from_slice(&encode_header(dataset_id, first));
        for c in &records {
            buf.extend_from_slice(&encode_record(c));
        }
        let on_disk = std::fs::metadata(path).map_or(0, |m| m.len() as usize);
        if intact && on_disk == REC * (1 + valid_len) && on_disk <= buf.len() {
            if on_disk < buf.len() {
                let mut f = OpenOptions::new().append(true).open(path)?;
                f.write_all(&buf[on_disk..])?;
                f.sync_data()?;
            }
        } else {
            crate::store::write_synced(path, &buf)?;
        }
        let file = OpenOptions::new().append(true).open(path)?;
        let last_default = records
            .iter()
            .rev()
            .find(|c| c.default_graph)
            .map_or(first.saturating_sub(1), |c| c.seq);
        let provenance_breaks = records
            .iter()
            .filter(|commit| breaks_provenance(commit))
            .map(|commit| commit.seq)
            .collect();
        Ok(Catalog {
            path: Some(path.to_path_buf()),
            file: Some(file),
            first,
            records: records.into(),
            pending: Vec::new(),
            ring: None,
            last_default,
            provenance_breaks,
            #[cfg(any(test, feature = "failpoints"))]
            fail_writes: false,
        })
    }

    /// Create a new catalog file holding `root`.
    pub fn create(path: &Path, dataset_id: uuid::Uuid, root: CommitInfo) -> Result<()> {
        let mut buf = encode_header(dataset_id, root.seq).to_vec();
        buf.extend_from_slice(&encode_record(&root));
        crate::store::write_synced(path, &buf)
    }

    /// Append a durable commit, in sequence order under the catalog mutex.
    /// Publication is serialized by the writer or the opt-in prefix coordinator.
    /// A file error is logged and retried with the next append; it never fails the commit.
    /// Return the file growth on success, or `None` when a write may be partial.
    pub fn append(&mut self, c: CommitInfo) -> Option<u64> {
        if c.default_graph {
            self.last_default = c.seq;
        }
        if breaks_provenance(&c) {
            self.provenance_breaks.push_back(c.seq);
        }
        self.records.push_back(c);
        if let Some(ring) = self.ring
            && self.records.len() > ring
        {
            self.records.pop_front();
            self.first += 1;
            if self
                .provenance_breaks
                .front()
                .is_some_and(|&seq| seq < self.first)
            {
                self.provenance_breaks.pop_front();
            }
        }
        if self.file.is_some() {
            self.pending.push(c);
            let bytes = (self.pending.len() * REC) as u64;
            self.flush_pending();
            return self.pending.is_empty().then_some(bytes);
        }
        Some(0)
    }

    fn flush_pending(&mut self) {
        let Some(f) = self.file.as_mut() else {
            return;
        };
        #[cfg(any(test, feature = "failpoints"))]
        if self.fail_writes {
            tracing::error!(target: "sparkles::commit", "commit catalog: write failed (failpoint); will retry");
            return;
        }
        // The normal append already has a complete fixed-size record on
        // the stack. Only retries need to gather several records into one write.
        let write = if let [one] = self.pending.as_slice() {
            f.write_all(&encode_record(one))
        } else {
            let mut buf = Vec::with_capacity(self.pending.len() * REC);
            for c in &self.pending {
                buf.extend_from_slice(&encode_record(c));
            }
            f.write_all(&buf)
        };
        match write.and_then(|_| f.flush()) {
            Ok(()) => self.pending.clear(),
            Err(e) => tracing::error!(
                target: "sparkles::commit",
                "commit catalog {}: {e}; will retry",
                self.path.as_deref().unwrap_or(Path::new("?")).display()
            ),
        }
    }

    /// Make every record durable (before a generation's WAL is discarded).
    pub fn sync(&mut self) -> Result<()> {
        if !self.pending.is_empty() {
            self.flush_pending();
            if !self.pending.is_empty() {
                return Err(Error::Invalid(
                    "the commit catalog could not be written".into(),
                ));
            }
        }
        if let Some(f) = &self.file {
            f.sync_data()?;
        }
        Ok(())
    }

    /// Make every record and file metadata durable on disk, even when `Catalog::open`
    /// found the full record length already present in the OS page cache (P1-3).
    pub(crate) fn sync_all(&mut self) -> Result<()> {
        #[cfg(test)]
        if FAIL_NEXT_CATALOG_SYNC_ALL.with(|f| f.replace(false)) {
            return Err(Error::Invalid(
                "the commit catalog could not be synced (injected)".into(),
            ));
        }
        #[cfg(any(test, feature = "failpoints"))]
        if self.fail_writes {
            return Err(Error::Invalid(
                "the commit catalog could not be written".into(),
            ));
        }
        if !self.pending.is_empty() {
            self.flush_pending();
            if !self.pending.is_empty() {
                return Err(Error::Invalid(
                    "the commit catalog could not be written".into(),
                ));
            }
        }
        if let Some(f) = &self.file {
            f.sync_all()?;
            #[cfg(test)]
            if let Some(path) = &self.path {
                let len = f.metadata().map_or(0, |m| m.len());
                let _ = CATALOG_SYNCS.try_with(|s| s.borrow_mut().push((path.clone(), len)));
            }
        }
        Ok(())
    }

    /// Re-open the underlying catalog file handle after an atomic on-disk reidentify.
    pub(crate) fn reopen_after_reidentify(&mut self) -> Result<()> {
        if let Some(path) = &self.path {
            self.file = Some(OpenOptions::new().append(true).open(path)?);
        }
        Ok(())
    }

    /// Snapshot every retained catalog record in sequence order (for pre-switch rollback).
    pub(crate) fn snapshot_records(&self) -> Vec<CommitInfo> {
        self.records.iter().copied().collect()
    }

    /// Roll back any records beyond `max_seq` in memory and on disk (for pre-`CURRENT`
    /// failure recovery during online generation adoption).
    pub(crate) fn truncate_to(&mut self, max_seq: u64) -> Result<()> {
        self.records.retain(|c| c.seq <= max_seq);
        self.pending.retain(|c| c.seq <= max_seq);
        self.provenance_breaks.retain(|&seq| seq <= max_seq);
        self.last_default = self
            .records
            .iter()
            .rev()
            .find(|c| c.default_graph)
            .map_or(self.first.saturating_sub(1), |c| c.seq);
        if let Some(path) = &self.path {
            let target_len = ((self.records.len() + 1) * REC) as u64;
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(target_len)?;
            f.sync_data()?;
            self.file = Some(OpenOptions::new().append(true).open(path)?);
        }
        Ok(())
    }

    /// Atomically replace the catalog contents in `commits.bin` and memory with `records`
    /// (used for same-head verified generation adoption and its pre-switch rollback).
    pub(crate) fn replace_records(
        &mut self,
        dataset_id: uuid::Uuid,
        records: Vec<CommitInfo>,
    ) -> Result<()> {
        #[cfg(any(test, feature = "failpoints"))]
        if self.fail_writes {
            return Err(Error::Invalid(
                "the commit catalog could not be written".into(),
            ));
        }
        let first = records.first().map_or(0, |c| c.seq);
        if let Some(path) = &self.path {
            let mut buf = Vec::with_capacity((records.len() + 1) * REC);
            buf.extend_from_slice(&encode_header(dataset_id, first));
            for c in &records {
                buf.extend_from_slice(&encode_record(c));
            }
            crate::store::write_atomic(path, &buf)?;
            self.file = Some(OpenOptions::new().append(true).open(path)?);
        }
        self.first = first;
        self.last_default = records
            .iter()
            .rev()
            .find(|c| c.default_graph)
            .map_or(first.saturating_sub(1), |c| c.seq);
        self.provenance_breaks = records
            .iter()
            .filter(|commit| breaks_provenance(commit))
            .map(|commit| commit.seq)
            .collect();
        self.records = records.into();
        self.pending.clear();
        Ok(())
    }

    pub fn complete(&self) -> bool {
        self.pending.is_empty()
    }

    /// Write pending records (without `fsync`) and return the file's length in bytes,
    /// which then ends at the newest record. Fails with `Conflict("catalog-lagging: …")`
    /// (retryable) while the file lags the commits (after a write error). For backups,
    /// which read the file up to this length through their own handle.
    pub fn flushed_len(&mut self) -> Result<u64> {
        if self.path.is_none() {
            return Err(Error::unsupported(
                "the commit catalog of an in-memory store",
            ));
        }
        if !self.pending.is_empty() {
            self.flush_pending();
        }
        if !self.pending.is_empty() {
            return Err(Error::Conflict(format!(
                "catalog-lagging: the commit catalog lags {} commits after a write error; retry later",
                self.pending.len()
            )));
        }
        match &self.file {
            Some(f) => Ok(f.metadata()?.len()),
            None => Err(Error::unsupported("the commit catalog has no file")),
        }
    }

    /// Whether a commit after `after`, up to `at`, may have changed the default graph. A
    /// commit the catalog no longer holds counts as a change.
    pub fn default_graph_changed(&self, after: u64, at: u64) -> bool {
        self.default_graph_changed_with(after, at, &crate::budgeted::Unlimited)
            .expect("unlimited catalog read")
    }

    pub(crate) fn default_graph_changed_with<C: crate::budgeted::Control>(
        &self,
        after: u64,
        at: u64,
        control: &C,
    ) -> Result<bool> {
        if self.last_default <= after {
            return Ok(false);
        }
        if self.last_default <= at {
            return Ok(true);
        }
        for seq in after + 1..=at {
            if C::CHECKS && seq.is_multiple_of(1024) {
                control.check(0)?;
            }
            if self.get(seq).is_none_or(|c| c.default_graph) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn latest_provenance_break(&self, after: u64, through: u64) -> Option<u64> {
        if through <= after {
            return None;
        }
        if self.get(through).is_none() {
            return Some(through);
        }
        let index = self
            .provenance_breaks
            .partition_point(|&seq| seq <= through);
        let retained = index.checked_sub(1).map(|i| self.provenance_breaks[i]);
        retained
            .or_else(|| self.first.checked_sub(1))
            .filter(|&seq| seq > after)
    }

    pub fn get(&self, seq: u64) -> Option<CommitInfo> {
        let i = seq.checked_sub(self.first)?;
        self.records.get(i as usize).copied()
    }

    /// The last retained commit at or before `ms` (timestamps never decrease).
    pub fn at_time(&self, ms: i64) -> Option<CommitInfo> {
        let i = self.records.partition_point(|c| c.timestamp_ms <= ms);
        i.checked_sub(1).and_then(|i| self.records.get(i).copied())
    }

    /// The last retained commit at or before `ms` whose sequence does not exceed `max_seq`.
    pub fn at_time_up_to(&self, ms: i64, max_seq: u64) -> Option<CommitInfo> {
        let i = self
            .records
            .partition_point(|c| c.timestamp_ms <= ms && c.seq <= max_seq);
        i.checked_sub(1).and_then(|i| self.records.get(i).copied())
    }

    /// The first retained commit made at or after `ms` (timestamps never decrease).
    pub fn first_at_or_after(&self, ms: i64) -> Option<u64> {
        let i = self.records.partition_point(|c| c.timestamp_ms < ms);
        self.records.get(i).map(|c| c.seq)
    }

    /// Drop the records of the commits before `cutoff` (never the newest one). A
    /// persistent catalog is rewritten to a new file that replaces the old one
    /// atomically, so readers without the lock see either. Returns the records dropped.
    pub fn prune_before(&mut self, cutoff: u64) -> Result<u64> {
        let last = self.records.back().map_or(self.first, |c| c.seq);
        let cutoff = cutoff.min(last);
        if cutoff <= self.first {
            return Ok(0);
        }
        let n = cutoff - self.first;
        if let Some(path) = self.path.clone() {
            self.flush_pending();
            if !self.pending.is_empty() {
                return Err(Error::Invalid(
                    "the commit catalog could not be written".into(),
                ));
            }
            let mut f = OpenOptions::new().read(true).open(&path)?;
            let mut h = [0u8; REC];
            f.read_exact(&mut h)?;
            let Some((id, _)) = decode_header(&h) else {
                return Err(Error::Corrupt(format!(
                    "{}: the header is damaged",
                    path.display()
                )));
            };
            let mut buf = Vec::with_capacity((self.records.len() - n as usize + 1) * REC);
            buf.extend_from_slice(&encode_header(id, cutoff));
            for c in self.records.iter().skip(n as usize) {
                buf.extend_from_slice(&encode_record(c));
            }
            crate::store::write_atomic(&path, &buf)?;
            self.file = Some(OpenOptions::new().append(true).open(&path)?);
        }
        self.records.drain(..n as usize);
        let breaks = self.provenance_breaks.partition_point(|&seq| seq < cutoff);
        self.provenance_breaks.drain(..breaks);
        self.first = cutoff;
        Ok(n)
    }

    /// The first retained record.
    pub fn first(&self) -> Option<CommitInfo> {
        self.records.front().copied()
    }

    /// The last commit made in generation `generation`, if the catalog has one.
    pub fn last_in_generation(&self, generation: u32) -> Option<u64> {
        self.records
            .iter()
            .rev()
            .find(|c| c.generation == generation)
            .map(|c| c.seq)
    }

    pub fn page(&self, range: CommitRange, limit: usize) -> CommitPage {
        let n = self.records.len();
        let idx = |seq: u64| seq.saturating_sub(self.first).min(n as u64) as usize;
        let commits: Vec<CommitInfo> = match range {
            CommitRange::Latest => self.records.iter().rev().take(limit).copied().collect(),
            CommitRange::Before(b) => self
                .records
                .range(..idx(b))
                .rev()
                .take(limit)
                .copied()
                .collect(),
            CommitRange::After(a) => {
                let start = if a < self.first { 0 } else { idx(a + 1) };
                self.records.range(start..).take(limit).copied().collect()
            }
        };
        CommitPage {
            commits,
            first_retained: self.first,
            complete: self.complete(),
        }
    }
}

/// Whether an existing catalog file has an unreadable header (to be rewritten).
fn existing_is_invalid(path: &Path) -> Result<bool> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let mut h = [0u8; REC];
    f.seek(SeekFrom::Start(0))?;
    Ok(f.read_exact(&mut h).is_err() || decode_header(&h).is_none())
}

// ------------------------------------------------------------ WAL records ------

/// Version byte of a WAL commit record carrying commit metadata.
pub(crate) const WAL_COMMIT_V2: u8 = 2;

/// The flag of byte 27 of a WAL commit record: the write bypassed write-time
/// validation. Records written before it existed have zero there.
pub(crate) const WAL_FLAG_UNVALIDATED: u8 = 1;

/// The flag of byte 27 of a WAL commit record: the commit has an annotation (a message or
/// a change digest) that was appended to `annotations.bin` without its own sync, because
/// the commit belongs to a group commit and the group's fence syncs both files. Only
/// records of such commits carry it. Replay uses it to find a commit that reached the disk
/// without its annotation (see `annotations`). Readers that predate it ignore the bit.
pub(crate) const WAL_FLAG_ANNOTATED: u8 = 2;

/// The commit seals exactly one final configuration reference data record.
pub(crate) const WAL_FLAG_CONFIGURATION: u8 = 4;

/// The commit seals one control frame in `WAL_CONTROL` records (log version 3 only).
pub(crate) const WAL_FLAG_CONTROL: u8 = 8;

/// Fill bytes 9..33 of a WAL commit record (`rec[0]` = op, `rec[1..9]` = next blank
/// node): seq, timestamp, kind, version, flags (byte 27) and a CRC over the
/// transaction's data records followed by bytes 0..29 of this record. Byte 28 is zero,
/// which says that every commit before this one was durable when it was written. The
/// writers seal through [`crate::store::wal::encode_txn`], and tests use this form.
#[cfg(test)]
pub(crate) fn seal_wal_commit(
    rec: &mut [u8; 33],
    seq: u64,
    ts: i64,
    kind: CommitKind,
    flags: u8,
    data: &[u8],
) {
    seal_wal_commit_unfenced(rec, seq, ts, kind, flags, 0, data);
}

/// [`seal_wal_commit`] for a commit written while the `unfenced` commits just before it
/// may not have reached the disk yet, as group commit does. The count goes in byte 28.
/// Replay reads it with [`wal_commit_unfenced`] to learn which commits were durable
/// when the record was written. Releases that predate the count wrote zero there, and
/// they synced every commit before writing the next one, so zero is accurate for them.
pub(crate) fn seal_wal_commit_unfenced(
    rec: &mut [u8; 33],
    seq: u64,
    ts: i64,
    kind: CommitKind,
    flags: u8,
    unfenced: u8,
    data: &[u8],
) {
    rec[9..17].copy_from_slice(&seq.to_le_bytes());
    rec[17..25].copy_from_slice(&ts.to_le_bytes());
    rec[25] = kind.code();
    rec[26] = WAL_COMMIT_V2;
    rec[27] = flags;
    rec[28] = unfenced;
    let crc = crc32(&[data, &rec[..29]]);
    rec[29..33].copy_from_slice(&crc.to_le_bytes());
}

/// How many commits just before a version-2 WAL commit record may not have been
/// durable when the record was written (see [`seal_wal_commit_unfenced`]). Only a
/// record whose checksum matches says anything.
pub(crate) fn wal_commit_unfenced(rec: &[u8]) -> u64 {
    rec[28] as u64
}

/// Commit metadata of a WAL commit record (seq, timestamp, kind and flags): `None` for
/// a legacy record (version 0), `Some(Err)` for a version-2 record whose CRC does not
/// match.
pub(crate) fn open_wal_commit(
    rec: &[u8],
    data: &[u8],
) -> Option<Result<(u64, i64, CommitKind, u8), ()>> {
    if rec[26] != WAL_COMMIT_V2 {
        return None;
    }
    let mut crc = flate2::Crc::new();
    #[cfg(test)]
    if WAL_CRC_OBSERVER.with(|slot| slot.borrow().is_some()) {
        // Identical CRC arithmetic, with test-only observations after real work.
        // No control poll or synthetic error is introduced in the old codec.
        let seq = u64::from_le_bytes(rec[9..17].try_into().unwrap());
        let mut processed = 0;
        for chunk in data.chunks(WAL_CRC_CHUNK) {
            crc.update(chunk);
            processed += chunk.len();
            observe_wal_crc(seq, processed, data.len());
        }
        return open_wal_commit_with_crc(rec, crc);
    }
    crc.update(data);
    open_wal_commit_with_crc(rec, crc)
}

pub(crate) const WAL_CRC_CHUNK: usize = 64 << 10;

#[cfg(test)]
type WalCrcObserver = std::sync::Arc<dyn Fn(u64, usize, usize) + Send + Sync>;
#[cfg(test)]
thread_local! {
    static WAL_CRC_OBSERVER: std::cell::RefCell<Option<WalCrcObserver>> = const {
        std::cell::RefCell::new(None)
    };
}
#[cfg(test)]
pub(crate) fn observe_wal_crc(seq: u64, processed: usize, total: usize) {
    let observer = WAL_CRC_OBSERVER.with(|slot| slot.borrow().clone());
    if let Some(observer) = observer {
        observer(seq, processed, total);
    }
}
#[cfg(test)]
pub(crate) fn with_wal_crc_observer<T>(observer: WalCrcObserver, read: impl FnOnce() -> T) -> T {
    struct Restore(Option<WalCrcObserver>);
    impl Drop for Restore {
        fn drop(&mut self) {
            WAL_CRC_OBSERVER.with(|slot| slot.replace(self.0.take()));
        }
    }
    let _restore = Restore(WAL_CRC_OBSERVER.with(|slot| slot.replace(Some(observer))));
    read()
}

/// The identical commit codec after a controlled streaming pass over its data.
/// A decoded record is metadata, not proof of admission or actor authenticity.
pub(crate) fn open_wal_commit_with_crc(
    rec: &[u8],
    mut data_crc: flate2::Crc,
) -> Option<Result<(u64, i64, CommitKind, u8), ()>> {
    if rec[26] != WAL_COMMIT_V2 {
        return None;
    }
    let crc = u32::from_le_bytes(rec[29..33].try_into().unwrap());
    data_crc.update(&rec[..29]);
    if crc != data_crc.sum() {
        return Some(Err(()));
    }
    Some(Ok((
        u64::from_le_bytes(rec[9..17].try_into().unwrap()),
        i64::from_le_bytes(rec[17..25].try_into().unwrap()),
        CommitKind::from_code(rec[25]),
        rec[27],
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controlled_dataset_identity_preserves_version_precedence_and_read_only_bytes() {
        use crate::history::{HistoryOptions, ReadLimit};
        use crate::store::cold::ColdBudget;
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let options = HistoryOptions::default();
        let original = dataset_file_bytes(id, "create", 1234);
        for bytes in [
            original.clone(),
            format!(
                "{{\"format\":99,{}",
                std::str::from_utf8(&original)
                    .unwrap()
                    .trim_start_matches('{')
            )
            .into_bytes(),
            br#"{"format":99,"id":false}"#.to_vec(),
            br#"{"format":1,"minimumReader":4294967295,"id":false}"#.to_vec(),
            br#"{"format":1,"minimumReader":[],"id":false}"#.to_vec(),
            br#"{"format":1,"minimumReader":1,"id":false}"#.to_vec(),
        ] {
            std::fs::write(root.path().join("dataset.json"), &bytes).unwrap();
            let mut budget = ColdBudget::new(ReadLimit {
                options: &options,
                memory: Some(4 << 20),
                held: 0,
            })
            .unwrap();
            let actual = read_dataset_file_with(root.path(), &mut budget);
            match read_dataset_file(root.path()) {
                Ok(expected) => assert_eq!(actual.unwrap(), expected),
                Err(Error::Unsupported(_)) => assert!(matches!(actual, Err(Error::Unsupported(_)))),
                Err(Error::Corrupt(_)) => assert!(matches!(actual, Err(Error::Corrupt(_)))),
                other => panic!("unexpected ordinary decode {other:?}"),
            }
            assert_eq!(budget.used(), 0);
            assert_eq!(
                std::fs::read(root.path().join("dataset.json")).unwrap(),
                bytes
            );
        }
        std::fs::write(root.path().join("dataset.json"), &original).unwrap();
        let mut tiny = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(1),
            held: 0,
        })
        .unwrap();
        assert!(matches!(
            read_dataset_file_with(root.path(), &mut tiny),
            Err(Error::BudgetExceeded(_))
        ));
        assert_eq!(tiny.used(), 0);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let controlled = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: None,
        };
        let mut budget = ColdBudget::new(ReadLimit {
            options: &controlled,
            memory: Some(4 << 20),
            held: 0,
        })
        .unwrap();
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(
            read_dataset_file_with(root.path(), &mut budget),
            Err(Error::Cancelled)
        ));
        assert_eq!(budget.used(), 0);
        assert_eq!(
            std::fs::read(root.path().join("dataset.json")).unwrap(),
            original
        );
    }

    #[test]
    fn controlled_dataset_extensions_are_preserved_on_disk_and_discarded_cooperatively() {
        use crate::history::{HistoryOptions, ReadLimit};
        use crate::store::cold::ColdBudget;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let root = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let mut value: serde_json::Value =
            serde_json::from_slice(&dataset_file_bytes(id, "create", 1234)).unwrap();
        let object = value.as_object_mut().unwrap();
        for n in 0..4000 {
            object.insert(
                format!("extension{n}"),
                serde_json::json!([n, {"unknown": [null, false]}]),
            );
        }
        let bytes = serde_json::to_vec(&value).unwrap();
        std::fs::write(root.path().join("dataset.json"), &bytes).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let options = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: None,
        };
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(128 << 20),
            held: 0,
        })
        .unwrap();
        assert_eq!(
            read_dataset_file_with(root.path(), &mut budget).unwrap(),
            Some(id)
        );
        assert_eq!(budget.used(), 0);
        // Ordinary codecs continue retaining extensions for subsequent rewrites.
        assert_eq!(
            read_dataset(root.path()).unwrap().unwrap().extra.len(),
            4000
        );
        let observer = |stage: &str, at: usize| {
            if stage == "metadata value decode" && at == 50 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        budget.observe_keys(&observer);
        assert!(matches!(
            read_dataset_file_with(root.path(), &mut budget),
            Err(Error::Cancelled)
        ));
        assert_eq!(budget.used(), 0);
        assert_eq!(
            std::fs::read(root.path().join("dataset.json")).unwrap(),
            bytes
        );
        cancel.store(false, Ordering::Relaxed);
        for field in ["format", "minimumReader"] {
            let bytes = format!("{{\"{field}\":\"{}\"}}", "x".repeat(512 << 10)).into_bytes();
            std::fs::write(root.path().join("dataset.json"), &bytes).unwrap();
            let error = read_dataset_file_with(root.path(), &mut budget).unwrap_err();
            assert!(matches!(error, Error::Corrupt(_)));
            assert!(error.to_string().len() < 128);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn controlled_catalog_refuses_future_primary_version_without_reconciliation() {
        use crate::history::{HistoryOptions, ReadLimit};
        use crate::store::cold::ColdBudget;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("commits.bin");
        let id = uuid::Uuid::new_v4();
        let options = HistoryOptions::default();
        for version in [0u32, 1, 99] {
            for len in [0, 7, 8, 11, 12, 13, 31, 32, REC - 1, REC] {
                for known_magic in [true, false] {
                    let mut bytes = encode_header(id, 10);
                    bytes[8..12].copy_from_slice(&version.to_le_bytes());
                    if !known_magic {
                        bytes[0] ^= 1;
                    }
                    let checksum = crc32(&[&bytes[..60]]);
                    bytes[60..].copy_from_slice(&checksum.to_le_bytes());
                    let bytes = &bytes[..len];
                    std::fs::write(&path, bytes).unwrap();
                    let mut budget = ColdBudget::new(ReadLimit {
                        options: &options,
                        memory: Some(4096),
                        held: 0,
                    })
                    .unwrap();
                    let mut visits = 0;
                    let result = walk_catalog_with(&path, &mut budget, |_, _| {
                        visits += 1;
                        Ok(())
                    });
                    if known_magic && version != 1 && len >= 12 {
                        assert!(
                            matches!(result, Err(Error::Unsupported(_))),
                            "controlled reader must refuse unknown version: version={version}, len={len}, result={result:?}"
                        );
                    } else if known_magic && version == 1 && len == REC {
                        assert_eq!(result.unwrap(), Some((id, 10, None)));
                    } else {
                        assert_eq!(result.unwrap(), None);
                    }
                    assert_eq!(visits, 0);
                    assert_eq!(budget.used(), 0);

                    // Ordinary read_catalog refuses recognized future versions (> 1) even on
                    // a 12-byte prefix, while keeping version 0 reconcilable (Ok(None)).
                    let ordinary = read_catalog(&path);
                    if known_magic && version > 1 && len >= 12 {
                        assert!(
                            matches!(ordinary, Err(Error::Unsupported(_))),
                            "ordinary read_catalog must refuse future version: version={version}, len={len}, result={ordinary:?}"
                        );
                    } else if known_magic && version == 1 && len == REC {
                        assert_eq!(ordinary.unwrap(), Some((id, Vec::new())));
                    } else {
                        assert_eq!(ordinary.unwrap(), None);
                    }
                    assert_eq!(std::fs::read(&path).unwrap(), bytes);
                }
            }
        }

        // Bad CRC on a full version-1 header returns Ok(None) on both paths.
        let mut bad_crc = encode_header(id, 10);
        bad_crc[60] ^= 0xFF;
        std::fs::write(&path, bad_crc).unwrap();
        assert_eq!(read_catalog(&path).unwrap(), None);
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(4096),
            held: 0,
        })
        .unwrap();
        assert_eq!(
            walk_catalog_with(&path, &mut budget, |_, _| Ok(())).unwrap(),
            None
        );
        assert_eq!(budget.used(), 0);

        // Catalog::open refuses a truncated future-version header without modifying the file.
        let mut future_prefix = encode_header(id, 10);
        future_prefix[8..12].copy_from_slice(&99u32.to_le_bytes());
        std::fs::write(&path, &future_prefix[..12]).unwrap();
        assert!(matches!(
            Catalog::open(&path, id, sample_commit(10), &[]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), &future_prefix[..12]);
    }

    fn sample_commit(seq: u64) -> CommitInfo {
        CommitInfo {
            seq,
            timestamp_ms: 1_700_000_000_000 + seq as i64,
            kind: CommitKind::Update,
            inserted: 2,
            deleted: 1,
            quads: 100 + seq,
            generation: 7,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: false,
            unvalidated: true,
        }
    }

    #[test]
    fn catalog_appends_are_immediately_visible_and_retry_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commits.bin");
        let id = uuid::Uuid::new_v4();
        let mut catalog = Catalog::open(&path, id, sample_commit(0), &[]).unwrap();
        let mut expected = encode_header(id, 0).to_vec();
        expected.extend_from_slice(&encode_record(&sample_commit(0)));
        assert_eq!(catalog.append(sample_commit(1)), Some(REC as u64));
        expected.extend_from_slice(&encode_record(&sample_commit(1)));
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        catalog.fail_writes = true;
        assert_eq!(catalog.append(sample_commit(2)), None);
        assert!(catalog.sync().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        catalog.fail_writes = false;
        assert_eq!(catalog.append(sample_commit(3)), Some(2 * REC as u64));
        catalog.sync().unwrap();
        for seq in 2..=3 {
            expected.extend_from_slice(&encode_record(&sample_commit(seq)));
        }
        assert_eq!(std::fs::read(&path).unwrap(), expected);
    }

    #[test]
    fn provenance_breaks_follow_the_cut_and_retention() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commits.bin");
        let id = uuid::Uuid::new_v4();
        let root = sample_commit(0);
        let mut catalog = Catalog::open(&path, id, root, &[]).unwrap();
        catalog.append(CommitInfo {
            kind: CommitKind::Merge,
            ..sample_commit(1)
        });
        catalog.append(sample_commit(2));
        catalog.append(CommitInfo {
            reconstructed: true,
            ..sample_commit(3)
        });
        let head = sample_commit(4);
        catalog.append(head);
        assert_eq!(catalog.latest_provenance_break(0, 2), Some(1));
        assert_eq!(catalog.latest_provenance_break(0, 4), Some(3));
        assert_eq!(catalog.latest_provenance_break(3, 4), None);

        assert_eq!(catalog.prune_before(2).unwrap(), 2);
        assert_eq!(catalog.latest_provenance_break(0, 2), Some(1));
        assert_eq!(catalog.latest_provenance_break(1, 2), None);
        drop(catalog);
        let catalog = Catalog::open(&path, id, head, &[]).unwrap();
        assert_eq!(catalog.latest_provenance_break(0, 4), Some(3));
        assert_eq!(catalog.latest_provenance_break(1, 2), None);
    }

    #[test]
    fn controlled_generation_commit_uses_the_existing_physical_codec_and_releases_scratch() {
        use crate::{
            history::{HistoryOptions, ReadLimit},
            store::cold::ColdBudget,
        };
        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let commit = sample_commit(42);
        let path = dir.path().join("commit.json");
        std::fs::write(&path, gen_commit_bytes(id, "compaction", &commit)).unwrap();
        let before = std::fs::read(&path).unwrap();
        let options = HistoryOptions::default();
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        })
        .unwrap();
        let loaded = read_gen_commit_with(dir.path(), &mut budget)
            .unwrap()
            .unwrap();
        let normal = read_gen_commit(dir.path()).unwrap().unwrap();
        assert_eq!(
            (
                loaded.value.dataset_id,
                loaded.value.commit,
                loaded.value.origin.as_str()
            ),
            (normal.0, normal.1, normal.2.as_str())
        );
        assert_eq!(budget.used(), loaded.charge);
        drop(loaded.value);
        budget.release(loaded.charge);
        assert_eq!(budget.used(), 0);
        assert_eq!(before, std::fs::read(&path).unwrap());
        let mut value: serde_json::Value = serde_json::from_slice(&before).unwrap();
        value["format"] = 123.into();
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(matches!(
            read_gen_commit_with(dir.path(), &mut budget),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(budget.used(), 0);
        value["commit"] = false.into();
        let future = serde_json::to_vec(&value).unwrap();
        std::fs::write(&path, &future).unwrap();
        budget.charge(17).unwrap();
        assert!(matches!(
            read_gen_commit_with(dir.path(), &mut budget),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(budget.used(), 17);
        assert!(matches!(
            read_gen_commit(dir.path()),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), future);
    }

    #[test]
    fn controlled_generation_commit_borrowed_bytes_preserve_caller_storage() {
        use crate::{
            history::{HistoryOptions, ReadLimit},
            store::cold::ColdBudget,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let id = uuid::Uuid::new_v4();
        let commit = sample_commit(42);
        let valid = gen_commit_bytes_with_binding(
            id,
            "compaction",
            &commit,
            crate::history::ConfigurationBinding::LegacyUnbound,
        );
        let mut noncanonical = valid.clone();
        noncanonical.push(b'\n');
        let mut future: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        future["format"] = 99.into();
        future["commit"] = false.into();
        let cancel = Arc::new(AtomicBool::new(false));
        let options = HistoryOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        })
        .unwrap();
        budget.charge(17).unwrap();
        for (kind, fixture) in [
            valid.clone(),
            noncanonical,
            serde_json::to_vec(&future).unwrap(),
            valid.clone(),
            valid,
        ]
        .into_iter()
        .enumerate()
        {
            let length = fixture.len() as u64;
            let bytes = budget
                .read_from(&mut std::io::Cursor::new(fixture), length)
                .unwrap();
            let pressure = if kind == 4 { budget.available() - 1 } else { 0 };
            budget.charge(pressure).unwrap();
            let before = budget.used();
            cancel.store(kind == 3, Ordering::SeqCst);
            let result = decode_gen_commit_bytes_with(
                Path::new("diagnostic-only/commit.json"),
                &bytes,
                &mut budget,
            );
            match kind {
                0 => {
                    let loaded = result.unwrap();
                    assert_eq!(loaded.value.dataset_id, id);
                    assert_eq!(loaded.value.commit, commit);
                    assert_eq!(loaded.value.origin, "compaction");
                    assert_eq!(budget.used(), before + loaded.charge);
                    drop(loaded.value);
                    budget.release(loaded.charge);
                }
                1 => assert!(matches!(result, Err(Error::Corrupt(_)))),
                2 => assert!(matches!(result, Err(Error::Unsupported(_)))),
                3 => assert!(matches!(result, Err(Error::Cancelled))),
                4 => assert!(matches!(result, Err(Error::BudgetExceeded(_)))),
                _ => unreachable!(),
            }
            cancel.store(false, Ordering::SeqCst);
            assert_eq!(budget.used(), before);
            budget.release(pressure);
            budget.drop_vec(bytes);
            assert_eq!(budget.used(), 17);
        }
    }

    #[test]
    fn controlled_catalog_streams_large_valid_prefix_without_retaining_the_catalog() {
        use crate::{
            history::{HistoryOptions, ReadLimit},
            store::cold::ColdBudget,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commits.bin");
        let id = uuid::Uuid::new_v4();
        let mut bytes = encode_header(id, 10).to_vec();
        for seq in 10..10_010 {
            bytes.extend_from_slice(&encode_record(&sample_commit(seq)));
        }
        // Later valid records cannot skip an invalid entry in the consecutive prefix.
        bytes[REC * 6001 + 20] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let normal = read_catalog(&path).unwrap().unwrap();
        assert_eq!(normal.1.len(), 6000);
        let options = HistoryOptions::default();
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(4096),
            held: 0,
        })
        .unwrap();
        let mut count = 0;
        let mut selected = None;
        let summary = walk_catalog_with(&path, &mut budget, |commit, _| {
            assert_eq!(commit, normal.1[count]);
            count += 1;
            if commit.seq == 42 {
                selected = Some(commit);
            }
            Ok(())
        })
        .unwrap()
        .unwrap();
        assert_eq!(summary, (id, 10, normal.1.last().copied()));
        assert_eq!(count, 6000);
        assert_eq!(selected, Some(sample_commit(42)));
        assert_eq!(budget.used(), 0);
        assert_eq!(bytes, std::fs::read(&path).unwrap());
    }

    #[test]
    fn controlled_catalog_checks_inside_scan_and_releases_temporary_buffer_on_cancel() {
        use crate::{
            history::{HistoryOptions, ReadLimit},
            store::cold::ColdBudget,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commits.bin");
        let mut bytes = encode_header(uuid::Uuid::new_v4(), 0).to_vec();
        for seq in 0..200 {
            bytes.extend_from_slice(&encode_record(&sample_commit(seq)));
        }
        std::fs::write(&path, &bytes).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let options = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: None,
        };
        let mut budget = ColdBudget::new(ReadLimit {
            options: &options,
            memory: Some(4096),
            held: 0,
        })
        .unwrap();
        let mut visits = 0;
        let result = walk_catalog_with(&path, &mut budget, |_, _| {
            visits += 1;
            if visits == 8 {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(visits, 8);
        assert_eq!(budget.used(), 0);
        assert_eq!(bytes, std::fs::read(&path).unwrap());
    }

    #[test]
    fn timestamps_round_trip() {
        for ms in [0, 1_727_704_991_482, 951_782_400_000, -1, 4_102_444_799_999] {
            let s = rfc3339_ms(ms);
            assert_eq!(parse_rfc3339_ms(&s), Some(ms), "{s}");
        }
        assert_eq!(rfc3339_ms(1_727_704_991_482), "2024-09-30T14:03:11.482Z");
    }

    #[test]
    fn records_round_trip_and_detect_damage() {
        let c = CommitInfo {
            seq: 42,
            timestamp_ms: 1_727_704_991_482,
            kind: CommitKind::GspPut,
            inserted: 3,
            deleted: 1,
            quads: 1204,
            generation: 7,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        };
        let mut r = encode_record(&c);
        assert_eq!(decode_record(&r), Some(c));
        // a record without the flag bit (older versions) may have changed the default graph
        assert_eq!(r[45] & 8, 0);
        let named_only = CommitInfo {
            default_graph: false,
            unvalidated: false,
            ..c
        };
        assert_eq!(decode_record(&encode_record(&named_only)), Some(named_only));
        r[20] ^= 1;
        assert_eq!(decode_record(&r), None);
        for k in CommitKind::ALL {
            assert_eq!(CommitKind::from_code(k.code()), k);
            assert_eq!(CommitKind::from_name(k.name()), Some(k));
        }
    }

    #[test]
    fn a_newer_dataset_json_with_other_members_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let newer = format!(
            r#"{{"format": 2, "minimumReader": {}, "id": 5}}"#,
            DATASET_READER + 1
        );
        std::fs::write(dir.path().join("dataset.json"), &newer).unwrap();
        let e = read_dataset(dir.path()).expect_err("refused");
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        let e = dataset_id_of(newer.as_bytes()).expect_err("refused");
        assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    }

    #[test]
    fn unknown_dataset_members_survive_a_write_open() {
        use crate::store::{Store, StoreOptions};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        drop(Store::open(&root, StoreOptions::default()).unwrap());
        let path = root.join("dataset.json");
        let edit = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            f(&mut v);
            std::fs::write(&path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        };
        let read = || -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
        };
        edit(&|v| {
            v["futureMember"] = serde_json::json!({"a": 1});
            v["writtenBy"] = "9.9.9".into();
        });
        drop(Store::open(&root, StoreOptions::default()).unwrap());
        let v = read();
        assert_eq!(v["writtenBy"], crate::formats::SPARKLES_VERSION);
        assert_eq!(v["futureMember"], serde_json::json!({"a": 1}));
        // a member that a later release added never shadows a known one
        assert_eq!(v["format"], DATASET_FORMAT);
        assert_eq!(v["minimumReader"], 5);
        // raising the reader keeps it too
        require_reader(&root, 6).unwrap();
        let v = read();
        assert_eq!(v["minimumReader"], 6);
        assert_eq!(v["futureMember"], serde_json::json!({"a": 1}));
    }
    #[test]
    fn controlled_generation_commit_reidentification_retains_binding_and_framing() {
        use crate::{
            access::Preparation,
            history::{ConfigurationBinding, ConfigurationIdentity},
            task::Control,
        };
        let old = uuid::Uuid::new_v4();
        let new = uuid::Uuid::new_v4();
        let identity = ConfigurationIdentity {
            dataset_id: uuid::Uuid::new_v4(),
            lineage_id: uuid::Uuid::new_v4(),
            generation: crate::evidence::Sha256Digest::from_digest_bytes([7; 32]),
        };
        let commit = sample_commit(42);
        let preparation = Preparation::new(Control::none(), 4 << 20).unwrap();
        let room = preparation.room();
        for binding in [
            ConfigurationBinding::Known {
                configuration: identity,
            },
            ConfigurationBinding::ImportedUnbound { source: identity },
            ConfigurationBinding::LegacyUnbound,
        ] {
            let mut file = gen_commit_file(old, "compaction", &commit);
            file.format = 2;
            file.configuration_binding = Some(binding);
            let raw = serde_json::to_vec_pretty(&file).unwrap();
            let before = raw.clone();
            let result = reidentified_generation_bytes(&raw, old, new, &preparation).unwrap();
            let decoded = parse_gen_commit_with(
                Path::new("diagnostic"),
                &result.value,
                &mut crate::budgeted::Unlimited,
            )
            .unwrap()
            .value;
            assert_eq!(decoded.dataset_id, new);
            assert_eq!(decoded.origin, "compaction");
            assert_eq!(
                decode_gen_commit_file(decoded, Path::new("diagnostic"))
                    .unwrap()
                    .commit,
                commit
            );
            let decoded = parse_gen_commit_with(
                Path::new("diagnostic"),
                &result.value,
                &mut crate::budgeted::Unlimited,
            )
            .unwrap()
            .value;
            let expected = match binding {
                ConfigurationBinding::Known { configuration } => {
                    ConfigurationBinding::ImportedUnbound {
                        source: configuration,
                    }
                }
                other => other,
            };
            assert_eq!(decoded.configuration_binding, Some(expected));
            assert_eq!(raw, before);
            drop(result);
            assert_eq!(preparation.room(), room);
        }
    }

    #[test]
    fn controlled_generation_commit_reidentification_preserves_legacy_additions_and_catalog_suffix_contract()
     {
        use crate::{access::Preparation, task::Control};
        let old = uuid::Uuid::new_v4();
        let new = uuid::Uuid::new_v4();
        let mut file = gen_commit_file(old, "baseline", &sample_commit(3));
        file.extra
            .insert("laterRoot".to_owned(), serde_json::json!({"x":[1,2,3]}));
        file.commit
            .extra
            .insert("laterCommit".to_owned(), serde_json::json!("retained"));
        let raw = serde_json::to_vec(&file).unwrap();
        let preparation = Preparation::new(Control::none(), 4 << 20).unwrap();
        let room = preparation.room();
        let output = reidentified_generation_bytes(&raw, old, new, &preparation).unwrap();
        let parsed = parse_gen_commit_with(
            Path::new("diagnostic"),
            &output.value,
            &mut crate::budgeted::Unlimited,
        )
        .unwrap()
        .value;
        assert_eq!(parsed.format, 1);
        assert_eq!(parsed.configuration_binding, None);
        assert_eq!(parsed.extra, file.extra);
        assert_eq!(parsed.commit.extra, file.commit.extra);
        assert_eq!(parsed.origin, file.origin);
        let header = encode_header(old, 3);
        let changed = reidentified_catalog_header(&header, old, new).unwrap();
        assert_eq!(decode_header(&changed), Some((new, 3)));
        assert_eq!(decode_header(&header), Some((old, 3)));
        assert!(reidentified_catalog_header(&header, uuid::Uuid::new_v4(), new).is_err());
        let mut invalid = header;
        invalid[63] ^= 1;
        assert!(reidentified_catalog_header(&invalid, old, new).is_err());
        drop(output);
        assert_eq!(preparation.room(), room);
    }

    #[test]
    fn controlled_generation_commit_reidentification_refuses_before_delivery_and_keeps_credit() {
        use crate::{access::Preparation, task::Control};
        let old = uuid::Uuid::new_v4();
        let new = uuid::Uuid::new_v4();
        let raw = gen_commit_bytes_with_binding(
            old,
            "create",
            &sample_commit(0),
            crate::history::ConfigurationBinding::LegacyUnbound,
        );
        let preparation = Preparation::new(Control::none(), 4 << 20).unwrap();
        let room = preparation.room();
        assert!(
            reidentified_generation_bytes(&raw, uuid::Uuid::new_v4(), new, &preparation).is_err()
        );
        assert!(reidentified_generation_bytes(&raw, old, uuid::Uuid::nil(), &preparation).is_err());
        let mut future: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        future["format"] = 99.into();
        future["commit"] = false.into();
        assert!(matches!(
            reidentified_generation_bytes(
                &serde_json::to_vec(&future).unwrap(),
                old,
                new,
                &preparation
            ),
            Err(Error::Unsupported(_))
        ));
        let mut noncanonical = raw.clone();
        noncanonical.push(b'\n');
        assert!(reidentified_generation_bytes(&noncanonical, old, new, &preparation).is_err());
        let mut bad_ts: GenCommitFile = serde_json::from_slice(&raw).unwrap();
        bad_ts.commit.timestamp = "not-a-timestamp".to_owned();
        let bad_ts_canonical = serde_json::to_vec_pretty(&bad_ts).unwrap();
        assert!(matches!(
            reidentified_generation_bytes_with_base(&bad_ts_canonical, old, new, &preparation),
            Err(Error::Corrupt(_))
        ));
        assert_eq!(preparation.room(), room);
        let control = Control::none();
        let cancelled = Preparation::new(control.clone(), 4 << 20).unwrap();
        let available = cancelled.room();
        control.cancel.cancel();
        assert!(matches!(
            reidentified_generation_bytes(&raw, old, new, &cancelled),
            Err(Error::Cancelled)
        ));
        assert_eq!(cancelled.room(), available);
        let small = Preparation::new(Control::none(), 4096).unwrap();
        let available = small.room();
        assert!(matches!(
            reidentified_generation_bytes(&raw, old, new, &small),
            Err(Error::BudgetExceeded(_))
        ));
        assert_eq!(small.room(), available);
    }
    #[test]
    fn controlled_dataset_reidentification_keeps_original_extensions_and_reader_barrier() {
        use crate::{access::Preparation, task::Control};
        let old = uuid::Uuid::new_v4();
        let new = uuid::Uuid::new_v4();
        let preparation = Preparation::new(Control::none(), 4 << 20).unwrap();
        let room = preparation.room();
        let mut original = parse_dataset(&dataset_file_bytes(old, "restore", 1000)).unwrap();
        original.raise_reader(IMPORTED_DESTINATION_READER);
        original.extra.insert(
            "futureMetadata".to_owned(),
            serde_json::json!({"retained":[1,2,3]}),
        );
        original.restored_from = Some(RestoredFrom {
            repository: "old-repository".to_owned(),
            backup: "old-backup".to_owned(),
            dataset_id: uuid::Uuid::new_v4(),
            seq: 7,
        });
        let raw = serde_json::to_vec_pretty(&original).unwrap();
        let before = raw.clone();
        for destination in [new, old] {
            let output =
                reidentified_dataset_bytes(&raw, old, destination, 42, 2000, &preparation).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&output.value).unwrap();
            // readers before 11 refuse an imported destination; this build accepts it
            const { assert!(IMPORTED_DESTINATION_READER <= DATASET_READER) };
            assert!(matches!(
                check_dataset_value_as(&value, IMPORTED_DESTINATION_READER - 1),
                Err(Error::Unsupported(_))
            ));
            parse_dataset(&output.value).unwrap();
            check_dataset_value_as(&value, IMPORTED_DESTINATION_READER).unwrap();
            let found: DatasetFile = serde_json::from_slice(&output.value).unwrap();
            assert_eq!(found.id, destination);
            assert_eq!(found.minimum_reader, IMPORTED_DESTINATION_READER);
            assert_eq!(found.format, DATASET_FORMAT);
            assert_eq!(found.origin, "restore");
            assert_eq!(found.created, rfc3339_ms(2000));
            assert_eq!(found.forked_from, Some(ForkedFrom { id: old, seq: 42 }));
            assert_eq!(found.restored_from, original.restored_from);
            assert_eq!(found.extra, original.extra);
            assert_eq!(
                found.written_by.as_deref(),
                Some(crate::formats::SPARKLES_VERSION)
            );
            drop(output);
            assert_eq!(preparation.room(), room);
        }
        assert_eq!(raw, before);
    }

    #[test]
    fn c26_reader_preserves_the_configuration_requirement() {
        use crate::{access::Preparation, task::Control};
        use ConfigurationHistoryRequirement as History;
        let source = uuid::Uuid::new_v4();
        let plain = dataset_file_bytes(source, "create", 0);
        for (reader, expected) in [
            (crate::jobs::READER, History::None),
            (crate::store::managed_history::READER, History::Native),
            (IMPORTED_DESTINATION_READER, History::Imported),
        ] {
            let legacy = with_reader(&plain, reader).unwrap();
            let upgraded = with_reader(&legacy, crate::jobs::DELIVERY_READER).unwrap();
            let file = parse_dataset(&upgraded).unwrap();
            assert_eq!(file.minimum_reader, crate::jobs::DELIVERY_READER);
            assert_eq!(file.configuration_history(), expected);
            let mut damaged: serde_json::Value = serde_json::from_slice(&upgraded).unwrap();
            damaged
                .as_object_mut()
                .unwrap()
                .remove("configurationRequirement");
            assert!(matches!(
                parse_dataset(damaged.to_string().as_bytes()),
                Err(Error::Corrupt(_))
            ));

            let preparation = Preparation::new(Control::none(), 4 << 20).unwrap();
            let imported = reidentified_dataset_bytes(
                &upgraded,
                source,
                uuid::Uuid::new_v4(),
                0,
                0,
                &preparation,
            )
            .unwrap();
            let file = parse_dataset(&imported.value).unwrap();
            assert_eq!(file.minimum_reader, crate::jobs::DELIVERY_READER);
            assert_eq!(file.configuration_history(), History::Imported);
        }
    }

    #[test]
    fn c26_reader_checks_generation_versions_against_its_configuration_requirement() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let plain = dataset_file_bytes(uuid::Uuid::new_v4(), "create", 0);
        let raised = with_reader(&plain, crate::jobs::DELIVERY_READER).unwrap();
        std::fs::write(root.join("dataset.json"), &raised).unwrap();
        let generation = root.join("gen-0001");
        std::fs::create_dir(&generation).unwrap();
        std::fs::write(generation.join("commit.json"), br#"{"format":2}"#).unwrap();
        assert!(matches!(
            crate::formats::check_configuration_versions(root),
            Err(Error::Unsupported(_))
        ));
        require_reader(root, crate::store::managed_history::READER).unwrap();
        crate::formats::check_configuration_versions(root).unwrap();
        assert_eq!(
            dataset_configuration_history(root).unwrap(),
            ConfigurationHistoryRequirement::Native,
        );
    }

    /// Version 0 in a marker, or a log without a header, is refused before an open changes
    /// anything, as the readers of both files refuse it. A header that a crash cut short still reads as an empty log.
    #[test]
    fn generation_preflight_refuses_an_explicit_version_zero() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let plain = dataset_file_bytes(uuid::Uuid::new_v4(), "create", 0);
        std::fs::write(root.join("dataset.json"), &plain).unwrap();
        let generation = root.join("gen-0001");
        std::fs::create_dir(&generation).unwrap();
        let check = || crate::formats::check_configuration_versions(root);
        let (wal, commit) = (generation.join("wal.log"), generation.join("commit.json"));

        let zero = crate::store::wal::header_record_of(0);
        std::fs::write(&wal, zero).unwrap();
        assert!(matches!(check(), Err(Error::Unsupported(_))));
        std::fs::write(&wal, [&zero[..], &[0; 33]].concat()).unwrap();
        assert!(matches!(check(), Err(Error::Unsupported(_))));
        std::fs::write(&wal, &zero[..zero.len() - 1]).unwrap();
        check().unwrap();
        std::fs::write(&wal, crate::store::wal::header_record_of(1)).unwrap();
        check().unwrap();

        // a log of records without a header, whatever its first record is
        for headerless in [vec![1u8; 33], vec![3; 66], [vec![0; 32], vec![1]].concat()] {
            std::fs::write(&wal, headerless).unwrap();
            let refused = check().unwrap_err();
            assert!(matches!(refused, Error::Unsupported(_)), "{refused}");
            assert!(refused.to_string().contains("wal version 0"), "{refused}");
        }
        // a creation that a crash interrupted left less than a record, or only zeros
        for torn in [vec![], vec![1u8; 32], vec![0; 32], vec![0; 33], vec![0; 99]] {
            std::fs::write(&wal, torn).unwrap();
            check().unwrap();
        }
        std::fs::remove_file(&wal).unwrap();

        std::fs::write(&commit, br#"{"format":0}"#).unwrap();
        assert!(matches!(check(), Err(Error::Unsupported(_))));
        std::fs::write(&commit, br#"{"format":1}"#).unwrap();
        check().unwrap();
    }

    #[test]
    fn controlled_dataset_reidentification_refuses_source_versions_owner_and_receiving_controls() {
        use crate::{access::Preparation, task::Control};
        let old = uuid::Uuid::new_v4();
        let new = uuid::Uuid::new_v4();
        let raw = dataset_file_bytes(old, "create", 0);
        let preparation = Preparation::new(Control::none(), 4 << 20).unwrap();
        let room = preparation.room();
        assert!(
            reidentified_dataset_bytes(&raw, uuid::Uuid::new_v4(), new, 0, 0, &preparation)
                .is_err()
        );
        assert!(
            reidentified_dataset_bytes(&raw, old, uuid::Uuid::nil(), 0, 0, &preparation).is_err()
        );
        // a newer format and a newer reader capability are refused as a newer release's
        // before the malformed identity is decoded, and a pre-release form with the
        // dump-and-reload message
        for (unsupported, wording) in [
            (
                serde_json::json!({"format": DATASET_FORMAT + 1, "minimumReader": DATASET_READER, "id": false}),
                "newer release",
            ),
            (
                serde_json::json!({"format": DATASET_FORMAT, "minimumReader": DATASET_READER + 1, "id": false}),
                "newer release",
            ),
            (
                serde_json::json!({"format": 1, "minimumReader": 1, "id": false}),
                "sparkles dump",
            ),
        ] {
            let Err(error) = reidentified_dataset_bytes(
                &serde_json::to_vec(&unsupported).unwrap(),
                old,
                new,
                0,
                0,
                &preparation,
            ) else {
                panic!("an unsupported dataset.json is refused: {unsupported}");
            };
            assert!(matches!(error, Error::Unsupported(_)), "{error}");
            assert!(error.to_string().contains(wording), "{error}");
        }
        assert_eq!(preparation.room(), room);
        let control = Control::none();
        let cancelled = Preparation::new(control.clone(), 4 << 20).unwrap();
        let room = cancelled.room();
        control.cancel.cancel();
        assert!(matches!(
            reidentified_dataset_bytes(&raw, old, new, 0, 0, &cancelled),
            Err(Error::Cancelled)
        ));
        assert_eq!(cancelled.room(), room);
        let small = Preparation::new(Control::none(), 4096).unwrap();
        let room = small.room();
        assert!(matches!(
            reidentified_dataset_bytes(&raw, old, new, 0, 0, &small),
            Err(Error::BudgetExceeded(_))
        ));
        assert_eq!(small.room(), room);
    }

    #[test]
    fn write_path_modes_and_commit_contiguity_invariants_hold() {
        assert!(!WritePathMode::GroupCommit.drains_group_commit());
        assert!(WritePathMode::GroupCommit.advances_commit_seq());
        assert!(!WritePathMode::GroupCommit.may_advance_control_seq());

        assert!(WritePathMode::Serial.drains_group_commit());
        assert!(WritePathMode::Serial.advances_commit_seq());
        assert!(WritePathMode::Serial.may_advance_control_seq());

        assert!(WritePathMode::ControlOnly.drains_group_commit());
        assert!(!WritePathMode::ControlOnly.advances_commit_seq());
        assert!(WritePathMode::ControlOnly.may_advance_control_seq());

        assert!(WritePathMode::BulkRebuild.drains_group_commit());
        assert!(WritePathMode::BulkRebuild.advances_commit_seq());
        assert!(!WritePathMode::BulkRebuild.may_advance_control_seq());

        assert!(WritePathMode::CompactionSwitch.drains_group_commit());
        assert!(!WritePathMode::CompactionSwitch.advances_commit_seq());
        assert!(!WritePathMode::CompactionSwitch.may_advance_control_seq());

        let c1 = CommitInfo {
            seq: 1,
            timestamp_ms: 1000,
            kind: CommitKind::Update,
            inserted: 1,
            deleted: 0,
            quads: 1,
            generation: 2,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        };
        let c2 = CommitInfo {
            seq: 2,
            timestamp_ms: 1000,
            ..c1
        };
        let gap = CommitInfo { seq: 3, ..c2 };
        let backwards_ts = CommitInfo {
            timestamp_ms: 999,
            ..c2
        };
        assert!(c2.is_contiguous_after(&c1));
        assert!(!gap.is_contiguous_after(&c1));
        assert!(!backwards_ts.is_contiguous_after(&c1));

        let epoch = crate::history::PositionEpoch::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let pos = c2.retained_position(epoch, Some(5));
        assert_eq!(pos.commit_seq, 2);
        assert_eq!(pos.control_seq, Some(5));
        assert_eq!(pos.generation, Some(2));
    }

    #[test]
    fn unified_commit_readers_match_unlimited_and_stop_on_uncapped_cancel_and_timeout() {
        use crate::history::{HistoryOptions, ReadLimit};
        use crate::store::cold::ColdBudget;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let ds_bytes = dataset_file_bytes(id, "create", 1_700_000_000_000);
        std::fs::write(dir.path().join("dataset.json"), &ds_bytes).unwrap();
        let commit = sample_commit(5);
        std::fs::write(
            dir.path().join("commit.json"),
            gen_commit_bytes(id, "create", &commit),
        )
        .unwrap();
        let cat_path = dir.path().join("commits.bin");
        let mut cat_bytes = Vec::new();
        cat_bytes.extend_from_slice(&encode_header(id, 5));
        cat_bytes.extend_from_slice(&encode_record(&commit));
        std::fs::write(&cat_path, &cat_bytes).unwrap();

        // Unlimited and uncapped ColdBudget agree identically.
        let options = HistoryOptions::default();
        let mut uncapped = ColdBudget::new(ReadLimit {
            options: &options,
            memory: None,
            held: 0,
        })
        .unwrap();
        assert_eq!(
            read_dataset_file_with(dir.path(), &mut crate::budgeted::Unlimited).unwrap(),
            read_dataset_file_with(dir.path(), &mut uncapped).unwrap()
        );
        let u_gen = read_gen_commit_with(dir.path(), &mut crate::budgeted::Unlimited)
            .unwrap()
            .unwrap()
            .value;
        let c_gen = read_gen_commit_with(dir.path(), &mut uncapped)
            .unwrap()
            .unwrap();
        assert_eq!(u_gen.dataset_id, c_gen.value.dataset_id);
        assert_eq!(u_gen.commit, c_gen.value.commit);
        assert_eq!(u_gen.origin, c_gen.value.origin);
        drop(c_gen.value);
        uncapped.release(c_gen.charge);

        let mut u_commits = Vec::new();
        walk_catalog_with(&cat_path, &mut crate::budgeted::Unlimited, |c, _| {
            u_commits.push(c);
            Ok(())
        })
        .unwrap();
        let mut c_commits = Vec::new();
        walk_catalog_with(&cat_path, &mut uncapped, |c, _| {
            c_commits.push(c);
            Ok(())
        })
        .unwrap();
        assert_eq!(u_commits, c_commits);
        assert_eq!(uncapped.used(), 0);

        // Uncapped ColdBudget still stops cleanly on cancellation and timeout.
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_opts = HistoryOptions {
            cancel: Some(cancel.clone()),
            deadline: None,
        };
        let mut cancelled = ColdBudget::new(ReadLimit {
            options: &cancel_opts,
            memory: None,
            held: 0,
        })
        .unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            read_dataset_file_with(dir.path(), &mut cancelled),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            read_gen_commit_with(dir.path(), &mut cancelled),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            walk_catalog_with(&cat_path, &mut cancelled, |_, _| Ok(())),
            Err(Error::Cancelled)
        ));
        assert_eq!(cancelled.used(), 0);

        struct SwitchTimeout(AtomicBool);
        impl crate::history::ReadControl for SwitchTimeout {
            fn check_read(&self) -> Result<()> {
                if self.0.load(Ordering::Relaxed) {
                    Err(Error::Timeout)
                } else {
                    Ok(())
                }
            }

            fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
                crate::access::Preparation::new(crate::task::Control::none(), memory_bytes)
            }
        }

        let timeout = SwitchTimeout(AtomicBool::new(false));
        let mut expired = ColdBudget::new(ReadLimit {
            options: &timeout,
            memory: None,
            held: 0,
        })
        .unwrap();
        timeout.0.store(true, Ordering::Relaxed);
        assert!(matches!(
            read_dataset_file_with(dir.path(), &mut expired),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            read_gen_commit_with(dir.path(), &mut expired),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            walk_catalog_with(&cat_path, &mut expired, |_, _| Ok(())),
            Err(Error::Timeout)
        ));
        assert_eq!(expired.used(), 0);
    }
}
