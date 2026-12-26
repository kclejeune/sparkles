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
//! recorded state. A result found after such commits was introduced in one of them or in
//! the commit it was found in, so it keeps the last commit that was observed without it.

use super::{CommitGuard, GuardLanguage, Severity, SeverityCounts, Strategy, ValidationSummary};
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
/// at commit 0, so it does not. A replica validates nothing, so it does not either.
pub const FILES: [&str; 4] = [
    SHACL_FILE,
    SHEX_FILE,
    SHACL_BACKFILL_FILE,
    SHEX_BACKFILL_FILE,
];

/// The commits whose entries a compaction keeps. A record past [`COMPACT_BYTES`] keeps the
/// newer half of its lines, which can be fewer commits.
pub const KEEP_COMMITS: u64 = 10_000;
/// Lines past which the record is rewritten to its last [`KEEP_COMMITS`] commits.
const COMPACT_LINES: usize = 20_000;
/// The size past which the record also drops the older half of its lines.
const COMPACT_BYTES: u64 = 32 << 20;
/// The results of the head the record follows one by one, with equal ones counted each.
/// Past it, only their counts are recorded until a full validation finds fewer.
pub const MAX_RESULTS: usize = 50_000;
/// The bytes of those results: for each its JSON, its focus node and the text of its group
/// and its shape. Results share the text of a group in memory, but each line of the record
/// repeats it.
const MAX_RESULT_BYTES: usize = 32 << 20;
/// What a line takes while it is read, as a multiple of its length: the text and what it
/// is parsed into.
const PARSED: usize = 5;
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

/// The languages that have a record.
const LANGUAGES: [GuardLanguage; 2] = [GuardLanguage::Shacl, GuardLanguage::Shex];

