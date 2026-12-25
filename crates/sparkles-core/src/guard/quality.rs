//! The quality record of write-time validation: which results every validated commit
//! introduced and resolved, and the results of the head with the commit each first
//! appeared in (spec U07 §3.1).
//!
//! The record of a persistent dataset is one append-only file of JSON lines per shape
//! language ([`file_name`]), and that of an in-memory dataset the same lines in memory.
//! The first line is a header with the format. A [`Line::State`] holds every result of a
//! commit, and a [`Line::Entry`] the difference to the state before it, so replaying the
//! lines gives the exact results at each recorded commit. The live state is the replay of
//! the lines written so far: a line is applied to it only once it is in the file.
//!
//! A line is written after its commit is durable and before the commit is acknowledged.
//! It is not synced by itself, so a crash can lose the last lines but can never leave a
//! line for a commit that the store does not have, and a torn or later line is cut off
//! when the record is opened. A commit the record misses is a gap. The guard then
//! validates the next relevant write in full, and its entry compares with the last
//! recorded state.

use super::{GuardLanguage, Severity, SeverityCounts, Strategy, ValidationSummary};
use crate::error::{Error, Result};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The version of the record's file format, in its header line.
pub const FORMAT: u32 = 1;
/// The record of a SHACL guard.
pub const SHACL_FILE: &str = "validation-log-shacl.jsonl";
/// The record of a ShEx guard.
pub const SHEX_FILE: &str = "validation-log-shex.jsonl";
/// The entries a backfill wrote for commits before a SHACL guard's record.
pub const SHACL_BACKFILL_FILE: &str = "validation-backfill-shacl.jsonl";
/// The entries a backfill wrote for commits before a ShEx guard's record.
pub const SHEX_BACKFILL_FILE: &str = "validation-backfill-shex.jsonl";
/// Every file of the quality record. Branches and backups keep them. A clone starts again
/// at commit 0, so it does not.
pub const FILES: [&str; 4] = [
    SHACL_FILE,
    SHEX_FILE,
    SHACL_BACKFILL_FILE,
    SHEX_BACKFILL_FILE,
];

/// The commits whose entries the record keeps at least, while it is under
/// [`COMPACT_BYTES`].
pub const KEEP_COMMITS: u64 = 10_000;
/// Lines past which the record is rewritten to its last [`KEEP_COMMITS`] commits.
const COMPACT_LINES: usize = 20_000;
/// The size past which the record drops its older half.
const COMPACT_BYTES: u64 = 32 << 20;
/// The results of the head the record follows one by one. Past it, only their counts are
/// recorded until a full validation finds fewer.
pub const MAX_RESULTS: usize = 50_000;
/// The bytes of those results.
const MAX_RESULT_BYTES: usize = 32 << 20;
/// The groups one timeline entry lists.
pub const MAX_GROUPS: usize = 200;
/// The result keys one timeline entry lists.
pub const MAX_KEYS: usize = 1_000;

/// The record's file in a database directory.
pub fn file_name(language: GuardLanguage) -> &'static str {
    match language {
        GuardLanguage::Shex => SHEX_FILE,
        _ => SHACL_FILE,
    }
}

fn backfill_name(language: GuardLanguage) -> &'static str {
    match language {
        GuardLanguage::Shex => SHEX_BACKFILL_FILE,
        _ => SHACL_BACKFILL_FILE,
    }
}

/// Remove the record files of a database directory, except those of `keep`.
pub fn remove_files(root: &Path, keep: Option<GuardLanguage>) -> Result<()> {
    let kept = keep.map(|l| [file_name(l), backfill_name(l)]);
    for f in FILES {
        if kept.is_some_and(|k| k.contains(&f)) {
            continue;
        }
        match std::fs::remove_file(root.join(f)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// What a result is counted under: its shape, constraint component and path. An
/// anonymous shape is counted under the named shape it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Group {
    pub shape: String,
    pub component: String,
    pub path: Option<String>,
}

/// One validation result, as a guard gives it to the record.
#[derive(Clone, Debug)]
pub struct QualityResult {
    /// what identifies the result across states ([`result_key`])
    pub key: u128,
    pub group: Group,
    /// the named shape with a target that was validated, empty when it is anonymous
    pub root: String,
    pub severity: Severity,
    /// the focus node in N-Triples syntax
    pub focus: String,
    /// the result in the JSON of the validation routes (empty for a result of the state
    /// before a write, which the record already has)
    pub json: String,
}

/// The 128-bit key of a result: a digest of the fields that identify it, which does not
/// depend on blank node labels a shapes parser made up, so it is stable across restarts.
pub fn result_key(fields: &[Option<&str>]) -> u128 {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    for f in fields {
        match f {
            None => h.update([0]),
            Some(s) => {
                h.update([1]);
                h.update((s.len() as u64).to_le_bytes());
                h.update(s.as_bytes());
            }
        }
    }
    let d = h.finalize();
    u128::from_be_bytes(d[..16].try_into().expect("16 bytes"))
}

/// The text form of a result key.
pub fn key_text(key: u128) -> String {
    format!("{key:032x}")
}

/// Read a result key's text form.
pub fn parse_key(s: &str) -> Option<u128> {
    (s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u128::from_str_radix(s, 16).ok())
        .flatten()
}

/// How a validated write changed the results of the head.
#[derive(Clone, Debug, Default)]
pub struct QualityDelta {
    /// `after` holds every result of the state after the write
    pub full: bool,
    /// the results before the write at the nodes that were validated
    pub before: Vec<QualityResult>,
    /// the named shapes that were validated in full after the write and not before it:
    /// every result the record has for them is a result before the write
    pub roots: Vec<String>,
    /// the results after the write at the nodes that were validated
    pub after: Vec<QualityResult>,
}

/// The counts of a validated state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub conforms: bool,
    pub violation: u64,
    pub warning: u64,
    pub info: u64,
    pub incremental: bool,
}

impl Totals {
    pub fn of(s: &ValidationSummary) -> Totals {
        Totals::new(
            s.conforms,
            s.by_severity,
            s.strategy == Strategy::Incremental,
        )
    }

    pub fn new(conforms: bool, c: SeverityCounts, incremental: bool) -> Totals {
        Totals {
            conforms,
            violation: c.violation,
            warning: c.warning,
            info: c.info,
            incremental,
        }
    }

    pub fn total(&self) -> u64 {
        self.violation + self.warning + self.info
    }
}

/// Why a commit has no counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GapReason {
    /// the write bypassed the guard
    Bypassed,
    /// the record has no line for the commit, such as after a crash
    Unrecorded,
}

// ------------------------------------------------------------------ lines ------

/// A result in the file.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Stored {
    #[serde(rename = "k")]
    key: String,
    #[serde(rename = "g")]
    group: Group,
    #[serde(rename = "s", default, skip_serializing_if = "String::is_empty")]
    root: String,
    #[serde(rename = "v")]
    severity: Severity,
    #[serde(rename = "f")]
    focus: String,
    #[serde(rename = "n", default = "one", skip_serializing_if = "is_one")]
    count: u32,
    /// the commit it was introduced in, in a [`Line::State`]
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    since: Option<u64>,
    #[serde(rename = "r")]
    json: Box<RawValue>,
}

fn one() -> u32 {
    1
}

fn is_one(n: &u32) -> bool {
    *n == 1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Line {
    #[serde(rename_all = "camelCase")]
    Header { format: u32, language: String },
    /// Every result of a commit: the start of the record, or the state after the guard's
    /// configuration changed.
    #[serde(rename_all = "camelCase")]
    State {
        commit: u64,
        /// identifies the configuration the state was validated with
        config: String,
        /// the commit whose results have no known introducing commit
        origin: u64,
        /// kept when the lines before it were dropped: not a validation of its own
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        checkpoint: bool,
        totals: Totals,
        /// `None`: more results than the record follows
        results: Option<Vec<Stored>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        groups: Vec<(Group, u64)>,
    },
    /// A validated commit.
    #[serde(rename_all = "camelCase")]
    Entry {
        commit: u64,
        /// the recorded commit it is compared with
        base: u64,
        totals: Totals,
        /// `None`: more results than the record follows
        introduced: Option<Vec<Stored>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        resolved: Vec<(String, u32)>,
        /// results of the state before that stay with other details, such as another
        /// failure of the same node and shape
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        updated: Vec<Stored>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        groups: Vec<(Group, u64)>,
    },
    /// A commit that could not change the results.
    Carry(u64),
    /// A commit that was not validated.
    Gap { commit: u64, reason: GapReason },
}

impl Line {
    fn commit(&self) -> Option<u64> {
        match self {
            Line::Header { .. } => None,
            Line::State { commit, .. } | Line::Entry { commit, .. } | Line::Gap { commit, .. } => {
                Some(*commit)
            }
            Line::Carry(commit) => Some(*commit),
        }
    }

    fn bytes(&self) -> Result<Vec<u8>> {
        let mut b = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        b.push(b'\n');
        Ok(b)
    }
}

// ------------------------------------------------------------------ replay ------

/// A result of the state the record is at.
#[derive(Clone, Debug)]
pub struct Tracked {
    pub group: Arc<Group>,
    root: Arc<str>,
    pub severity: Severity,
    pub focus: Box<str>,
    /// how many equal results the state has
    pub count: u32,
    /// the commit it was introduced in (`None`: before the record's origin)
    pub since: Option<u64>,
    json: Box<str>,
}

impl Tracked {
    pub fn json(&self) -> &str {
        &self.json
    }
}

/// The state after the lines read so far.
#[derive(Clone, Default)]
struct Replay {
    /// the last commit with counts
    last: Option<(u64, Totals)>,
    /// the last commit a line covers
    covered: Option<u64>,
    /// the state is that of `covered`, and not of a commit before a gap
    synced: bool,
    config: String,
    origin: u64,
    /// `None`: more results than the record follows
    results: Option<FxHashMap<u128, Tracked>>,
    result_bytes: usize,
    groups: BTreeMap<Arc<Group>, u64>,
    roots: FxHashMap<Arc<str>, ()>,
}

/// What a replayed line says about its commit.
struct Step {
    entry: TimelineEntry,
}

fn corrupt(what: impl std::fmt::Display) -> Error {
    Error::Corrupt(format!("validation record: {what}"))
}

impl Replay {
    fn root(&mut self, r: &str) -> Arc<str> {
        if let Some((k, ())) = self.roots.get_key_value(r) {
            return k.clone();
        }
        let k: Arc<str> = r.into();
        self.roots.insert(k.clone(), ());
        k
    }

    fn group(&mut self, g: Group) -> Arc<Group> {
        match self.groups.get_key_value(&g) {
            Some((k, _)) => k.clone(),
            None => Arc::new(g),
        }
    }

    fn insert(&mut self, s: Stored, since: Option<u64>) -> Result<Arc<Group>> {
        let key = parse_key(&s.key).ok_or_else(|| corrupt("invalid result key"))?;
        let group = self.group(s.group);
        *self.groups.entry(group.clone()).or_default() += u64::from(s.count);
        let root = self.root(&s.root);
        let json: Box<str> = s.json.into();
        let json = String::from(json).into_boxed_str();
        let results = self
            .results
            .as_mut()
            .ok_or_else(|| corrupt("a difference without a state"))?;
        match results.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().count += s.count,
            std::collections::hash_map::Entry::Vacant(e) => {
                self.result_bytes += json.len() + s.focus.len();
                e.insert(Tracked {
                    group: group.clone(),
                    root,
                    severity: s.severity,
                    focus: s.focus.into(),
                    count: s.count,
                    since,
                    json,
                });
            }
        }
        Ok(group)
    }

    fn remove(&mut self, key: u128, n: u32) -> Result<Arc<Group>> {
        let missing = || corrupt("a resolved result is not in the state");
        let results = self.results.as_mut().ok_or_else(missing)?;
        let e = results.get_mut(&key).ok_or_else(missing)?;
        let group = e.group.clone();
        e.count = e.count.checked_sub(n).ok_or_else(missing)?;
        if e.count == 0 {
            let e = results.remove(&key).expect("present");
            self.result_bytes = self
                .result_bytes
                .saturating_sub(e.json.len() + e.focus.len());
        }
        let left = self.groups.get_mut(&group).ok_or_else(missing)?;
        *left = left.saturating_sub(u64::from(n));
        if *left == 0 {
            self.groups.remove(&group);
        }
        Ok(group)
    }

    fn set_groups(&mut self, groups: Vec<(Group, u64)>) {
        self.groups = groups.into_iter().map(|(g, n)| (Arc::new(g), n)).collect();
    }

    /// Apply a line. `keys` keeps the keys of the results it changes, up to
    /// [`MAX_KEYS`].
    fn apply(&mut self, line: Line, keys: bool) -> Result<Option<Step>> {
        let commit = line.commit();
        if let (Some(c), Some(last)) = (commit, self.covered)
            // a configuration change records the state of a commit that has an entry
            && (c < last || (c == last && !matches!(line, Line::State { .. })))
        {
            return Err(corrupt(format!("commit {c} after commit {last}")));
        }
        let before = self.covered;
        let missed = commit.zip(before).is_some_and(|(c, b)| c > b + 1);
        let step = match line {
            Line::Header { .. } => return Err(corrupt("a second header")),
            // written only right after a known state, for each commit since then
            Line::Carry(c) => {
                self.covered = Some(c);
                return Ok(None);
            }
            Line::Gap { commit, reason } => {
                self.synced = false;
                self.covered = Some(commit);
                TimelineEntry {
                    gap: Some(reason),
                    missed_before: missed,
                    ..TimelineEntry::at(commit)
                }
            }
            Line::State {
                commit,
                config,
                origin,
                checkpoint,
                totals,
                results,
                groups,
            } => {
                let reconfigured = before.is_some();
                self.groups.clear();
                self.roots.clear();
                self.result_bytes = 0;
                self.config = config;
                self.origin = origin;
                self.last = Some((commit, totals));
                self.covered = Some(commit);
                self.synced = true;
                match results {
                    Some(rs) => {
                        self.results = Some(FxHashMap::default());
                        for r in rs {
                            let since = r.since;
                            self.insert(r, since)?;
                        }
                    }
                    None => {
                        self.results = None;
                        self.set_groups(groups);
                    }
                }
                if checkpoint {
                    return Ok(None);
                }
                TimelineEntry {
                    totals: Some(totals),
                    start: !reconfigured,
                    reconfigured,
                    truncated: self.results.is_none() || self.groups.len() > MAX_GROUPS,
                    by_group: self.top_groups(),
                    missed_before: missed,
                    ..TimelineEntry::at(commit)
                }
            }
            Line::Entry {
                commit,
                base,
                totals,
                introduced,
                resolved,
                updated,
                groups,
            } => {
                let mut e = TimelineEntry {
                    base: Some(base),
                    totals: Some(totals),
                    missed_before: missed,
                    ..TimelineEntry::at(commit)
                };
                if let Some(introduced) = introduced {
                    let mut by = BTreeMap::<Arc<Group>, u64>::new();
                    let (mut plus, mut minus) = (0u64, 0u64);
                    for (key, n) in resolved {
                        let k = parse_key(&key).ok_or_else(|| corrupt("invalid result key"))?;
                        let g = self.remove(k, n)?;
                        minus += u64::from(n);
                        if keys && e.resolved.len() < MAX_KEYS {
                            e.resolved.push((k, g));
                        }
                    }
                    for r in updated {
                        let k = parse_key(&r.key).ok_or_else(|| corrupt("invalid result key"))?;
                        let since = self
                            .results
                            .as_ref()
                            .and_then(|rs| rs.get(&k))
                            .and_then(|t| t.since);
                        self.remove(k, r.count)?;
                        self.insert(r, since)?;
                    }
                    for r in introduced {
                        let n = u64::from(r.count);
                        let k = parse_key(&r.key).ok_or_else(|| corrupt("invalid result key"))?;
                        let g = self.insert(r, Some(commit))?;
                        plus += n;
                        *by.entry(g.clone()).or_default() += n;
                        if keys && e.introduced.len() < MAX_KEYS {
                            e.introduced.push((k, g));
                        }
                    }
                    e.introduced_count = Some(plus);
                    e.resolved_count = Some(minus);
                    e.truncated = keys && (plus.max(minus) > MAX_KEYS as u64);
                    e.introduced_groups = top(&by);
                } else {
                    self.results = None;
                    self.result_bytes = 0;
                    self.set_groups(groups);
                    e.truncated = true;
                }
                self.last = Some((commit, totals));
                self.covered = Some(commit);
                self.synced = true;
                e.truncated |= self.groups.len() > MAX_GROUPS;
                e.by_group = self.top_groups();
                e
            }
        };
        Ok(Some(Step { entry: step }))
    }

    fn top_groups(&self) -> Vec<(Arc<Group>, u64)> {
        top(&self.groups)
    }

    /// The whole state as a line.
    fn state_line(&self, checkpoint: bool) -> Option<Line> {
        let (_, totals) = self.last?;
        Some(Line::State {
            commit: self.covered?,
            config: self.config.clone(),
            origin: self.origin,
            checkpoint,
            totals,
            results: self.results.as_ref().map(|rs| {
                rs.iter()
                    .map(|(k, t)| Stored {
                        key: key_text(*k),
                        group: (*t.group).clone(),
                        root: t.root.to_string(),
                        severity: t.severity,
                        focus: t.focus.to_string(),
                        count: t.count,
                        since: t.since,
                        json: raw(t.json.to_string()),
                    })
                    .collect()
            }),
            groups: if self.results.is_none() {
                self.top_groups()
                    .into_iter()
                    .map(|(g, n)| ((*g).clone(), n))
                    .collect()
            } else {
                Vec::new()
            },
        })
    }
}