fn remove_language(root: &Path, language: GuardLanguage) -> Result<()> {
    for f in [file_name(language), backfill_name(language)] {
        match std::fs::remove_file(root.join(f)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Whether the configuration in `root` keeps the record of `language`. One that cannot be
/// read may.
fn configured(root: &Path, language: GuardLanguage) -> bool {
    let bytes = match std::fs::read(root.join(super::config::CONFIG_FILE)) {
        Ok(b) => b,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return true;
    };
    let keeps = |e: &serde_json::Value| {
        let named = match e["language"].as_str() {
            Some(l) => l == language.name(),
            // format 1
            None => matches!(language, GuardLanguage::Shacl),
        };
        named && e["record"].as_bool() != Some(false)
    };
    match v["guards"].as_array() {
        Some(guards) => guards.iter().any(keeps),
        None => keeps(&v),
    }
}

/// Before a configuration that keeps the records of `keep` is written: remove the files
/// of those that the installed one does not keep, such as files whose removal failed when
/// the record was turned off. A record that is turned on starts anew, so an error here
/// must refuse the configuration. Nothing that is installed uses these files.
pub fn clear_unused(
    root: Option<&Path>,
    previous: Option<&dyn CommitGuard>,
    keep: &[GuardLanguage],
) -> Result<()> {
    let Some(root) = root else { return Ok(()) };
    for language in keep {
        let kept = match previous {
            Some(g) => g.quality(*language).is_some(),
            None => configured(root, *language),
        };
        if !kept {
            remove_language(root, *language)?;
        }
    }
    Ok(())
}

/// While a guard that keeps the records of `keep` replaces `previous`: end the other
/// records. Their files stay until [`remove_unused`], and a backfill that still runs
/// cannot write them again.
pub fn retire_unused(previous: Option<&dyn CommitGuard>, keep: &[GuardLanguage]) {
    for language in LANGUAGES {
        if !keep.contains(&language)
            && let Some(log) = previous.and_then(|g| g.quality(language))
        {
            log.retire();
        }
    }
}

/// Remove the files of the records that are not in `keep`, once the configuration without
/// them is durable. Files that cannot be removed are removed when the store opens, or at
/// the latest by [`clear_unused`].
pub fn remove_unused(root: Option<&Path>, keep: &[GuardLanguage]) {
    let Some(root) = root else { return };
    for language in LANGUAGES {
        if !keep.contains(&language)
            && let Err(e) = remove_language(root, language)
        {
            tracing::warn!(
                target: "sparkles::guard::quality",
                "cannot remove a validation record that is turned off: {e}"
            );
        }
    }
}

/// Remove every record from the staged directory of a replica. A backup holds the records
/// of the node that made it, and so does a capture that an older release made.
pub fn remove_inherited(root: &Path) -> Result<()> {
    LANGUAGES
        .into_iter()
        .try_for_each(|language| remove_language(root, language))
}

/// Whether `name` is a file of the quality record.
pub fn is_record(name: &str) -> bool {
    FILES.contains(&name)
}

/// Whether a crash can leave the end of the file `name` torn. A backfill is only ever
/// replaced as a whole, so one with a torn end is damaged.
fn appended(name: &str) -> bool {
    [SHACL_FILE, SHEX_FILE].contains(&name)
}

/// What is wrong with a last line without an end, unless a crash explains it.
fn torn(line: &[u8], first: bool, appended: bool) -> Result<()> {
    if !appended {
        return Err(corrupt("the last line has no end"));
    }
    match first.then(|| newer_header(line)).flatten() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// The bytes of the record file `name` for a branch that forks at `head`, without the
/// lines of later commits. Refuses a file in a format this build does not read.
pub fn forked(name: &str, mut bytes: Vec<u8>, head: u64) -> Result<Vec<u8>> {
    let appended = appended(name);
    let mut kept = 0;
    for (i, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
        if line.last() != Some(&b'\n') {
            torn(line, i == 0, appended)?;
            break;
        }
        match parse(line, i == 0) {
            Ok(l) if i == 0 => header(&l)?,
            Ok(l) if l.commit().is_some_and(|c| c > head) => break,
            Ok(_) => {}
            // what a crash left behind, as in `scan`
            Err(_) if appended && i > 0 => break,
            Err(e) => return Err(e),
        }
        kept += line.len();
    }
    bytes.truncate(kept);
    Ok(bytes)
}

/// Check that this build reads the record files of a database directory, by their
/// headers, and that a backfill has its end.
pub fn check_files(root: &Path) -> Result<()> {
    for f in FILES {
        let file = match std::fs::File::open(root.join(f)) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        check_file(file, appended(f)).map_err(|e| match e {
            Error::Unsupported(why) => Error::unsupported(format!("{f}: {why}")),
            Error::Corrupt(why) => Error::Corrupt(format!("{f}: {why}")),
            e => e,
        })?;
    }
    Ok(())
}

fn check_file(file: std::fs::File, appended: bool) -> Result<()> {
    let mut r = BufReader::new(file);
    let mut line = Vec::new();
    if r.read_until(b'\n', &mut line)? == 0 {
        return Ok(());
    }
    if line.last() != Some(&b'\n') {
        return torn(&line, true, appended);
    }
    header(&parse(&line, true)?)?;
    if !appended {
        let mut last = [0];
        r.seek(SeekFrom::End(-1))?;
        r.read_exact(&mut last)?;
        if last != *b"\n" {
            return torn(&last, false, appended);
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

impl Group {
    fn size(&self) -> usize {
        self.shape.len() + self.component.len() + self.path.as_ref().map_or(0, String::len)
    }

    /// The bytes one copy takes.
    fn held(&self) -> usize {
        self.size() + std::mem::size_of::<Group>()
    }
}

/// One validation result, as a guard gives it to the record.
#[derive(Clone, Debug)]
pub struct QualityResult {
    /// what identifies the result across states ([`result_key`])
    pub key: u128,
    pub group: Arc<Group>,
    /// the named shape with a target that was validated, empty when it is anonymous
    pub root: Arc<str>,
    pub severity: Severity,
    /// the focus node in N-Triples syntax
    pub focus: String,
    /// the result in the JSON of the validation routes (empty for a result of the state
    /// before a write, which the record already has)
    pub json: String,
}

/// The order of equal results. The record keeps the details of the last one.
type Rank<'a> = (usize, &'a str, &'a str, &'a Group);

impl QualityResult {
    /// The bytes it counts with against [`MAX_RESULT_BYTES`].
    fn size(&self) -> usize {
        self.json.len() + self.focus.len() + self.group.size() + self.root.len()
    }

    /// Larger results come later, and the other fields make the order total.
    fn rank(&self) -> Rank<'_> {
        (self.size(), &*self.json, &*self.root, &*self.group)
    }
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

/// Results of a state, or their counts when they are more than the record follows.
#[derive(Clone, Debug)]
pub enum Listed {
    Results(Vec<QualityResult>),
    /// every group with its results, or nothing when the groups are too large to count
    Counts(Vec<(Arc<Group>, u64)>),
}

impl Default for Listed {
    fn default() -> Listed {
        Listed::Results(Vec::new())
    }
}

impl From<Vec<QualityResult>> for Listed {
    fn from(results: Vec<QualityResult>) -> Listed {
        let mut c = Collector::default();
        for mut r in results {
            let json = std::mem::take(&mut r.json);
            c.push(r, || json);
        }
        c.finish()
    }
}

impl Listed {
    /// The results, unless they are more than the record follows.
    pub fn results(&self) -> Option<&[QualityResult]> {
        match self {
            Listed::Results(results) => Some(results),
            Listed::Counts(_) => None,
        }
    }

    /// The results of each group, unless the groups are not known.
    fn groups(&self) -> Option<GroupCounts> {
        match self {
            Listed::Counts(groups) if groups.is_empty() => None,
            Listed::Counts(groups) => Some(groups.iter().cloned().collect()),
            Listed::Results(results) => {
                let mut by = GroupCounts::new();
                for r in results {
                    count_group(&mut by, &r.group, 1);
                }
                Some(by)
            }
        }
    }
}

type GroupCounts = BTreeMap<Arc<Group>, u64>;

fn count_group(by: &mut GroupCounts, g: &Arc<Group>, n: u64) {
    match by.get_mut(g) {
        Some(m) => *m += n,
        None => {
            by.insert(g.clone(), n);
        }
    }
}

/// Collects the results of a state one at a time. Once they are more than the record
/// follows, it drops them and keeps only their counts, so that a validation with many
/// results never holds the JSON of all of them. Results of one group share it.
#[derive(Default)]
pub struct Collector {
    results: Vec<QualityResult>,
    /// what the results take in the record, which has equal ones with the size of the
    /// largest of them ([`merge`])
    bytes: usize,
    /// the largest size and the number of the results with each key
    sizes: FxHashMap<u128, (usize, usize)>,
    groups: GroupCounts,
    group_bytes: usize,
    /// the results are more than the record follows
    over: bool,
    /// and their groups are too large to count
    lost: bool,
}

impl Collector {
    /// Add `r`, whose JSON is only made when the result is kept.
    pub fn push(&mut self, mut r: QualityResult, json: impl FnOnce() -> String) {
        if self.lost {
            return;
        }
        match self.groups.get_key_value(&r.group) {
            Some((g, _)) => r.group = g.clone(),
            None => self.group_bytes += r.group.held(),
        }
        if self.group_bytes > MAX_RESULT_BYTES {
            *self = Collector {
                over: true,
                lost: true,
                ..Default::default()
            };
            return;
        }
        count_group(&mut self.groups, &r.group, 1);
        if self.over {
            return;
        }
        r.json = json();
        let (largest, n) = self.sizes.entry(r.key).or_default();
        let before = *largest * *n;
        *largest = r.size().max(*largest);
        *n += 1;
        self.bytes += *largest * *n - before;
        if self.results.len() >= MAX_RESULTS || self.bytes > MAX_RESULT_BYTES {
            self.over = true;
            self.results = Vec::new();
            self.sizes = FxHashMap::default();
        } else {
            self.results.push(r);
        }
    }

    pub fn finish(self) -> Listed {
        if self.over {
            Listed::Counts(self.groups.into_iter().collect())
        } else {
            Listed::Results(self.results)
        }
    }
}

/// How a validated write changed the results of the head.
#[derive(Clone, Debug, Default)]
pub struct QualityDelta {
    /// `after` holds every result of the state after the write
    pub full: bool,
    /// the results before the write at the nodes that were validated
    pub before: Listed,
    /// the named shapes that were validated in full after the write and not before it:
    /// every result the record has for them is a result before the write
    pub roots: Vec<String>,
    /// the results after the write at the nodes that were validated
    pub after: Listed,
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

/// Reads and writes a shared value as the value itself.
mod shared {
    use super::Arc;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<T, S>(v: &Arc<T>, s: S) -> Result<S::Ok, S::Error>
    where
        T: Serialize + ?Sized,
        S: Serializer,
    {
        (**v).serialize(s)
    }

    pub(super) fn deserialize<'de, T, D>(d: D) -> Result<Arc<T>, D::Error>
    where
        T: ?Sized,
        Box<T>: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Box::<T>::deserialize(d).map(Arc::from)
    }
}

/// A result in the file.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Stored {
    #[serde(rename = "k")]
    key: String,
    #[serde(rename = "g", with = "shared")]
    group: Arc<Group>,
    #[serde(
        rename = "s",
        default,
        skip_serializing_if = "unnamed",
        with = "shared"
    )]
    root: Arc<str>,
    #[serde(rename = "v")]
    severity: Severity,
    #[serde(rename = "f")]
    focus: String,
    #[serde(rename = "n", default = "one", skip_serializing_if = "is_one")]
    count: u32,
    /// the commit it was introduced in, in a [`Line::State`]
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    since: Option<u64>,
    /// the last commit observed without it, when that is not the one right before `since`
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    after: Option<u64>,
    /// [`Tracked::stale`], in a [`Line::State`]
    #[serde(rename = "u", default, skip_serializing_if = "std::ops::Not::not")]
    stale: bool,
    #[serde(rename = "r")]
    json: Box<RawValue>,
}

fn unnamed(root: &Arc<str>) -> bool {
    root.is_empty()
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
        /// failure of the same node and shape, what is left of equal results, or a larger
        /// result that is equal to them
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
    /// the first commit observed with it (`None`: before the record's origin)
    pub since: Option<u64>,
    /// the last commit before `since` that was observed without it, when commits between
    /// the two were not observed. `None`: `since` introduced it.
    pub after: Option<u64>,
    /// some of the equal results were resolved, and the record cannot tell whether this
    /// was the one with these details
    pub stale: bool,
    json: Box<str>,
}

impl Tracked {
    pub fn json(&self) -> &str {
        &self.json
    }

    /// [`QualityResult::size`]
    fn size(&self) -> usize {
        self.json.len() + self.focus.len() + self.group.size() + self.root.len()
    }

    /// [`QualityResult::rank`]
    fn rank(&self) -> Rank<'_> {
        (self.size(), &*self.json, &*self.root, &*self.group)
    }

    /// The bytes a copy takes.
    fn held(&self) -> usize {
        self.json.len() + self.focus.len() + std::mem::size_of::<(u128, Tracked)>()
    }
}

/// The state after the lines read so far.
#[derive(Clone, Default)]
struct Replay {
    /// the last commit with counts
    last: Option<(u64, Totals)>,
    /// the last commit a line covers
    covered: Option<u64>,
    /// the last commit whose results are known to be those of the state
    known: Option<u64>,
    /// the state is that of `covered`, and not of a commit before a gap
    synced: bool,
    config: String,
    origin: u64,
    /// `None`: more results than the record follows
    results: Option<FxHashMap<u128, Tracked>>,
    /// the size of `results`, with equal ones counted each
    result_bytes: usize,
    /// how many results `results` has, with equal ones counted each
    count: u64,
    groups: GroupCounts,
    /// the shapes of `results`, with how many of them each has
    roots: FxHashMap<Arc<str>, usize>,
}

/// What a replayed line says about its commit.
struct Step {
    entry: TimelineEntry,
}

fn corrupt(what: impl std::fmt::Display) -> Error {
    Error::Corrupt(format!("validation record: {what}"))
}

impl Replay {
    /// The shared copy of `r`, for one more result.
    fn root(&mut self, r: Arc<str>) -> Arc<str> {
        let r = match self.roots.get_key_value(&r) {
            Some((k, _)) => k.clone(),
            None => r,
        };
        *self.roots.entry(r.clone()).or_default() += 1;
        r
    }

    /// One result fewer has the shape `r`.
    fn unroot(&mut self, r: &Arc<str>) {
        if let Some(n) = self.roots.get_mut(r) {
            *n -= 1;
            if *n == 0 {
                self.roots.remove(r);
            }
        }
    }

    /// The shared copy of `g`.
    fn group(&self, g: Arc<Group>) -> Arc<Group> {
        match self.groups.get_key_value(&g) {
            Some((k, _)) => k.clone(),
            None => g,
        }
    }

    /// `n` results fewer are in `g`.
    fn ungroup(&mut self, g: &Arc<Group>, n: u64) -> Result<()> {
        let left = self
            .groups
            .get_mut(g)
            .ok_or_else(|| corrupt("a result without its group"))?;
        *left = left.saturating_sub(n);
        if *left == 0 {
            self.groups.remove(g);
        }
        Ok(())
    }

    /// The bytes the state holds, to check a replay against a limit.
    fn held(&self) -> usize {
        match &self.results {
            // with the groups of the results
            Some(rs) => self.result_bytes + rs.len() * std::mem::size_of::<(u128, Tracked)>(),
            None => self.groups.keys().map(|g| g.held()).sum(),
        }
    }

    /// The last commit the state is known for, when the one right before `commit` was not
    /// observed.
    fn unobserved(&self, commit: u64) -> Option<u64> {
        self.known.filter(|k| k + 1 < commit)
    }

    fn insert(&mut self, s: Stored, since: Option<u64>, after: Option<u64>) -> Result<Arc<Group>> {
        let key = parse_key(&s.key).ok_or_else(|| corrupt("invalid result key"))?;
        let results = self
            .results
            .as_mut()
            .ok_or_else(|| corrupt("a difference without a state"))?;
        let n = u64::from(s.count);
        // another result with the key: it counts under the one whose details are kept
        if let Some(t) = results.get_mut(&key) {
            t.count = t
                .count
                .checked_add(s.count)
                .ok_or_else(|| corrupt("too many equal results"))?;
            let (group, size) = (t.group.clone(), t.size());
            self.result_bytes += size * s.count as usize;
            self.count += n;
            count_group(&mut self.groups, &group, n);
            return Ok(group);
        }
        let group = self.group(s.group);
        count_group(&mut self.groups, &group, n);
        let t = Tracked {
            group: group.clone(),
            root: self.root(s.root),
            severity: s.severity,
            focus: s.focus.into(),
            count: s.count,
            since,
            after,
            stale: s.stale,
            json: s.json.into(),
        };
        self.count += n;
        self.result_bytes += t.size() * s.count as usize;
        if let Some(results) = &mut self.results {
            results.insert(key, t);
        }
        Ok(group)
    }

    fn remove(&mut self, key: u128, n: u32) -> Result<Arc<Group>> {
        let missing = || corrupt("a resolved result is not in the state");
        let results = self.results.as_mut().ok_or_else(missing)?;
        let t = results.get_mut(&key).ok_or_else(missing)?;
        let (group, size) = (t.group.clone(), t.size());
        t.count = t.count.checked_sub(n).ok_or_else(missing)?;
        t.stale = true;
        if t.count == 0
            && let Some(t) = results.remove(&key)
        {
            self.unroot(&t.root);
        }
        self.result_bytes = self.result_bytes.saturating_sub(size * n as usize);
        self.count = self.count.saturating_sub(u64::from(n));
        self.ungroup(&group, u64::from(n))?;
        Ok(group)
    }

    /// Give a result of the state the details of `s`. Its commits stay.
    fn update(&mut self, s: Stored) -> Result<()> {
        let missing = || corrupt("an updated result is not in the state");
        let key = parse_key(&s.key).ok_or_else(|| corrupt("invalid result key"))?;
        let group = self.group(s.group);
        let root = self.root(s.root);
        let results = self.results.as_mut().ok_or_else(missing)?;
        let t = results.get_mut(&key).ok_or_else(missing)?;
        let (n, before) = (t.count, t.size());
        let old_group = std::mem::replace(&mut t.group, group.clone());
        let old_root = std::mem::replace(&mut t.root, root);
        t.severity = s.severity;
        t.focus = s.focus.into();
        t.json = s.json.into();
        t.stale = false;
        let after = t.size();
        self.result_bytes =
            self.result_bytes.saturating_sub(before * n as usize) + after * n as usize;
        self.unroot(&old_root);
        count_group(&mut self.groups, &group, u64::from(n));
        self.ungroup(&old_group, u64::from(n))
    }

    fn set_groups(&mut self, groups: Vec<(Group, u64)>) {
        // the entries of a timeline share the groups that stay
        self.groups = groups
            .into_iter()
            .map(|(g, n)| (self.group(Arc::new(g)), n))
            .collect();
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
                if self.synced {
                    self.known = Some(c);
                }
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
                let reconfigured = before.is_some() && self.config != config;
                let base = self.last.map(|(c, _)| c);
                let after = self.unobserved(commit);
                let old = self.results.take();
                self.groups.clear();
                self.roots.clear();
                self.result_bytes = 0;
                self.count = 0;
                self.config = config;
                self.origin = origin;
                self.last = Some((commit, totals));
                self.covered = Some(commit);
                self.known = Some(commit);
                self.synced = true;
                match results {
                    Some(rs) => {
                        self.results = Some(FxHashMap::default());
                        for r in rs {
                            let (since, after) = (r.since, r.after);
                            self.insert(r, since, after)?;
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
                let mut e = TimelineEntry {
                    totals: Some(totals),
                    start: before.is_none(),
                    reconfigured,
                    truncated: self.results.is_none() || self.groups.len() > MAX_GROUPS,
                    by_group: self.top_groups(),
                    missed_before: missed,
                    ..TimelineEntry::at(commit)
                };
                if let (Some(old), Some(new)) = (&old, &self.results) {
                    e.base = base;
                    e.after = after;
                    e.compare(old, new, keys);
                }
                e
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
                let after = self.unobserved(commit);
                let mut e = TimelineEntry {
                    base: Some(base),
                    after,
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
                        self.update(r)?;
                    }
                    for r in introduced {
                        let n = u64::from(r.count);
                        let k = parse_key(&r.key).ok_or_else(|| corrupt("invalid result key"))?;
                        let g = self.insert(r, Some(commit), after)?;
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
                    self.roots.clear();
                    self.result_bytes = 0;
                    self.count = 0;
                    self.set_groups(groups);
                    e.truncated = true;
                }
                self.last = Some((commit, totals));
                self.covered = Some(commit);
                self.known = Some(commit);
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
                        group: t.group.clone(),
                        root: t.root.clone(),
                        severity: t.severity,
                        focus: t.focus.to_string(),
                        count: t.count,
                        since: t.since,
                        after: t.after,
                        stale: t.stale,
                        json: raw(t.json.to_string()),
                    })
                    .collect()
            }),
            groups: if self.results.is_none() {
                owned(self.top_groups())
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

fn top(groups: &GroupCounts) -> Vec<(Arc<Group>, u64)> {
    largest(groups.iter().map(|(g, n)| (g.clone(), *n)).collect())
}

/// [`top`] for a state without its results, or nothing when the groups together are too
/// large to count, as in a [`Collector`].
fn bounded(groups: &GroupCounts) -> Vec<(Arc<Group>, u64)> {
    if groups.keys().map(|g| g.held()).sum::<usize>() > MAX_RESULT_BYTES {
        return Vec::new();
    }
    top(groups)
}

/// Groups as a line has them.
fn owned(groups: Vec<(Arc<Group>, u64)>) -> Vec<(Group, u64)> {
    groups.into_iter().map(|(g, n)| ((*g).clone(), n)).collect()
}

// ------------------------------------------------------------------ timeline ------

/// One commit of the timeline.
#[derive(Clone, Debug, Default)]
pub struct TimelineEntry {
    pub commit: u64,
    /// the recorded commit `introduced` and `resolved` compare with
    pub base: Option<u64>,
    /// the last commit observed before this one, when the one right before was not. The
    /// introduced results then come from any of the commits since it.
    pub after: Option<u64>,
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

    /// Count what the state `new` has more and less than `old`, with the keys of the
    /// results when `keys`.
    fn compare(
        &mut self,
        old: &FxHashMap<u128, Tracked>,
        new: &FxHashMap<u128, Tracked>,
        keys: bool,
    ) {
        let more = |a: &FxHashMap<u128, Tracked>, b: &FxHashMap<u128, Tracked>| {
            let mut v: Vec<(u128, Arc<Group>, u64)> = a
                .iter()
                .filter_map(|(k, t)| {
                    let n = t.count.saturating_sub(b.get(k).map_or(0, |o| o.count));
                    (n > 0).then(|| (*k, t.group.clone(), u64::from(n)))
                })
                .collect();
            v.sort_unstable_by_key(|r| r.0);
            v
        };
        let (plus, minus) = (more(new, old), more(old, new));
        let sum = |v: &[(u128, Arc<Group>, u64)]| v.iter().map(|r| r.2).sum::<u64>();
        let (a, b) = (sum(&plus), sum(&minus));
        self.introduced_count = Some(a);
        self.resolved_count = Some(b);
        self.truncated |= keys && a.max(b) > MAX_KEYS as u64;
        let mut by = BTreeMap::<Arc<Group>, u64>::new();
        for (_, g, n) in &plus {
            *by.entry(g.clone()).or_default() += n;
        }
        self.introduced_groups = top(&by);
        if keys {
            let listed = |v: Vec<(u128, Arc<Group>, u64)>| {
                v.into_iter().take(MAX_KEYS).map(|r| (r.0, r.1)).collect()
            };
            self.introduced = listed(plus);
            self.resolved = listed(minus);
        }
    }

    /// The groups it names, each as often as it does.
    fn groups(&self) -> impl Iterator<Item = &Arc<Group>> {
        let counted = self.by_group.iter().chain(&self.introduced_groups);
        let keyed = self.introduced.iter().chain(&self.resolved);
        counted.map(|(g, _)| g).chain(keyed.map(|(_, g)| g))
    }

    /// The bytes it takes without the groups, which entries share.
    fn held(&self) -> usize {
        std::mem::size_of::<TimelineEntry>()
            + (self.by_group.len() + self.introduced_groups.len())
                * std::mem::size_of::<(Arc<Group>, u64)>()
            + (self.introduced.len() + self.resolved.len())
                * std::mem::size_of::<(u128, Arc<Group>)>()
    }
}

/// The latest entries of a range, with the bytes they hold.
#[derive(Default)]
struct Page {
    entries: VecDeque<TimelineEntry>,
    bytes: usize,
    /// how often the entries name each group, by its address: they keep it alive
    groups: FxHashMap<*const Group, usize>,
}

impl Page {
    fn push(&mut self, e: TimelineEntry) {
        self.bytes += e.held();
        for g in e.groups() {
            let n = self.groups.entry(Arc::as_ptr(g)).or_default();
            if *n == 0 {
                self.bytes += g.held();
            }
            *n += 1;
        }
        self.entries.push_back(e);
    }

    fn pop(&mut self) {
        let Some(e) = self.entries.pop_front() else {
            return;
        };
        self.bytes -= e.held();
        for g in e.groups() {
            let p = Arc::as_ptr(g);
            if let Some(n) = self.groups.get_mut(&p) {
                *n -= 1;
                if *n == 0 {
                    self.groups.remove(&p);
                    self.bytes -= g.held();
                }
            }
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
    /// the first commit the record or its backfill has counts for, whatever the range
    pub first: Option<u64>,
    /// the first commit the guard recorded itself, not a backfill
    pub recorded_from: Option<u64>,
    /// differs from that of any other state of the record
    pub revision: String,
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
    /// [`Tracked::since`] and [`Tracked::after`] of the results of that commit
    since: FxHashMap<u128, (Option<u64>, Option<u64>)>,
}

impl Older {
    /// Name the introducing commit of the results older than the record.
    fn fill(&self, origin: u64, key: u128, t: &mut Tracked) {
        // a result can go away and come back between the two when they do not meet
        if t.since.is_some() || self.to.is_none_or(|to| to + 1 != origin) {
            return;
        }
        (t.since, t.after) = match self.since.get(&key) {
            Some(s) => *s,
            // absent from the commit right before the record began
            None => (Some(origin), None),
        };
    }
}

/// The lines of the record as they were when it was made, to read without a lock.
pub struct QualityReader {
    live: Option<Source>,
    backfill: Option<Source>,
    older: Arc<Older>,
    /// identifies the installed configuration
    config: String,
    revision: String,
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

/// Read a line. The first one can be a header that only a later build knows.
fn parse(buf: &[u8], first: bool) -> Result<Line> {
    serde_json::from_slice(buf).map_err(|e| {
        first
            .then(|| newer_header(buf))
            .flatten()
            .unwrap_or_else(|| corrupt(e))
    })
}

/// A check during a replay, with the bytes it holds. It ends the replay with its error.
pub type Check<'a> = &'a dyn Fn(u64) -> Result<()>;

/// Read the next line into `buf`, and return whether there is one. The line and what it is
/// parsed into are checked before they are made, on top of the `held` bytes.
fn read_line(
    lines: &mut dyn BufRead,
    buf: &mut Vec<u8>,
    held: usize,
    check: Check<'_>,
) -> Result<bool> {
    buf.clear();
    // one long line does not keep its room for the rest of the replay
    buf.shrink_to(1 << 20);
    loop {
        let chunk = match lines.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        let end = memchr::memchr(b'\n', chunk);
        let n = end.map_or(chunk.len(), |i| i + 1);
        if n == 0 {
            return Ok(!buf.is_empty());
        }
        check((held + PARSED * (buf.len() + n)) as u64)?;
        buf.extend_from_slice(&chunk[..n]);
        lines.consume(n);
        if end.is_some() {
            return Ok(true);
        }
    }
}

/// Read lines until `f` returns `None`. Otherwise it returns the bytes held so far, which
/// are `held` before the first line.
fn replay(
    source: Source,
    mut held: usize,
    check: Check<'_>,
    mut f: impl FnMut(Line) -> Result<Option<usize>>,
) -> Result<()> {
    let mut lines = source.lines()?;
    let mut buf = Vec::new();
    let mut first = true;
    loop {
        check(held as u64)?;
        if !read_line(&mut *lines, &mut buf, held, check)? {
            return Ok(());
        }
        let line = parse(&buf, first)?;
        if std::mem::take(&mut first) {
            header(&line)?;
            continue;
        }
        match f(line)? {
            Some(n) => held = n,
            None => return Ok(()),
        }
    }
}

/// The state after the lines of `source` up to `head`, with the bytes and the number of
/// those lines. With `appended`, a torn last line is left out, and so is everything from a
/// line that cannot be read, which a crash can leave behind. A file that is only ever
/// replaced as a whole has neither, so there it is an error.
fn scan(source: Source, head: u64, appended: bool) -> Result<(Replay, u64, usize)> {
    let mut lines = source.lines()?;
    let mut state = Replay::default();
    let mut buf = Vec::new();
    let (mut len, mut n) = (0, 0);
    loop {
        buf.clear();
        if lines.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        if buf.last() != Some(&b'\n') {
            torn(&buf, n == 0, appended)?;
            break;
        }
        let line = match parse(&buf, n == 0) {
            Ok(l) => l,
            Err(_) if appended && n > 0 => break,
            Err(e) => return Err(e),
        };
        if n == 0 {
            header(&line)?;
        } else if line.commit().is_some_and(|c| c > head) {
            break;
        } else {
            // a line that does not follow from those before it leaves the state half
            // changed: the whole record is refused rather than guessed at
            state.apply(line, false)?;
        }
        len += buf.len() as u64;
        n += 1;
    }
    Ok((state, len, n))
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
    pub fn timeline(self, r: &TimelineRange, check: Check<'_>) -> Result<Timeline> {
        let first = |s: &Option<Source>| match s {
            Some(s) => first_commit(s, check),
            None => Ok(None),
        };
        let live_first = first(&self.live)?;
        let old_first = first(&self.backfill)?.filter(|c| live_first.is_none_or(|l| *c < l));
        let mut out = Timeline {
            recorded_from: live_first,
            first: old_first.or(live_first),
            revision: self.revision,
            ..Default::default()
        };
        let mut page = Page::default();
        // the commits before the record's own first one come from the backfill
        for (backfilled, source) in [(true, self.backfill), (false, self.live)] {
            let Some(source) = source else { continue };
            let mut state = Replay::default();
            replay(source, page.bytes, check, |line| {
                if line
                    .commit()
                    .is_some_and(|c| c > r.to || (backfilled && live_first.is_some_and(|f| c >= f)))
                {
                    return Ok(None);
                }
                if let Some(step) = state.apply(line, r.keys)? {
                    let mut e = step.entry;
                    e.backfilled = backfilled;
                    if e.commit >= r.from && e.commit <= r.to {
                        if page.entries.len() == r.limit {
                            page.pop();
                            out.more = true;
                        }
                        page.push(e);
                    }
                }
                Ok(Some(state.held() + page.bytes))
            })?;
        }
        out.entries = page.entries.into();
        Ok(out)
    }

    /// The results at `commit`, or `None` when the record does not cover it.
    pub fn results_at(self, commit: u64, check: Check<'_>) -> Result<Option<Results>> {
        self.find(commit, false, |_| true, check)
    }

    /// The results at `commit` that `keep` accepts. With `installed`, they must be of the
    /// installed configuration.
    fn find(
        self,
        commit: u64,
        installed: bool,
        keep: impl Fn(&Tracked) -> bool,
        check: Check<'_>,
    ) -> Result<Option<Results>> {
        let mut found: Option<(bool, Replay)> = None;
        for (backfill, source) in [(true, self.backfill), (false, self.live)] {
            let Some(source) = source else { continue };
            let base = found.as_ref().map_or(0, |(_, s)| s.held());
            let mut state = Replay::default();
            replay(source, base, check, |line| {
                if line.commit().is_some_and(|c| c > commit) {
                    // a compacted run of commits without changes is one line, for the
                    // last of them
                    if matches!(line, Line::Carry(_)) && state.synced {
                        state.covered = Some(commit);
                    }
                    return Ok(None);
                }
                state.apply(line, false)?;
                Ok(Some(base + state.held()))
            })?;
            // a commit after the backfill's last one is only covered by the record
            if state.synced && state.covered == Some(commit) {
                found = Some((backfill, state));
            }
        }
        let Some((backfill, state)) = found else {
            return Ok(None);
        };
        if installed && state.config != self.config {
            return Ok(None);
        }
        let older = (!backfill).then_some(&*self.older);
        state.results_of(commit, older, keep, state.held(), check)
    }
}

/// The commit of the first line after the header.
fn first_commit(source: &Source, check: Check<'_>) -> Result<Option<u64>> {
    let source = match source {
        Source::File(f, len) => Source::File(f.try_clone()?, *len),
        Source::Mem(b) => Source::Mem(b.clone()),
    };
    let mut first = None;
    replay(source, 0, check, |line| {
        first = line.commit();
        Ok(None)
    })?;
    Ok(first)
}

impl Replay {
    /// Copy the results that `keep` accepts, on top of the `held` bytes.
    fn results_of(
        &self,
        commit: u64,
        older: Option<&Older>,
        keep: impl Fn(&Tracked) -> bool,
        mut held: usize,
        check: Check<'_>,
    ) -> Result<Option<Results>> {
        let Some((validated, totals)) = self.last else {
            return Ok(None);
        };
        let results = match &self.results {
            None => None,
            Some(rs) => {
                let mut out = Vec::new();
                let mut checked = held;
                for (k, t) in rs.iter().filter(|(_, t)| keep(t)) {
                    held += t.held();
                    // the clock is not read for every small result
                    if out.is_empty() || held - checked > 1 << 16 {
                        check(held as u64)?;
                        checked = held;
                    }
                    let mut t = t.clone();
                    if let Some(o) = older {
                        o.fill(self.origin, *k, &mut t);
                    }
                    out.push((*k, t));
                }
                check(held as u64)?;
                Some(out)
            }
        };
        Ok(Some(Results {
            commit,
            validated,
            totals,
            origin: self.origin,
            results,
            groups: self.top_groups(),
        }))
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
    /// the size and the number of lines past which the record is compacted
    compact_at: u64,
    compact_lines: usize,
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
            compact_lines: COMPACT_LINES,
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

    /// Cut off what the file holds past the lines that were read from it.
    fn trim(&self) -> Result<()> {
        let Some(p) = &self.path else { return Ok(()) };
        match std::fs::OpenOptions::new().write(true).open(p) {
            Ok(f) => {
                if f.metadata()?.len() > self.len {
                    f.set_len(self.len)?;
                    f.sync_all()?;
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Replace the whole record. On an error, the record and what is known about it stay
    /// as they were.
    fn replace(&mut self, bytes: Vec<u8>) -> Result<()> {
        let len = bytes.len() as u64;
        let lines = bytes.iter().filter(|b| **b == b'\n').count();
        match &self.path {
            Some(p) => {
                crate::fsutil::replace_via(p, &p.with_extension("tmp"), &bytes)?;
                // Readers find the new file from here on, whatever the sync says. A crash
                // before the directory is durable leaves the old file, which is whole too.
                if let Err(e) = crate::fsutil::sync_dir(p.parent().unwrap_or(Path::new("."))) {
                    tracing::warn!(
                        target: "sparkles::guard::quality",
                        "cannot sync the directory of the validation record: {e}"
                    );
                }
            }
            None => self.mem = Arc::new(bytes),
        }
        self.file = None;
        self.len = len;
        self.lines = lines;
        self.compact_at = COMPACT_BYTES.max(len.saturating_mul(2));
        self.compact_lines = COMPACT_LINES.max(lines + lines / 2);
        Ok(())
    }

    /// Try the next compaction only after more lines.
    fn defer_compaction(&mut self) {
        self.compact_at = self.compact_at.max(self.len + COMPACT_BYTES / 4);
        self.compact_lines = self.compact_lines.max(self.lines + COMPACT_LINES / 4);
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
    /// another record or none replaced this one
    retired: bool,
    /// a file has lines past those that were read, for commits after the store's last one
    untrimmed: bool,
    /// a write that bypassed the guard and is not published
    bypassed: Option<u64>,
    /// when the record was opened, and how often it changed since then
    revision: (u128, u64),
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
            retired: false,
            untrimmed: false,
            bypassed: None,
            revision: (
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos()),
                0,
            ),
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
        i.closed() || i.knows(commit)
    }

    /// Stop recording and reading: the guard's configuration no longer has this record.
    pub fn retire(&self) {
        self.inner.lock().retired = true;
    }

    /// Record the state a configuration was installed with. A result the state before it
    /// had keeps its introducing commit.
    pub fn establish(&self, commit: u64, config: &str, results: Listed, t: Totals) {
        let mut i = self.inner.lock();
        i.set_config(config);
        // the same configuration at the same commit, such as after a change of the mode
        let r = if !i.closed() && i.knows(commit) {
            Ok(())
        } else {
            i.establish(self.language, commit, results, t)
        };
        i.logged(r);
    }

    /// The guard was installed with `config` and no validation. When the record was
    /// written with another configuration, the next relevant write is validated in full.
    pub fn set_expected(&self, config: &str) {
        self.inner.lock().set_config(config);
    }

    /// Record a published commit.
    pub fn committed(&self, commit: u64, staged: Staged) {
        let mut i = self.inner.lock();
        if !i.ready() {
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
        if !i.ready() || i.state.last.is_none() {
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
        self.inner.lock().reader()
    }

    /// The results of the head `commit` that `keep` accepts, when the record knows them.
    pub fn head(&self, commit: u64, keep: impl Fn(&Tracked) -> bool) -> Result<Option<Results>> {
        let i = self.inner.lock();
        i.usable()?;
        if i.knows(commit) {
            i.state
                .results_of(commit, Some(&i.older), keep, 0, &|_| Ok(()))
        } else {
            Ok(None)
        }
    }

    /// The results at `commit` that `keep` accepts, for a store whose last commit is
    /// `head`. Those of an earlier commit are of the configuration it was validated with.
    /// Those of the head must be of the installed one: a crash can lose the line of a new
    /// configuration, and the lines before it do not tell what the guard finds now.
    pub fn results(
        &self,
        commit: u64,
        head: u64,
        keep: impl Fn(&Tracked) -> bool,
        check: Check<'_>,
    ) -> Result<Option<Results>> {
        let reader = {
            let i = self.inner.lock();
            i.usable()?;
            if i.knows(commit) {
                return i.state.results_of(commit, Some(&i.older), keep, 0, check);
            }
            i.reader()?
        };
        reader.find(commit, commit == head, keep, check)
    }

    /// The first commit of the record itself.
    pub fn first_commit(&self, check: Check<'_>) -> Result<Option<u64>> {
        let source = {
            let i = self.inner.lock();
            i.usable()?;
            i.sink.source()?
        };
        source.map_or(Ok(None), |s| first_commit(&s, check))
    }

    /// The configuration the record was last written with.
    pub fn config(&self) -> String {
        self.inner.lock().config.clone()
    }

    /// Put the entries of `from`, a record in memory that covers the commits up to `to`,
    /// in front of this one, in place of an earlier backfill. Refused when this record is
    /// not of the configuration of `from`, or when `current` says that the guard no longer
    /// validates as it did for `from`. Both are read under the record's lock, so no commit
    /// and no configuration can come between the check and the publication.
    pub fn set_backfill(
        &self,
        from: &QualityLog,
        to: u64,
        current: impl FnOnce() -> bool,
    ) -> Result<()> {
        let (bytes, config) = {
            let f = from.inner.lock();
            f.usable()?;
            (f.sink.mem.as_ref().clone(), f.config.clone())
        };
        let mut i = self.inner.lock();
        i.usable()?;
        if i.config != config || !current() {
            return Err(superseded());
        }
        i.backfill.replace(bytes)?;
        i.revision.1 += 1;
        i.load_older(to)
    }
}

fn superseded() -> Error {
    Error::Conflict("the write-time validation changed while the backfill ran".into())
}

impl Inner {
    /// The record cannot be written.
    fn closed(&self) -> bool {
        self.broken.is_some() || self.retired
    }

    /// Whether a published commit can be recorded. The store's head moves past the lines
    /// that were left out when the record was opened, so they go first.
    fn ready(&mut self) -> bool {
        if self.closed() {
            return false;
        }
        if self.untrimmed {
            let trimmed = self.sink.trim().and_then(|()| self.backfill.trim());
            if let Err(e) = trimmed {
                tracing::warn!(
                    target: "sparkles::guard::quality",
                    "the validation record is not used: {e}"
                );
                self.broken = Some(e.to_string());
                return false;
            }
            self.untrimmed = false;
        }
        true
    }

    fn usable(&self) -> Result<()> {
        if self.retired {
            return Err(superseded());
        }
        match &self.broken {
            Some(why) => Err(Error::unsupported(format!(
                "the validation record is not used: {why}"
            ))),
            None => Ok(()),
        }
    }

    fn reader(&self) -> Result<QualityReader> {
        self.usable()?;
        let (opened, changes) = self.revision;
        Ok(QualityReader {
            live: self.sink.source()?,
            backfill: self.backfill.source()?,
            older: self.older.clone(),
            config: self.config.clone(),
            revision: format!("{opened:x}-{changes:x}"),
        })
    }

    fn set_config(&mut self, config: &str) {
        if self.config != config {
            self.config = config.to_string();
            self.revision.1 += 1;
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
    /// after `head`, and those of the backfill up to `head`.
    fn load(&mut self, head: u64) -> Result<()> {
        let whole = |sink: &Sink| -> Result<u64> {
            Ok(match &sink.path {
                Some(p) => match std::fs::metadata(p) {
                    Ok(m) => m.len(),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                    Err(e) => return Err(e.into()),
                },
                None => sink.mem.len() as u64,
            })
        };
        let (live, old) = (whole(&self.sink)?, whole(&self.backfill)?);
        self.sink.len = live;
        if let Some(source) = self.sink.source()? {
            let (state, len, lines) = scan(source, head, true)?;
            self.state = state;
            self.sink.len = len;
            self.sink.lines = lines;
            self.sink.compact_at = COMPACT_BYTES.max(len.saturating_mul(2));
            if self.sink.path.is_none() {
                Arc::make_mut(&mut self.sink.mem).truncate(len as usize);
            }
        }
        // an error here refuses the record as a whole, so that a backfill this build
        // cannot read is neither hidden nor replaced
        self.backfill.len = old;
        self.load_older(head)?;
        self.untrimmed =
            self.sink.path.is_some() && (self.sink.len < live || self.backfill.len < old);
        Ok(())
    }

    /// Index the last state of the backfill, up to the commit `to`.
    fn load_older(&mut self, to: u64) -> Result<()> {
        self.older = Arc::default();
        let Some(source) = self.backfill.source()? else {
            return Ok(());
        };
        let (state, len, lines) = scan(source, to, false)?;
        // only its header is left
        let len = if lines > 1 { len } else { 0 };
        self.backfill.len = len;
        self.backfill.lines = lines;
        if self.backfill.path.is_none() {
            Arc::make_mut(&mut self.backfill.mem).truncate(len as usize);
        }
        // a backfill of more results than the record follows names none of them
        if let Some(results) = &state.results {
            self.older = Arc::new(Older {
                to: state.covered.filter(|_| state.synced),
                since: results
                    .iter()
                    .map(|(k, t)| (*k, (t.since, t.after)))
                    .collect(),
            });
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
        self.revision.1 += 1;
        if let Err(e) = self.state.apply(line, false) {
            self.broken = Some(e.to_string());
            return Err(e);
        }
        if (self.sink.lines > self.sink.compact_lines || self.sink.len > self.sink.compact_at)
            && let Err(e) = self.compact()
        {
            // the line is written, and the record stays as long as it is
            tracing::warn!(
                target: "sparkles::guard::quality",
                "cannot compact the validation record: {e}"
            );
            self.sink.defer_compaction();
        }
        Ok(())
    }

    fn establish(
        &mut self,
        language: GuardLanguage,
        commit: u64,
        results: Listed,
        totals: Totals,
    ) -> Result<()> {
        if !self.ready() {
            return self.usable();
        }
        if self.state.covered.is_some_and(|c| c > commit) {
            return Err(corrupt("a state before the last recorded commit"));
        }
        let (stored, groups) = match results {
            Listed::Counts(groups) => (None, owned(largest(groups))),
            Listed::Results(results) => {
                let mut out: Vec<Stored> = merge(results)
                    .into_iter()
                    .map(|(k, (r, n))| {
                        let (since, after) = self
                            .state
                            .results
                            .as_ref()
                            .and_then(|rs| rs.get(&k))
                            .map_or((None, None), |t| (t.since, t.after));
                        stored(r, n, since, after)
                    })
                    .collect();
                out.sort_by(|a, b| a.key.cmp(&b.key));
                (Some(out), Vec::new())
            }
        };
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
            self.revision.1 += 1;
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
            let over = matches!(d.after, Listed::Counts(_));
            if over
                && self.state.results.is_none()
                && self.state.last.is_some()
                && self.state.config == self.config
            {
                return self.write(self.counts_only(commit, &d, totals)?);
            }
            return self.establish(language, commit, d.after, totals);
        }
        if !d.full && !self.knows(commit.saturating_sub(1)) {
            return Err(corrupt("a difference to an unknown state"));
        }
        let after = match std::mem::take(&mut d.after) {
            Listed::Results(after) if self.state.results.is_some() => after,
            after => {
                d.after = after;
                return self.write(self.counts_only(commit, &d, totals)?);
            }
        };
        let results = self.state.results.as_ref().expect("checked");
        let mut left: FxHashMap<u128, u32> = FxHashMap::default();
        // a state with more results before the write than the record follows is not the
        // one the record has
        let mut wrong = false;
        if d.full {
            left.extend(results.iter().map(|(k, t)| (*k, t.count)));
        } else {
            match &d.before {
                Listed::Results(before) => {
                    for r in before {
                        *left.entry(r.key).or_default() += 1;
                    }
                }
                Listed::Counts(_) => wrong = true,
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
        // the results that stay with other details, with how many are left before the
        // introduced ones
        let mut updated = Vec::new();
        for (k, (r, n)) in merge(after) {
            let had = left.remove(&k).unwrap_or(0);
            // When every result with the key was validated, the record keeps the details of
            // `r`, as it would for a state it starts with. Otherwise its details stay, and
            // are marked when a result goes, unless `r` is larger: equal results all count
            // with the size of the largest.
            if let Some(t) = results.get(&k) {
                let stay = t.count.saturating_sub(had.saturating_sub(n));
                let replaced = if t.count == had {
                    had > n
                        || t.stale
                        || *t.json != *r.json
                        || t.group != r.group
                        || t.root != r.root
                } else {
                    r.rank() > t.rank()
                };
                if replaced && stay > 0 {
                    updated.push((k, r.clone(), stay));
                }
            }
            if n > had {
                introduced.push((k, r, n - had));
            } else if had > n {
                left.insert(k, had - n);
            }
        }
        let mut resolved: Vec<_> = left.into_iter().collect();
        resolved.sort_unstable();
        // a result that is not in the state would make the record wrong from here on
        if wrong
            || resolved
                .iter()
                .any(|(k, n)| results.get(k).is_none_or(|t| t.count < *n))
        {
            self.state.synced = false;
            return Err(corrupt(
                "the state before the write differs from the record",
            ));
        }
        // the state after the write, as `Replay::apply` makes it
        let mut count = self.state.count;
        let mut bytes = self.state.result_bytes;
        let mut by = self.state.groups.clone();
        let uncount = |by: &mut GroupCounts, g: &Arc<Group>, n: u64| {
            if let Some(m) = by.get_mut(g) {
                *m = m.saturating_sub(n);
            }
        };
        for (k, n) in &resolved {
            let t = &results[k];
            count = count.saturating_sub(u64::from(*n));
            bytes = bytes.saturating_sub(t.size() * *n as usize);
            uncount(&mut by, &t.group, u64::from(*n));
        }
        let mut fresh = FxHashMap::default();
        for (k, r, n) in &updated {
            let t = &results[k];
            bytes = bytes.saturating_sub(t.size() * *n as usize) + r.size() * *n as usize;
            uncount(&mut by, &t.group, u64::from(*n));
            count_group(&mut by, &r.group, u64::from(*n));
            fresh.insert(*k, r);
        }
        for (k, r, n) in &introduced {
            count += u64::from(*n);
            // equal results count under the one whose details are kept
            let (size, group) = match (fresh.get(k), results.get(k)) {
                (Some(r), _) => (r.size(), &r.group),
                (None, Some(t)) => (t.size(), &t.group),
                (None, None) => (r.size(), &r.group),
            };
            bytes += size * *n as usize;
            count_group(&mut by, group, u64::from(*n));
        }
        drop(fresh);
        if count > MAX_RESULTS as u64 || bytes > MAX_RESULT_BYTES {
            by.retain(|_, n| *n > 0);
            let line = self.counts_line(commit, totals, bounded(&by))?;
            return self.write(line);
        }
        introduced.sort_by_key(|(k, _, _)| *k);
        updated.sort_by_key(|(k, _, _)| *k);
        let line = Line::Entry {
            commit,
            base: self.state.last.expect("checked").0,
            totals,
            introduced: Some(
                introduced
                    .into_iter()
                    .map(|(_, r, n)| stored(r, n, None, None))
                    .collect(),
            ),
            resolved: resolved
                .into_iter()
                .map(|(k, n)| (key_text(k), n))
                .collect(),
            updated: updated
                .into_iter()
                .map(|(_, r, _)| stored(r, 1, None, None))
                .collect(),
            groups: Vec::new(),
        };
        self.write(line)
    }

    /// An entry without results, for a state with more than the record follows.
    fn counts_only(&self, commit: u64, d: &QualityDelta, totals: Totals) -> Result<Line> {
        let groups = self.groups_after(d, totals);
        self.counts_line(commit, totals, groups)
    }

    fn counts_line(
        &self,
        commit: u64,
        totals: Totals,
        groups: Vec<(Arc<Group>, u64)>,
    ) -> Result<Line> {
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
            groups: owned(groups),
        })
    }

    /// The groups after a write, or none when the record cannot tell: a difference moves
    /// the groups of the state before, which must all be known and add up to the new
    /// total.
    fn groups_after(&self, d: &QualityDelta, totals: Totals) -> Vec<(Arc<Group>, u64)> {
        let Some(after) = d.after.groups() else {
            return Vec::new();
        };
        if d.full {
            return bounded(&after);
        }
        if !d.roots.is_empty() {
            return Vec::new();
        }
        let before = match (&self.state.results, &d.before) {
            // the record knows the group of each result, also when the guard does not say
            (Some(known), Listed::Results(before)) => {
                let mut by = GroupCounts::new();
                for r in before {
                    let Some(t) = known.get(&r.key) else {
                        return Vec::new();
                    };
                    count_group(&mut by, &t.group, 1);
                }
                Some(by)
            }
            (_, before) => before.groups(),
        };
        let Some(before) = before else {
            return Vec::new();
        };
        let mut by = self.state.groups.clone();
        for (g, n) in before {
            match by.get_mut(&g) {
                Some(m) if *m >= n => *m -= n,
                _ => return Vec::new(),
            }
        }
        for (g, n) in after {
            count_group(&mut by, &g, n);
        }
        by.retain(|_, n| *n > 0);
        if by.values().sum::<u64>() != totals.total() {
            return Vec::new();
        }
        bounded(&by)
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
            let keep = commit + KEEP_COMMITS > head && (!by_size || n > total / 2);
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
            self.sink.defer_compaction();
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

fn stored(r: QualityResult, count: u32, since: Option<u64>, after: Option<u64>) -> Stored {
    Stored {
        key: key_text(r.key),
        group: r.group,
        root: r.root,
        severity: r.severity,
        focus: r.focus,
        count,
        since,
        after,
        stale: false,
        json: raw(r.json),
    }
}

/// Equal results together, with how many there are. The one kept is the largest, whatever
/// their order, so that the size of a state does not depend on how the record got there.
fn merge(results: Vec<QualityResult>) -> FxHashMap<u128, (QualityResult, u32)> {
    let mut out: FxHashMap<u128, (QualityResult, u32)> = FxHashMap::default();
    for r in results {
        match out.entry(r.key) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert((r, 1));
            }
            std::collections::hash_map::Entry::Occupied(mut e) => {
                let (kept, n) = e.get_mut();
                *n += 1;
                if r.rank() > kept.rank() {
                    *kept = r;
                }
            }
        }
    }
    out
}

/// The largest groups, at most [`MAX_GROUPS`].
fn largest(mut groups: Vec<(Arc<Group>, u64)>) -> Vec<(Arc<Group>, u64)> {
    groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    groups.truncate(MAX_GROUPS);
    groups
}

#[cfg(test)]
#[path = "quality_tests.rs"]
mod tests;