fn raw(json: String) -> Box<RawValue> {
    RawValue::from_string(json)
        .unwrap_or_else(|_| RawValue::from_string("null".into()).expect("null is JSON"))
}

/// The largest groups, at most [`MAX_GROUPS`].
fn top(groups: &BTreeMap<Arc<Group>, u64>) -> Vec<(Arc<Group>, u64)> {
    let mut v: Vec<_> = groups.iter().map(|(g, n)| (g.clone(), *n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(MAX_GROUPS);
    v
}

// ------------------------------------------------------------------ timeline ------

/// One commit of the timeline.
#[derive(Clone, Debug, Default)]
pub struct TimelineEntry {
    pub commit: u64,
    /// the recorded commit `introduced` and `resolved` compare with
    pub base: Option<u64>,
    /// `None` for a gap
    pub totals: Option<Totals>,
    pub gap: Option<GapReason>,
    /// commits right before this one have no line
    pub missed_before: bool,
    /// the first state of the record
    pub start: bool,
    /// the state after the guard's configuration changed
    pub reconfigured: bool,
    pub backfilled: bool,
    pub by_group: Vec<(Arc<Group>, u64)>,
    /// `None` when the results were too many to follow
    pub introduced_count: Option<u64>,
    pub resolved_count: Option<u64>,
    /// the groups of the introduced results
    pub introduced_groups: Vec<(Arc<Group>, u64)>,
    pub introduced: Vec<(u128, Arc<Group>)>,
    pub resolved: Vec<(u128, Arc<Group>)>,
    pub truncated: bool,
}

impl TimelineEntry {
    fn at(commit: u64) -> TimelineEntry {
        TimelineEntry {
            commit,
            ..Default::default()
        }
    }
}

/// Which entries [`QualityReader::timeline`] returns.
#[derive(Clone, Copy, Debug)]
pub struct TimelineRange {
    pub from: u64,
    pub to: u64,
    /// the latest entries of the range
    pub limit: usize,
    /// list the keys of the introduced and resolved results
    pub keys: bool,
}

/// The entries of a range.
#[derive(Clone, Debug, Default)]
pub struct Timeline {
    /// in commit order
    pub entries: Vec<TimelineEntry>,
    /// earlier entries of the range were left out
    pub more: bool,
    /// the first commit the record has counts for
    pub first: Option<u64>,
    /// the first commit the guard recorded itself, not a backfill
    pub recorded_from: Option<u64>,
}

/// The results at a recorded commit.
pub struct Results {
    /// the commit asked for, whose results are those of `validated`
    pub commit: u64,
    /// the last validated commit
    pub validated: u64,
    pub totals: Totals,
    /// the first commit of the record that is not older than its results
    pub origin: u64,
    /// `None`: more results than the record follows
    pub results: Option<Vec<(u128, Tracked)>>,
    pub groups: Vec<(Arc<Group>, u64)>,
}

/// The commit a backfill found a result introduced in.
#[derive(Clone, Default)]
struct Older {
    /// the last commit the backfill covers (`None`: there is no backfill)
    to: Option<u64>,
    since: FxHashMap<u128, Option<u64>>,
}

impl Older {
    /// Name the introducing commit of the results older than the record.
    fn fill(&self, origin: u64, key: u128, t: &mut Tracked) {
        // a result can go away and come back between the two when they do not meet
        if t.since.is_some() || self.to.is_none_or(|to| to + 1 != origin) {
            return;
        }
        t.since = match self.since.get(&key) {
            Some(s) => *s,
            // absent from the commit before the record began
            None => Some(origin),
        };
    }
}

/// The lines of the record as they were when it was made, to read without a lock.
pub struct QualityReader {
    live: Option<Source>,
    backfill: Option<Source>,
    older: Arc<Older>,
}

enum Source {
    File(std::fs::File, u64),
    Mem(Arc<Vec<u8>>),
}

impl Source {
    fn lines(self) -> Result<Box<dyn BufRead + Send>> {
        Ok(match self {
            Source::File(mut f, len) => {
                f.seek(SeekFrom::Start(0))?;
                Box::new(BufReader::with_capacity(1 << 16, f.take(len)))
            }
            Source::Mem(b) => {
                struct Shared(Arc<Vec<u8>>);
                impl AsRef<[u8]> for Shared {
                    fn as_ref(&self) -> &[u8] {
                        &self.0
                    }
                }
                Box::new(std::io::Cursor::new(Shared(b)))
            }
        })
    }
}

/// Read lines until `f` returns `false`.
fn replay(
    source: Source,
    check: &dyn Fn() -> Result<()>,
    mut f: impl FnMut(Line) -> Result<bool>,
) -> Result<()> {
    let mut lines = source.lines()?;
    let mut buf = Vec::new();
    let mut first = true;
    loop {
        check()?;
        buf.clear();
        if lines.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        let line: Line = serde_json::from_slice(&buf).map_err(corrupt)?;
        if std::mem::take(&mut first) {
            header(&line)?;
            continue;
        }
        if !f(line)? {
            return Ok(());
        }
    }
}

fn header(line: &Line) -> Result<()> {
    match line {
        Line::Header { format, .. } if *format == FORMAT => Ok(()),
        Line::Header { format, .. } => Err(Error::unsupported(format!(
            "the validation record has format {format}, and this build reads format {FORMAT}"
        ))),
        _ => Err(corrupt("no header")),
    }
}

impl QualityReader {
    /// The entries of a range, from the backfill and the record.
    pub fn timeline(self, r: &TimelineRange, check: &dyn Fn() -> Result<()>) -> Result<Timeline> {
        let mut out = Timeline::default();
        let mut kept: VecDeque<TimelineEntry> = VecDeque::new();
        // the commits before the record's own first one come from the backfill
        let mut push = |e: TimelineEntry, out: &mut Timeline| {
            if e.commit < r.from || e.commit > r.to {
                return;
            }
            if kept.len() == r.limit {
                kept.pop_front();
                out.more = true;
            }
            kept.push_back(e);
        };
        let live_first = match &self.live {
            Some(Source::File(f, len)) => first_commit(Source::File(f.try_clone()?, *len))?,
            Some(Source::Mem(b)) => first_commit(Source::Mem(b.clone()))?,
            None => None,
        };
        out.recorded_from = live_first;
        if let Some(b) = self.backfill {
            let mut state = Replay::default();
            replay(b, check, |line| {
                if let Some(step) = state.apply(line, r.keys)? {
                    let mut e = step.entry;
                    if live_first.is_some_and(|f| e.commit >= f) {
                        return Ok(false);
                    }
                    e.backfilled = true;
                    out.first.get_or_insert(e.commit);
                    push(e, &mut out);
                }
                Ok(true)
            })?;
        }
        if let Some(l) = self.live {
            let mut state = Replay::default();
            replay(l, check, |line| {
                let checkpoint = matches!(
                    line,
                    Line::State {
                        checkpoint: true,
                        ..
                    }
                );
                let step = state.apply(line, r.keys)?;
                if checkpoint {
                    out.first.get_or_insert(state.covered.unwrap_or_default());
                }
                if let Some(step) = step {
                    let e = step.entry;
                    if e.commit > r.to {
                        return Ok(false);
                    }
                    if e.totals.is_some() {
                        out.first.get_or_insert(e.commit);
                    }
                    push(e, &mut out);
                }
                Ok(true)
            })?;
        }
        out.entries = kept.into();
        Ok(out)
    }

    /// The results at `commit`, or `None` when the record does not cover it.
    pub fn results_at(
        self,
        commit: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<Results>> {
        let older = self.older;
        let mut found = None;
        for (backfill, source) in [(true, self.backfill), (false, self.live)] {
            let Some(source) = source else { continue };
            let mut state = Replay::default();
            replay(source, check, |line| {
                if line.commit().is_some_and(|c| c > commit) {
                    return Ok(false);
                }
                state.apply(line, false)?;
                Ok(true)
            })?;
            // a commit after the backfill's last one is only covered by the record
            if state.synced && state.covered == Some(commit) {
                found = Some((backfill, state));
            }
        }
        Ok(found.and_then(|(backfill, state)| {
            state.results_of(commit, (!backfill).then_some(&*older), |_| true)
        }))
    }
}

fn first_commit(source: Source) -> Result<Option<u64>> {
    let mut first = None;
    replay(source, &|| Ok(()), |line| {
        first = line.commit();
        Ok(false)
    })?;
    Ok(first)
}

impl Replay {
    fn results_of(
        &self,
        commit: u64,
        older: Option<&Older>,
        keep: impl Fn(&Tracked) -> bool,
    ) -> Option<Results> {
        let (validated, totals) = self.last?;
        Some(Results {
            commit,
            validated,
            totals,
            origin: self.origin,
            results: self.results.as_ref().map(|rs| {
                rs.iter()
                    .filter(|(_, t)| keep(t))
                    .map(|(k, t)| {
                        let mut t = t.clone();
                        if let Some(o) = older {
                            o.fill(self.origin, *k, &mut t);
                        }
                        (*k, t)
                    })
                    .collect()
            }),
            groups: self.top_groups(),
        })
    }
}

// ------------------------------------------------------------------ the record ------

struct Sink {
    /// the file, or `None` for a record in memory
    path: Option<PathBuf>,
    mem: Arc<Vec<u8>>,
    file: Option<std::fs::File>,
    /// the bytes of the record: what the file holds past them was cut off
    len: u64,
    lines: usize,
    compact_at: u64,
}

impl Sink {
    fn new(path: Option<PathBuf>) -> Sink {
        Sink {
            path,
            mem: Arc::default(),
            file: None,
            len: 0,
            lines: 0,
            compact_at: COMPACT_BYTES,
        }
    }

    fn source(&self) -> Result<Option<Source>> {
        if self.len == 0 {
            return Ok(None);
        }
        Ok(Some(match &self.path {
            Some(p) => Source::File(std::fs::File::open(p)?, self.len),
            None => Source::Mem(self.mem.clone()),
        }))
    }

    /// Append `bytes`, or leave the record as it was.
    fn append(&mut self, bytes: &[u8]) -> Result<()> {
        match &self.path {
            None => Arc::make_mut(&mut self.mem).extend_from_slice(bytes),
            Some(p) => {
                let written = (|| -> std::io::Result<std::fs::File> {
                    let mut f = match self.file.take() {
                        Some(f) => f,
                        None => std::fs::OpenOptions::new()
                            .create(true)
                            .truncate(false)
                            .read(true)
                            .write(true)
                            .open(p)?,
                    };
                    // a torn line, or lines of commits the store no longer has
                    if f.metadata()?.len() != self.len {
                        f.set_len(self.len)?;
                    }
                    f.seek(SeekFrom::Start(self.len))?;
                    f.write_all(bytes)?;
                    Ok(f)
                })();
                self.file = Some(written?);
            }
        }
        self.len += bytes.len() as u64;
        self.lines += bytes.iter().filter(|b| **b == b'\n').count();
        Ok(())
    }

    fn replace(&mut self, bytes: Vec<u8>) -> Result<()> {
        self.len = bytes.len() as u64;
        self.lines = bytes.iter().filter(|b| **b == b'\n').count();
        self.file = None;
        match &self.path {
            Some(p) => crate::store::write_atomic(p, &bytes)?,
            None => self.mem = Arc::new(bytes),
        }
        self.compact_at = COMPACT_BYTES.max(self.len.saturating_mul(2));
        Ok(())
    }
}

struct Inner {
    sink: Sink,
    state: Replay,
    backfill: Sink,
    older: Arc<Older>,
    /// identifies the installed configuration
    config: String,
    /// why the record cannot be read or written, such as a newer format
    broken: Option<String>,
    /// a write that bypassed the guard and is not published
    bypassed: Option<u64>,
}

/// The quality record of one guard.
pub struct QualityLog {
    language: GuardLanguage,
    inner: Mutex<Inner>,
}

/// What a checked commit adds to the record once it is published.
#[derive(Clone, Debug, Default)]
pub enum Staged {
    /// nothing: the record does not know the state before the commit
    #[default]
    Nothing,
    /// the commit cannot change the results
    Carry,
    Delta(Box<QualityDelta>, Totals),
}

impl QualityLog {
    /// The record in `root`, or a new one in memory. `head` is the store's last commit,
    /// and `config` identifies the guard's configuration.
    pub fn open(
        language: GuardLanguage,
        root: Option<&Path>,
        head: u64,
        config: &str,
    ) -> QualityLog {
        let mut inner = Inner {
            sink: Sink::new(root.map(|r| r.join(file_name(language)))),
            state: Replay::default(),
            backfill: Sink::new(root.map(|r| r.join(backfill_name(language)))),
            older: Arc::default(),
            config: config.to_string(),
            broken: None,
            bypassed: None,
        };
        if root.is_some()
            && let Err(e) = inner.load(head)
        {
            tracing::warn!(
                target: "sparkles::guard::quality",
                "the validation record is not used: {e}"
            );
            inner.broken = Some(e.to_string());
        }
        QualityLog {
            language,
            inner: Mutex::new(inner),
        }
    }

    pub fn language(&self) -> GuardLanguage {
        self.language
    }

    /// Why the record is not used, if it is not.
    pub fn broken(&self) -> Option<String> {
        self.inner.lock().broken.clone()
    }

    /// A copy of the record up to `commit`, in memory, for a branch that forks there.
    pub fn fork(&self, commit: u64) -> QualityLog {
        let inner = self.inner.lock();
        let fork = QualityLog::open(self.language, None, commit, &inner.config);
        let copy = |from: &Sink| -> Result<Vec<u8>> {
            let mut out = Vec::new();
            if let Some(s) = from.source()? {
                s.lines()?.read_to_end(&mut out)?;
            }
            Ok(out)
        };
        if inner.broken.is_none() {
            let mut to = fork.inner.lock();
            let loaded = copy(&inner.sink).and_then(|live| {
                let old = copy(&inner.backfill)?;
                to.sink.mem = Arc::new(live);
                to.backfill.mem = Arc::new(old);
                to.load(commit)
            });
            if let Err(e) = loaded {
                tracing::warn!(
                    target: "sparkles::guard::quality",
                    "a branch starts without the validation record: {e}"
                );
                to.reset();
            }
        }
        fork
    }

    /// Whether the record knows the results at `commit`, so that a write on it can be
    /// recorded as a difference. A record that cannot be used never asks for a full
    /// validation, so it also answers `true`.
    pub fn knows(&self, commit: u64) -> bool {
        let i = self.inner.lock();
        i.broken.is_some() || i.knows(commit)
    }

    /// Record the state a configuration was installed with. A result the state before it
    /// had keeps its introducing commit.
    pub fn establish(&self, commit: u64, config: &str, results: Vec<QualityResult>, t: Totals) {
        let mut i = self.inner.lock();
        i.config = config.to_string();
        let r = i.establish(self.language, commit, results, t);
        i.logged(r);
    }

    /// The guard was installed with `config` and no validation. When the record was
    /// written with another configuration, the next relevant write is validated in full.
    pub fn set_expected(&self, config: &str) {
        self.inner.lock().config = config.to_string();
    }

    /// Record a published commit.
    pub fn committed(&self, commit: u64, staged: Staged) {
        let mut i = self.inner.lock();
        if i.broken.is_some() {
            return;
        }
        i.bypassed = None;
        let r = match staged {
            Staged::Nothing => Ok(()),
            Staged::Carry if i.knows(commit.saturating_sub(1)) => i.write(Line::Carry(commit)),
            Staged::Carry => Ok(()),
            Staged::Delta(d, t) => i.record(self.language, commit, *d, t),
        };
        i.logged(r);
    }

    /// Record a published commit the guard did not judge.
    pub fn unjudged(&self, commit: u64) {
        let mut i = self.inner.lock();
        let reason = if i.bypassed.take() == Some(commit) {
            GapReason::Bypassed
        } else {
            GapReason::Unrecorded
        };
        // without a state there is nothing a gap interrupts
        if i.broken.is_some() || i.state.last.is_none() {
            return;
        }
        let r = i.write(Line::Gap { commit, reason });
        i.logged(r);
    }

    /// A write that will be `commit` bypasses the guard.
    pub fn bypassing(&self, commit: u64) {
        self.inner.lock().bypassed = Some(commit);
    }

    /// Sync the record's file, when the store closes.
    pub fn sync(&self) {
        if let Some(f) = &self.inner.lock().sink.file
            && let Err(e) = f.sync_data()
        {
            tracing::warn!(target: "sparkles::guard::quality", "cannot sync the validation record: {e}");
        }
    }

    /// The record as it is now.
    pub fn reader(&self) -> Result<QualityReader> {
        let i = self.inner.lock();
        i.usable()?;
        Ok(QualityReader {
            live: i.sink.source()?,
            backfill: i.backfill.source()?,
            older: i.older.clone(),
        })
    }

    /// The results of the head `commit` that `keep` accepts, when the record knows them.
    pub fn head(&self, commit: u64, keep: impl Fn(&Tracked) -> bool) -> Result<Option<Results>> {
        let i = self.inner.lock();
        i.usable()?;
        Ok(if i.knows(commit) {
            i.state.results_of(commit, Some(&i.older), keep)
        } else {
            None
        })
    }

    /// The first commit of the record itself.
    pub fn first_commit(&self) -> Result<Option<u64>> {
        let source = {
            let i = self.inner.lock();
            i.usable()?;
            i.sink.source()?
        };
        source.map_or(Ok(None), first_commit)
    }

    /// The configuration the record was last written with.
    pub fn config(&self) -> String {
        self.inner.lock().config.clone()
    }

    /// Put the entries of `from`, a record in memory that covers the commits up to `to`,
    /// in front of this one, in place of an earlier backfill. Refused when the guard's
    /// configuration changed meanwhile.
    pub fn set_backfill(&self, from: &QualityLog, to: u64) -> Result<()> {
        let (bytes, config) = {
            let f = from.inner.lock();
            f.usable()?;
            (f.sink.mem.as_ref().clone(), f.config.clone())
        };
        let mut i = self.inner.lock();
        i.usable()?;
        if i.config != config {
            return Err(Error::Conflict(
                "the write-time validation changed while the backfill ran".into(),
            ));
        }
        i.backfill.replace(bytes)?;
        i.load_older(to)
    }
}

impl Inner {
    fn usable(&self) -> Result<()> {
        match &self.broken {
            Some(why) => Err(Error::unsupported(format!(
                "the validation record is not used: {why}"
            ))),
            None => Ok(()),
        }
    }

    fn knows(&self, commit: u64) -> bool {
        self.state.synced && self.state.covered == Some(commit) && self.state.config == self.config
    }

    fn reset(&mut self) {
        self.sink = Sink::new(self.sink.path.take());
        self.backfill = Sink::new(self.backfill.path.take());
        self.state = Replay::default();
        self.older = Arc::default();
    }

    fn logged(&mut self, r: Result<()>) {
        if let Err(e) = r {
            // the state stays at the last line written, so the commit is a gap
            tracing::warn!(target: "sparkles::guard::quality", "cannot record a validation: {e}");
        }
    }

    /// Read the record's lines, up to the first one that is torn or belongs to a commit
    /// after `head`.
    fn load(&mut self, head: u64) -> Result<()> {
        let source = match &self.sink.path {
            Some(p) => match std::fs::File::open(p) {
                Ok(f) => {
                    let len = f.metadata()?.len();
                    Some(Source::File(f, len))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            },
            None => (!self.sink.mem.is_empty()).then(|| Source::Mem(self.sink.mem.clone())),
        };
        if let Some(source) = source {
            let mut lines = source.lines()?;
            let mut buf = Vec::new();
            let mut first = true;
            loop {
                buf.clear();
                if lines.read_until(b'\n', &mut buf)? == 0 || buf.last() != Some(&b'\n') {
                    break;
                }
                let Ok(line) = serde_json::from_slice::<Line>(&buf) else {
                    // a later format may have a header this build cannot read
                    if first && let Some(e) = newer_header(&buf) {
                        return Err(e);
                    }
                    break;
                };
                if std::mem::take(&mut first) {
                    header(&line)?;
                } else if line.commit().is_some_and(|c| c > head) {
                    break;
                } else {
                    // a line that does not follow from those before it leaves the state
                    // half changed: the whole record is refused rather than guessed at
                    self.state.apply(line, false)?;
                }
                self.sink.len += buf.len() as u64;
                self.sink.lines += 1;
            }
            self.sink.compact_at = COMPACT_BYTES.max(self.sink.len.saturating_mul(2));
            if self.sink.path.is_none() {
                Arc::make_mut(&mut self.sink.mem).truncate(self.sink.len as usize);
            }
        }
        let backfill = match &self.backfill.path {
            Some(p) => match std::fs::metadata(p) {
                Ok(m) => m.len(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                Err(e) => return Err(e.into()),
            },
            None => self.backfill.mem.len() as u64,
        };
        self.backfill.len = backfill;
        if backfill > 0
            && let Err(e) = self.load_older(head)
        {
            tracing::warn!(target: "sparkles::guard::quality", "the backfilled entries are not used: {e}");
            self.backfill.len = 0;
        }
        Ok(())
    }

    /// Index the last state of the backfill.
    fn load_older(&mut self, to: u64) -> Result<()> {
        let Some(source) = self.backfill.source()? else {
            self.older = Arc::default();
            return Ok(());
        };
        let mut state = Replay::default();
        replay(source, &|| Ok(()), |line| {
            if line.commit().is_some_and(|c| c > to) {
                return Ok(false);
            }
            state.apply(line, false)?;
            Ok(true)
        })?;
        self.older = Arc::new(Older {
            to: state.covered,
            // a backfill of more results than the record follows names none of them
            since: state
                .results
                .iter()
                .flatten()
                .map(|(k, t)| (*k, t.since))
                .collect(),
        });
        if state.results.is_none() {
            self.older = Arc::default();
        }
        Ok(())
    }

    /// Append a line and apply it to the state.
    fn write(&mut self, line: Line) -> Result<()> {
        self.usable()?;
        let bytes = line.bytes()?;
        if self.sink.len == 0 {
            return Err(corrupt("no state to continue from"));
        }
        self.sink.append(&bytes)?;
        if let Err(e) = self.state.apply(line, false) {
            self.broken = Some(e.to_string());
            return Err(e);
        }
        if self.sink.lines > COMPACT_LINES || self.sink.len > self.sink.compact_at {
            self.compact()?;
        }
        Ok(())
    }

    fn establish(
        &mut self,
        language: GuardLanguage,
        commit: u64,
        results: Vec<QualityResult>,
        totals: Totals,
    ) -> Result<()> {
        self.usable()?;
        if self.state.covered.is_some_and(|c| c > commit) {
            return Err(corrupt("a state before the last recorded commit"));
        }
        let fits = fits(&results);
        let groups = if fits {
            Vec::new()
        } else {
            groups_of(&results)
        };
        let stored = fits.then(|| {
            let mut out: Vec<Stored> = merge(results)
                .into_iter()
                .map(|(k, (r, n))| {
                    let since = self
                        .state
                        .results
                        .as_ref()
                        .and_then(|rs| rs.get(&k))
                        .and_then(|t| t.since);
                    stored(r, n, since)
                })
                .collect();
            out.sort_by(|a, b| a.key.cmp(&b.key));
            out
        });
        let line = Line::State {
            commit,
            config: self.config.clone(),
            origin: commit,
            checkpoint: false,
            totals,
            results: stored,
            groups,
        };
        if self.sink.len == 0 {
            let header = Line::Header {
                format: FORMAT,
                language: language.name().into(),
            };
            let mut bytes = header.bytes()?;
            bytes.extend(line.bytes()?);
            // the entries before a record that is gone are not those before this one
            if let Some(p) = &self.backfill.path {
                match std::fs::remove_file(p) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
            self.backfill = Sink::new(self.backfill.path.take());
            self.older = Arc::default();
            self.sink.append(&bytes)?;
            self.state.apply(line, false)?;
            return Ok(());
        }
        self.write(line)
    }

    fn record(
        &mut self,
        language: GuardLanguage,
        commit: u64,
        mut d: QualityDelta,
        totals: Totals,
    ) -> Result<()> {
        // the first state, one validated with another configuration, or one whose
        // predecessor had too many results to compare with
        let comparable = self.state.last.is_some()
            && self.state.config == self.config
            && self.state.results.is_some();
        if d.full && !comparable {
            if self.state.results.is_none() && self.state.last.is_some() && !fits(&d.after) {
                return self.write(self.counts_only(commit, &d, totals)?);
            }
            return self.establish(language, commit, d.after, totals);
        }
        if !d.full && !self.knows(commit.saturating_sub(1)) {
            return Err(corrupt("a difference to an unknown state"));
        }
        if self.state.results.is_none() || (d.full && !fits(&d.after)) {
            return self.write(self.counts_only(commit, &d, totals)?);
        }
        let results = self.state.results.as_ref().expect("checked");
        let mut left: FxHashMap<u128, u32> = FxHashMap::default();
        if d.full {
            left.extend(results.iter().map(|(k, t)| (*k, t.count)));
        } else {
            for r in &d.before {
                *left.entry(r.key).or_default() += 1;
            }
            if !d.roots.is_empty() {
                for (k, t) in results {
                    if d.roots.iter().any(|r| **r == *t.root) {
                        left.insert(*k, t.count);
                    }
                }
            }
        }
        let mut introduced = Vec::new();
        let mut updated = Vec::new();
        for (k, (r, n)) in merge(std::mem::take(&mut d.after)) {
            let had = left.remove(&k).unwrap_or(0);
            if n > had {
                introduced.push((k, r, n - had));
            } else if had > n {
                left.insert(k, had - n);
            } else if n == 1
                && results
                    .get(&k)
                    .is_some_and(|t| t.count == 1 && *t.json != *r.json)
            {
                updated.push(stored(r, n, None));
            }
        }
        updated.sort_by(|a, b| a.key.cmp(&b.key));
        let bytes: usize = introduced.iter().map(|(_, r, _)| r.json.len()).sum();
        if !d.full
            && (results.len() + introduced.len() > MAX_RESULTS + left.len()
                || self.state.result_bytes + bytes > MAX_RESULT_BYTES)
        {
            return self.write(self.counts_only(commit, &d, totals)?);
        }
        introduced.sort_by_key(|(k, _, _)| *k);
        let mut resolved: Vec<_> = left.into_iter().collect();
        resolved.sort_unstable();
        // a result that is not in the state would make the record wrong from here on
        if resolved
            .iter()
            .any(|(k, n)| results.get(k).is_none_or(|t| t.count < *n))
        {
            self.state.synced = false;
            return Err(corrupt(
                "the state before the write differs from the record",
            ));
        }
        let line = Line::Entry {
            commit,
            base: self.state.last.expect("checked").0,
            totals,
            introduced: Some(
                introduced
                    .into_iter()
                    .map(|(_, r, n)| stored(r, n, None))
                    .collect(),
            ),
            resolved: resolved
                .into_iter()
                .map(|(k, n)| (key_text(k), n))
                .collect(),
            updated,
            groups: Vec::new(),
        };
        self.write(line)
    }

    /// An entry without results, for a state with more than the record follows.
    fn counts_only(&self, commit: u64, d: &QualityDelta, totals: Totals) -> Result<Line> {
        Ok(Line::Entry {
            commit,
            base: self
                .state
                .last
                .ok_or_else(|| corrupt("no state to continue from"))?
                .0,
            totals,
            introduced: None,
            resolved: Vec::new(),
            updated: Vec::new(),
            groups: if d.full {
                groups_of(&d.after)
            } else {
                Vec::new()
            },
        })
    }

    /// Rewrite the record without its oldest lines.
    fn compact(&mut self) -> Result<()> {
        let head = self.state.covered.unwrap_or_default();
        let by_size = self.sink.len > self.sink.compact_at;
        let Some(source) = self.sink.source()? else {
            return Ok(());
        };
        let total = self.sink.lines;
        let mut state = Replay::default();
        let mut out = None::<Vec<u8>>;
        let mut head_line = Vec::new();
        let mut n = 0;
        let mut lines = source.lines()?;
        let mut buf = Vec::new();
        let mut carry = Vec::new();
        loop {
            buf.clear();
            if lines.read_until(b'\n', &mut buf)? == 0 {
                break;
            }
            n += 1;
            let line: Line = serde_json::from_slice(&buf).map_err(corrupt)?;
            let Some(commit) = line.commit() else {
                head_line.clone_from(&buf);
                continue;
            };
            let keep = if by_size {
                n > total / 2
            } else {
                commit + KEEP_COMMITS > head
            };
            // the kept lines continue from the state before the first of them, which
            // must not be one that a gap follows
            if out.is_none() && keep && state.synced {
                let mut o = head_line.clone();
                o.extend(
                    state
                        .state_line(true)
                        .ok_or_else(|| corrupt("no state to keep"))?
                        .bytes()?,
                );
                out = Some(o);
            }
            if let Some(o) = &mut out {
                // the last commit of a run without changes stands for the run
                if matches!(line, Line::Carry(_)) {
                    carry.clone_from(&buf);
                } else {
                    let c = std::mem::take(&mut carry);
                    o.extend(c);
                    o.extend(&buf);
                }
            }
            state.apply(line, false)?;
        }
        if let Some(mut o) = out {
            o.extend(carry);
            self.sink.replace(o)?;
        } else {
            self.sink.compact_at = self.sink.len.saturating_mul(2);
        }
        Ok(())
    }
}

fn newer_header(buf: &[u8]) -> Option<Error> {
    let v: serde_json::Value = serde_json::from_slice(buf).ok()?;
    let format = v.get("header")?.get("format")?.as_u64()?;
    (format > u64::from(FORMAT)).then(|| {
        Error::unsupported(format!(
            "the validation record has format {format}, and this build reads format {FORMAT}"
        ))
    })
}

fn stored(r: QualityResult, count: u32, since: Option<u64>) -> Stored {
    Stored {
        key: key_text(r.key),
        group: r.group,
        root: r.root,
        severity: r.severity,
        focus: r.focus,
        count,
        since,
        json: raw(r.json),
    }
}

/// Equal results together, with how many there are.
fn merge(results: Vec<QualityResult>) -> FxHashMap<u128, (QualityResult, u32)> {
    let mut out: FxHashMap<u128, (QualityResult, u32)> = FxHashMap::default();
    for r in results {
        out.entry(r.key).and_modify(|e| e.1 += 1).or_insert((r, 1));
    }
    out
}

fn fits(results: &[QualityResult]) -> bool {
    results.len() <= MAX_RESULTS
        && results
            .iter()
            .map(|r| r.json.len() + r.focus.len())
            .sum::<usize>()
            <= MAX_RESULT_BYTES
}

fn groups_of(results: &[QualityResult]) -> Vec<(Group, u64)> {
    let mut by: BTreeMap<&Group, u64> = BTreeMap::new();
    for r in results {
        *by.entry(&r.group).or_default() += 1;
    }
    let mut v: Vec<_> = by.into_iter().map(|(g, n)| (g.clone(), n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(MAX_GROUPS);
    v
}

#[cfg(test)]
#[path = "quality_tests.rs"]
mod tests;
