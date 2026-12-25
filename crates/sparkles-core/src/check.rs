//! Read-only integrity check of a database directory (`sparkles check`).
//!
//! [`check`] verifies the files [`Store::open`](crate::store::Store::open) reads, without
//! opening the store: it takes no lock, truncates no WAL, repairs no catalog and rebuilds
//! no full-text index, so it can run next to a server that holds the database. Every file
//! is only read (the index files through read-only memory maps).
//!
//! Each check ends `ok`, `warning` or `error`:
//!
//! * **error**: damage that `Store::open` refuses, that loses acknowledged data or
//!   history, or that queries would read wrongly (a block that does not decode, keys out
//!   of order, permutations that disagree, a WAL checksum mismatch before the last
//!   transaction);
//! * **warning**: a state that open handles by itself (a torn final WAL transaction,
//!   which is truncated; a lagging commit catalog, which is rebuilt; a full-text index
//!   that is caught up or rebuilt), or leftovers of interrupted operations.
//!
//! A server writing meanwhile can cause transient warnings (an in-flight transaction
//! looks like a torn tail; the catalog or the full-text index lags the WAL), never errors.
//! The catalog is read before the WAL for that reason. A compaction during the check
//! switches `CURRENT`, so the check retries against the new generation.
//!
//! `--quick` checks metadata only: block metadata instead of decoding every block, the
//! first key of each vocabulary block instead of every key, and segment files' presence
//! instead of their checksums. The WAL and the catalog are checked fully in both modes.

use crate::builder::{IndexMeta, Stats};
use crate::commit::{self, CommitInfo};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::index::{
    BLOCK_ROWS, BlockMeta, Key, META_BYTES, Perm, SEG_ENTRY, check_frame_codec, decode_column,
    decode_frame_into, parse_segment_header, read_varint_checked,
};
use crate::store::{
    WAL_COMMIT, WAL_CONFIGURATION, WAL_CONTROL, WAL_DELETE, WAL_HEADER, WAL_INSERT, WAL_REC,
};
use crate::vocab::{FC_BLOCK, parse_delta};
use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Issues listed per check; further ones are only counted.
const MAX_ISSUES: usize = 50;

/// What [`check`] does.
#[derive(Clone, Debug, Default)]
pub struct CheckOptions {
    /// Metadata only (see the module documentation).
    pub quick: bool,
}

/// Outcome of one check, and of the whole report (the worst of its checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warning,
    Error,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warning => "warning",
            Status::Error => "error",
        }
    }
}

/// One problem found by a check, with where it is.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    /// `warning` or `error`
    pub status: Status,
    pub message: String,
    /// path relative to the database directory
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// byte offset in `file`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// block number (permutation or vocabulary block)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<u64>,
    /// row within the block, or record number
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row: Option<u64>,
    /// commit sequence number
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// a term id (`tag:payload`) or vocabulary id
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl Issue {
    fn new(status: Status, message: impl Into<String>) -> Issue {
        Issue {
            status,
            message: message.into(),
            file: None,
            offset: None,
            block: None,
            row: None,
            seq: None,
            id: None,
        }
    }
    fn error(message: impl Into<String>) -> Issue {
        Issue::new(Status::Error, message)
    }
    fn warning(message: impl Into<String>) -> Issue {
        Issue::new(Status::Warning, message)
    }
    fn file(mut self, f: impl Into<String>) -> Issue {
        self.file = Some(f.into());
        self
    }
    fn offset(mut self, o: u64) -> Issue {
        self.offset = Some(o);
        self
    }
    fn block(mut self, b: usize) -> Issue {
        self.block = Some(b as u64);
        self
    }
    fn row(mut self, r: u64) -> Issue {
        self.row = Some(r);
        self
    }
    fn seq(mut self, s: u64) -> Issue {
        self.seq = Some(s);
        self
    }
    fn id(mut self, id: impl Into<String>) -> Issue {
        self.id = Some(id.into());
        self
    }
}

/// One named check.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    /// `layout`, `generation`, `vocabulary`, `delta-vocabulary`, `perm.spo` … `perm.gspo`,
    /// `permutations`, `wal`, `catalog`, `text`, `geo`, `reasoning`
    pub name: String,
    pub status: Status,
    /// what was checked, in one line
    pub summary: String,
    pub errors: usize,
    pub warnings: usize,
    pub millis: f64,
    /// the first issues (at most 50); `errors` and `warnings` count all of them
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<Issue>,
}

/// The result of [`check`].
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    pub root: PathBuf,
    /// `full` or `quick`
    pub mode: &'static str,
    /// the worst status of any check
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dataset_id: Option<uuid::Uuid>,
    /// the generation `CURRENT` names
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// the head commit: the last intact WAL commit, or the generation's base commit
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<u64>,
    /// quads in the generation's base index (before the WAL)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_quads: Option<u64>,
    /// issues over all checks
    pub errors: usize,
    pub warnings: usize,
    pub millis: f64,
    pub checks: Vec<Check>,
}

impl CheckReport {
    /// Process exit code for the command line: 0 clean, 1 errors, 2 warnings only.
    pub fn exit_code(&self) -> i32 {
        match self.status {
            Status::Ok => 0,
            Status::Error => 1,
            Status::Warning => 2,
        }
    }

    /// The check with this name.
    pub fn get(&self, name: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.name == name)
    }

    /// Plain-text rendering: one line per check, its issues indented below it, and a
    /// summary line.
    pub fn to_text(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "sparkles check {} ({})",
            self.root.display(),
            self.mode
        );
        let width = self.checks.iter().map(|c| c.name.len()).max().unwrap_or(0);
        for c in &self.checks {
            let _ = writeln!(
                out,
                "{:<7}  {:<width$}  {}  ({})",
                c.status.name(),
                c.name,
                c.summary,
                fmt_ms(c.millis)
            );
            for i in &c.issues {
                let mut at = Vec::new();
                if let Some(f) = &i.file {
                    at.push(f.clone());
                }
                if let Some(b) = i.block {
                    at.push(format!("block {b}"));
                }
                if let Some(r) = i.row {
                    at.push(format!("row {r}"));
                }
                if let Some(o) = i.offset {
                    at.push(format!("offset {o}"));
                }
                if let Some(s) = i.seq {
                    at.push(format!("commit {s}"));
                }
                if let Some(id) = &i.id {
                    at.push(format!("id {id}"));
                }
                let at = if at.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", at.join(", "))
                };
                let _ = writeln!(out, "         - {}: {}{at}", i.status.name(), i.message);
            }
            let more = c.errors + c.warnings - c.issues.len();
            if more > 0 {
                let _ = writeln!(out, "         - … and {more} more");
            }
        }
        let _ = writeln!(
            out,
            "{}: {} error{}, {} warning{} in {} checks ({})",
            self.status.name(),
            self.errors,
            if self.errors == 1 { "" } else { "s" },
            self.warnings,
            if self.warnings == 1 { "" } else { "s" },
            self.checks.len(),
            fmt_ms(self.millis)
        );
        out
    }
}

fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2} s", ms / 1000.0)
    } else {
        format!("{ms:.1} ms")
    }
}

/// A check being run.
struct Run {
    name: String,
    t0: Instant,
    status: Status,
    errors: usize,
    warnings: usize,
    issues: Vec<Issue>,
}

impl Run {
    fn new(name: impl Into<String>) -> Run {
        Run {
            name: name.into(),
            t0: Instant::now(),
            status: Status::Ok,
            errors: 0,
            warnings: 0,
            issues: Vec::new(),
        }
    }
    fn add(&mut self, i: Issue) {
        self.status = self.status.max(i.status);
        match i.status {
            Status::Error => self.errors += 1,
            Status::Warning => self.warnings += 1,
            Status::Ok => {}
        }
        if self.issues.len() < MAX_ISSUES {
            self.issues.push(i);
        }
    }
    fn extend(&mut self, issues: impl IntoIterator<Item = Issue>) {
        for i in issues {
            self.add(i);
        }
    }
    fn millis(&self) -> f64 {
        self.t0.elapsed().as_secs_f64() * 1000.0
    }
    fn done(self, summary: impl Into<String>) -> Check {
        Check {
            name: self.name,
            status: self.status,
            summary: summary.into(),
            errors: self.errors,
            warnings: self.warnings,
            millis: self.t0.elapsed().as_secs_f64() * 1000.0,
            issues: self.issues,
        }
    }
}

/// Authenticate a copied configuration-history closure and every complete
/// primary reference without opening, recovering or modifying the dataset.
pub fn configuration_history(
    root: &Path,
    required: bool,
    control: &crate::task::Control,
) -> Result<()> {
    let preparation =
        crate::store::managed_history::administrative_preparation_with(control.clone())?;
    crate::store::configuration_history::validate_copy(root, required, &preparation).map(|_| ())
}

/// Like [`configuration_history`], additionally requiring an authenticated
/// format 2 imported origin closure (`evidence-configuration-history/2`).
pub fn imported_configuration_history(root: &Path, control: &crate::task::Control) -> Result<()> {
    let preparation =
        crate::store::managed_history::administrative_preparation_with(control.clone())?;
    crate::store::configuration_history::validate_copy_imported(root, &preparation)
}

/// Check the database at `root` without modifying it. Fails only when `root` is not a
/// readable directory; everything else is reported in the [`CheckReport`].
pub fn check(root: &Path, opts: &CheckOptions) -> Result<CheckReport> {
    Ok(check_with_metadata(root, opts)?.0)
}

/// Keep the authenticated inputs for replication preflight without reopening
/// the staged files or changing the public check report.
pub(crate) struct CheckedMetadata {
    pub(crate) base: Option<CommitInfo>,
    pub(crate) history_files: u64,
}

pub(crate) fn check_with_metadata(
    root: &Path,
    opts: &CheckOptions,
) -> Result<(CheckReport, CheckedMetadata)> {
    let t0 = Instant::now();
    let md =
        std::fs::metadata(root).map_err(|e| Error::Invalid(format!("{}: {e}", root.display())))?;
    if !md.is_dir() {
        return Err(Error::Invalid(format!(
            "{} is not a directory",
            root.display()
        )));
    }
    // A switch can retire the directory between any two path opens. Discard
    // that mixed report and start from the new CURRENT. Never downgrade errors
    // on the final pass, even if another switch races it.
    for attempt in 0..3 {
        if let Some((mut report, metadata)) = check_once(root, opts, attempt < 2) {
            report.millis = t0.elapsed().as_secs_f64() * 1000.0;
            return Ok((report, metadata));
        }
    }
    unreachable!()
}

fn check_once(
    root: &Path,
    opts: &CheckOptions,
    retry: bool,
) -> Option<(CheckReport, CheckedMetadata)> {
    let mut c = Checker::new(root, !opts.quick);
    let observed = c.layout();
    if let Some(gen_name) = c.current.clone() {
        let dir = root.join(&gen_name);
        c.index_files(&dir, &gen_name);
        // the catalog lags the WAL, so it is read first; the full-text index too
        let catalog = std::fs::read(root.join("commits.bin"));
        let t_text = Instant::now();
        let text = crate::text::probe(root, c.full);
        let text_ms = t_text.elapsed().as_secs_f64() * 1000.0;
        c.wal_check(&dir, &gen_name);
        c.control_keyspace();
        c.catalog(catalog);
        c.text(text);
        if let Some(id) = c.dataset_id {
            let warnings = crate::store::text_pins::probe(root, id, c.full);
            if !warnings.is_empty() {
                let mut pins = Run::new("snapshot-text");
                for (file, message) in warnings {
                    pins.add(Issue::warning(message).file(file));
                }
                c.checks
                    .push(pins.done("snapshot text indexes need attention"));
            }
        }
        if let Some(t) = c.checks.iter_mut().find(|x| x.name == "text") {
            t.millis += text_ms;
        }
        let t_geo = Instant::now();
        c.geo(crate::geo::probe(root, c.full));
        if let Some(t) = c.checks.iter_mut().find(|x| x.name == "geo") {
            t.millis += t_geo.elapsed().as_secs_f64() * 1000.0;
        }
        c.vector(root, &dir);
    }
    c.reasoning();
    c.branches();
    let mut configuration = Run::new("configuration-history");
    // History upkeep retires generations without switching CURRENT. Retry
    // the entire closure from fresh directory entries, including linked
    // segments. Only a successful proof can clear a failed observation.
    let mut history_files = 0;
    for attempt in 0..3 {
        match crate::store::managed_history::administrative_preparation()
            .and_then(|prep| crate::store::configuration_history::validate_copy(root, false, &prep))
        {
            Ok(count) => {
                history_files = count;
                break;
            }
            Err(error) if attempt == 2 => configuration.add(Issue::error(error.to_string())),
            Err(_) => continue,
        }
    }
    c.checks.push(
        configuration.done("published configuration closure and accepted primary references"),
    );
    // a compaction while checking: the files read may belong to different generations
    if let Some(before) = observed {
        let now = std::fs::read_to_string(root.join("CURRENT")).map(|s| s.trim().to_string());
        if now.as_deref().ok() != Some(before.as_str()) {
            if retry {
                return None;
            }
            let i = Issue::warning(format!(
                "CURRENT changed during the check (from {before}): a compaction or bulk load ran; check again"
            ))
            .file("CURRENT");
            if let Some(layout) = c.checks.iter_mut().find(|x| x.name == "layout") {
                layout.status = layout.status.max(Status::Warning);
                layout.warnings += 1;
                layout.issues.push(i);
            }
        }
    }
    let order = |n: &str| {
        let names = ["layout", "generation", "vocabulary", "delta-vocabulary"];
        names
            .iter()
            .position(|x| *x == n)
            .unwrap_or(if n.starts_with("perm.") { 4 } else { 5 })
    };
    c.checks.sort_by_key(|x| order(&x.name));
    let status = c
        .checks
        .iter()
        .map(|x| x.status)
        .max()
        .unwrap_or(Status::Ok);
    let report = CheckReport {
        root: root.to_path_buf(),
        mode: if opts.quick { "quick" } else { "full" },
        status,
        dataset_id: c.dataset_id,
        generation: c.current.clone(),
        head: c.wal.as_ref().map(|w| w.head).or(c.base.map(|b| b.seq)),
        index_quads: c.meta.as_ref().map(|m| m.quads),
        errors: c.checks.iter().map(|x| x.errors).sum(),
        warnings: c.checks.iter().map(|x| x.warnings).sum(),
        millis: 0.0,
        checks: c.checks,
    };
    Some((
        report,
        CheckedMetadata {
            base: c.base,
            history_files,
        },
    ))
}

struct Checker<'a> {
    root: &'a Path,
    full: bool,
    checks: Vec<Check>,
    /// the generation `CURRENT` names, when it exists
    current: Option<String>,
    dataset_id: Option<uuid::Uuid>,
    /// the commit the generation's base index holds (`commit.json`)
    base: Option<CommitInfo>,
    /// `origin` of `commit.json`
    origin: Option<String>,
    meta: Option<IndexMeta>,
    labels: Option<crate::vocab::VocabIds>,
    dvocab_len: Option<u64>,
    wal: Option<WalInfo>,
}

impl<'a> Checker<'a> {
    fn new(root: &'a Path, full: bool) -> Self {
        Self {
            root,
            full,
            checks: Vec::new(),
            current: None,
            dataset_id: None,
            base: None,
            origin: None,
            meta: None,
            labels: None,
            dvocab_len: None,
            wal: None,
        }
    }

    fn index_files(&mut self, dir: &Path, name: &str) {
        self.generation(dir, name);
        if self.meta.as_ref().is_some_and(|m| m.directory.is_some()) {
            if let Err(e) = self.partitioned(dir, name) {
                let mut run = Run::new("index directory");
                run.add(Issue::error(e.to_string()));
                self.checks.push(run.done("invalid partitioned generation"));
                self.delta_vocabulary(dir, name);
                return;
            }
            self.delta_vocabulary(dir, name);
            self.patterns(dir, name);
            self.reifiers(dir, name);
            return;
        }
        let mut vocab = self.vocabulary(dir, name);
        self.delta_vocabulary(dir, name);
        let ids = self.permutations(dir, name);
        if self.full {
            let refs = ids.checked;
            vocab.run.extend(ids.issues);
            if vocab.run.errors == 0 {
                vocab.summary.push_str(&format!(
                    "; {refs} ids in the permutations checked against it"
                ));
            }
        }
        let mut done = vocab.run.done(vocab.summary);
        done.millis = vocab.millis;
        self.checks.push(done);
        self.patterns(dir, name);
        self.reifiers(dir, name);
    }
}

/// Check one generation independently of CURRENT, including every permutation
/// block and its vocabulary references. The caller also replays the sealed WAL.
pub(crate) fn retained_generation(root: &Path, g: &crate::history::GenEntry) -> Result<()> {
    let mut checker = Checker::new(root, true);
    checker.base = Some(g.base);
    checker.index_files(&g.dir, &g.name);
    checker.wal_check(&g.dir, &g.name);
    if let Some(check) = checker.checks.iter().find(|c| c.status == Status::Error) {
        let reason = check
            .issues
            .iter()
            .find(|i| i.status == Status::Error)
            .map_or(&check.summary, |i| &i.message);
        return Err(Error::Corrupt(format!(
            "{}: {}: {reason}",
            g.name, check.name
        )));
    }
    if checker.wal.is_none_or(|wal| wal.head != g.end) {
        return Err(Error::Corrupt(format!(
            "{}: WAL does not reach commit {}",
            g.name, g.end
        )));
    }
    Ok(())
}

#[cfg(test)]
mod branch_tests {
    use super::*;

    #[test]
    fn branch_switch_discards_only_the_retired_generations_issues() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let store = crate::store::Store::open(root, Default::default()).unwrap();
        store.create_branch("dev", &Default::default()).unwrap();
        let dev = store.branch("dev").unwrap();
        let dir = dev.root().unwrap();
        let main = std::fs::read(root.join("CURRENT")).unwrap();
        let checker = Checker::new(root, true);
        let mut run = Run::new("branches");
        let mut passes = 0;
        let linked = checker.branch_generation(dir, "dev", &mut run, |first, pass| {
            passes += 1;
            if passes == 1 {
                assert!(checker.branch_link(first, "dev", pass));
                dev.compact().unwrap();
                // Model a retired overlay disappearing between the two opens.
                pass.add(Issue::error("missing overlay"));
                return true;
            }
            checker.branch_link(first, "dev", pass)
        });
        assert_eq!(passes, 2);
        assert!(!linked);
        assert_eq!(run.errors, 0);
        assert_eq!(std::fs::read(root.join("CURRENT")).unwrap(), main);

        let current = std::fs::read_to_string(dir.join("CURRENT")).unwrap();
        std::fs::write(dir.join(current.trim()).join("link.json"), b"{").unwrap();
        let report = check(root, &Default::default()).unwrap();
        assert!(
            report.get("branches").unwrap().errors > 0,
            "{}",
            report.to_text()
        );
    }
}

#[cfg(test)]
mod text_probe_tests {
    use super::*;

    #[test]
    fn a_changing_text_index_requests_reinspection() {
        let mut checker = Checker {
            root: Path::new("/unused"),
            full: true,
            checks: Vec::new(),
            current: None,
            dataset_id: None,
            base: None,
            origin: None,
            meta: None,
            labels: None,
            dvocab_len: None,
            wal: None,
        };
        checker.text(crate::text::TextProbe {
            configured: true,
            index_dir: true,
            changed: true,
            damaged: vec![("old.idx".into(), "missing".into())],
            ..Default::default()
        });
        assert_eq!(checker.checks.len(), 1);
        let check = &checker.checks[0];
        assert_eq!(check.status, Status::Warning);
        assert_eq!(check.errors, 0);
        assert!(
            check
                .issues
                .iter()
                .any(|i| i.message.contains("run check again"))
        );
    }
}

impl Checker<'_> {
    /// The control keyspace (spec C26 §7.2): the checkpoint, the control log and the
    /// frames the write-ahead log's kept commits carry recover as an open would.
    fn control_keyspace(&mut self) {
        let t = Instant::now();
        let mut run = Run::new("control");
        let (frames, head, version) = match &self.wal {
            Some(w) => (w.control.clone(), w.head, w.version),
            None => (Vec::new(), self.base.map_or(0, |b| b.seq), 0),
        };
        let configured = crate::store::control_store::jobs_configured(self.root, version);
        let summary =
            match crate::store::control_store::recover_at_open(self.root, frames, head, configured)
            {
                Ok(None) => "no control keyspace".to_string(),
                Ok(Some(opened)) => format!(
                    "{} entries after control frame {}",
                    opened.state.len(),
                    opened.state.seq
                ),
                Err(e) => {
                    run.add(Issue::error(e.to_string()));
                    "the control keyspace does not recover".to_string()
                }
            };
        let mut done = run.done(summary);
        done.millis = t.elapsed().as_secs_f64() * 1000.0;
        self.checks.push(done);
    }
}

/// What the WAL holds, as replay would see it.
struct WalInfo {
    /// the last commit replay would keep
    head: u64,
    /// (seq, timestamp, kind code) of the commits replay would keep, in order
    commits: Vec<(u64, i64, u8)>,
    /// the control frames of the commits replay would keep
    control: Vec<crate::control::WalFrame>,
    /// the log's version
    version: u32,
}

/// The vocabulary check, finished after the permutations report their id references.
struct VocabRun {
    run: Run,
    summary: String,
    /// time of the vocabulary pass itself (the check is finished after the permutations)
    millis: f64,
}

/// Issues of a run of vocabulary blocks, and its first and last keys.
type ChunkScan = (Vec<Issue>, Option<(Vec<u8>, Vec<u8>)>);

/// Id references found while decoding the permutations.
#[derive(Default)]
struct IdRefs {
    checked: u64,
    issues: Vec<Issue>,
}

fn is_gen_name(n: &str) -> bool {
    n.strip_prefix("gen-")
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// `tag:payload` of an id.
fn id_str(id: Id) -> String {
    format!("{:?}", id)
}

/// What is wrong with `id` at quad position `pos` (`0..4` = s, p, o, g), if anything.
/// `delta_len` is `None` where delta-vocabulary ids cannot occur (the base index).
pub(crate) fn id_problem(
    id: Id,
    pos: usize,
    labels: Option<&crate::vocab::VocabIds>,
    delta_len: Option<u64>,
) -> Option<String> {
    let raw_tag = id.0 >> crate::id::PAYLOAD_BITS;
    if raw_tag > Tag::Date as u64 {
        return Some(format!("unknown id tag {raw_tag}"));
    }
    let tag = id.tag();
    if tag == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0 {
        return Some("query-local blank node in persistent data".into());
    }
    let ok_kind = match pos {
        0 => matches!(tag, Tag::Vocab | Tag::Delta | Tag::BNode),
        1 => matches!(tag, Tag::Vocab | Tag::Delta),
        2 => !matches!(tag, Tag::Undef | Tag::Special | Tag::Local),
        _ => id == Id::DEFAULT_GRAPH || matches!(tag, Tag::Vocab | Tag::Delta | Tag::BNode),
    };
    let what = ["subject", "predicate", "object", "graph"][pos];
    if !ok_kind {
        return Some(format!("{what} id of kind {tag:?} cannot occur there"));
    }
    match tag {
        Tag::Vocab => labels.filter(|map| map.rank(id).is_none()).map(|map| {
            let n = map.len;
            format!(
                "{what} vocabulary id {} is beyond the vocabulary ({n} terms)",
                id.payload()
            )
        }),
        Tag::Delta => match delta_len {
            None => Some(format!(
                "{what} is a delta-vocabulary id, which the base index never holds"
            )),
            Some(n) if id.payload() >= n => Some(format!(
                "{what} delta-vocabulary id {} is beyond the delta vocabulary ({n} terms)",
                id.payload()
            )),
            Some(_) => None,
        },
        _ => None,
    }
}

/// splitmix64 finalizer
#[inline]
fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Two independent 64-bit hashes of a quad (in `[s, p, o, g]` order). Summed over a
/// permutation they identify its set of quads whatever the sort order.
#[inline]
fn quad_hash(q: &[Id; 4]) -> (u64, u64) {
    let (mut a, mut b) = (0x243f_6a88_85a3_08d3u64, 0x1319_8a2e_0370_7344u64);
    for id in q {
        a = mix(a ^ id.0);
        b = mix(b.wrapping_add(id.0).rotate_left(29));
    }
    (a, b)
}

/// Mmap a file read-only (`None` for an empty file).
fn map(path: &Path) -> std::io::Result<Option<memmap2::Mmap>> {
    let f = std::fs::File::open(path)?;
    if f.metadata()?.len() == 0 {
        return Ok(None);
    }
    // SAFETY: a published generation file, which Sparkles never modifies in place. Assumes
    // that no external process modifies or truncates it while mapped.
    Ok(Some(unsafe { sparkles_io::mapping::map_published(&f)? }))
}

impl Checker<'_> {
    // ------------------------------------------------------------------ layout ------

    fn layout(&mut self) -> Option<String> {
        // Keep the observed pointer even if its directory has already
        // disappeared by the time we inspect it.
        let mut observed = None;
        let mut run = Run::new("layout");
        let root = self.root;
        match std::fs::read(root.join("CURRENT")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => run.add(
                Issue::error("CURRENT is missing: not a database, or its creation never completed")
                    .file("CURRENT"),
            ),
            Err(e) => run.add(Issue::error(format!("CURRENT: {e}")).file("CURRENT")),
            Ok(b) => {
                let name = String::from_utf8_lossy(&b).trim().to_string();
                observed = Some(name.clone());
                if !is_gen_name(&name) {
                    run.add(
                        Issue::error(format!("CURRENT names {name:?}, not a generation"))
                            .file("CURRENT"),
                    );
                } else if !root.join(&name).is_dir() {
                    run.add(
                        Issue::error(format!("CURRENT names {name}, which does not exist"))
                            .file("CURRENT"),
                    );
                } else {
                    self.current = Some(name);
                }
            }
        }
        match commit::read_dataset_file(root) {
            Ok(Some(id)) => self.dataset_id = Some(id),
            // only a database written before the first release lacks the file, and
            // open refuses it instead of giving it a baseline commit
            Ok(None) if self.current.is_some() => run.add(
                Issue::error(format!(
                    "dataset.json is missing, which only a database written before the first release lacks: open refuses the database. {}",
                    crate::formats::dump_and_reload(None)
                ))
                .file("dataset.json"),
            ),
            Ok(None) => {}
            Err(e) => run.add(Issue::error(e.to_string()).file("dataset.json")),
        }
        if let Some(name) = &self.current {
            let file = format!("{name}/commit.json");
            match commit::read_gen_commit(&root.join(name)) {
                Ok(Some((id, c, origin))) => {
                    if let Some(ds) = self.dataset_id
                        && id != ds
                    {
                        run.add(
                            Issue::error(format!(
                                "belongs to dataset {id}, not {ds}: open refuses the database"
                            ))
                            .file(&file),
                        );
                    }
                    self.base = Some(c);
                    self.origin = Some(origin);
                }
                Ok(None) => run.add(
                    Issue::error(format!(
                        "missing, which only a generation written before the first release lacks: open refuses the database. {}",
                        crate::formats::dump_and_reload(commit::read_written_by(root).as_deref())
                    ))
                    .file(&file),
                ),
                Err(e) => run.add(Issue::error(e.to_string()).file(&file)),
            }
        }
        if let Ok(b) = std::fs::read(root.join("prefixes.json"))
            && let Err(e) = serde_json::from_slice::<std::collections::BTreeMap<String, String>>(&b)
        {
            run.add(
                Issue::warning(format!(
                    "does not parse ({e}): open falls back to the generation's prefixes"
                ))
                .file("prefixes.json"),
            );
        }
        if let Err(e) = crate::store::read_index_settings(root) {
            run.add(Issue::error(e.to_string()).file(crate::store::INDEX_SETTINGS_FILE));
        }
        // leftovers of interrupted operations
        let cur_no = self.current.as_deref().map(commit::generation_number);
        let mut names: Vec<(String, bool)> = std::fs::read_dir(root)
            .map(|rd| {
                rd.flatten()
                    .map(|e| {
                        (
                            e.file_name().to_string_lossy().into_owned(),
                            e.file_type().is_ok_and(|t| t.is_dir()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        // generations kept on purpose: named snapshots and the retention window
        // without the dataset's id, which an error above reports, nothing is known of them
        let mut retention_known = false;
        let retained = match (self.dataset_id, cur_no) {
            (Some(id), Some(c)) => match crate::history::retained_offline(root, id, c) {
                Ok(kept) => {
                    retention_known = true;
                    kept
                }
                Err(e) => {
                    run.add(Issue::error(format!(
                        "the generations that snapshots and the retention window keep cannot be determined: {e}"
                    )));
                    Default::default()
                }
            },
            _ => Default::default(),
        };
        for (n, is_dir) in &names {
            if *is_dir && is_gen_name(n) && retained.contains_key(&commit::generation_number(n)) {
                continue;
            }
            let msg = if crate::history::STORE_TEMP_FILES.contains(&n.as_str()) {
                Some(
                    "a temporary file of an interrupted write, which the next open removes"
                        .to_string(),
                )
            } else if n.ends_with(".tmp") {
                Some("a temporary file of an interrupted write; safe to remove".to_string())
            } else if *is_dir && n.starts_with("gen-") && n.contains(crate::history::SET_ASIDE) {
                Some(
                    "a generation above CURRENT that open set aside instead of removing; inspect it, then rename it back and point CURRENT at it, or delete it"
                        .to_string(),
                )
            } else if matches!(n.as_str(), "text.new" | "text.old" | "text.configure") {
                Some("left by an interrupted full-text rebuild; removed on open".to_string())
            } else if n.ends_with(".deleting") {
                Some("left by an interrupted deletion; safe to remove".to_string())
            } else if n.starts_with("commits.bin.corrupt-") {
                Some("a damaged commit catalog an earlier open set aside".to_string())
            } else if *is_dir && is_gen_name(n) && Some(n.as_str()) != self.current.as_deref() {
                let no = commit::generation_number(n);
                Some(if cur_no.is_some_and(|c| no < c) && !retention_known {
                    "an old generation that a snapshot or the retention window may keep; leave it in place until the error above is repaired".to_string()
                } else if cur_no.is_some_and(|c| no < c) {
                    "an old generation whose removal after a compaction was interrupted; safe to remove".to_string()
                } else {
                    "newer than CURRENT, which the next open removes if it is an unfinished rebuild and sets aside otherwise"
                        .to_string()
                })
            } else {
                None
            };
            if let Some(m) = msg {
                run.add(Issue::warning(format!("leftover: {m}")).file(n.as_str()));
            }
        }
        if let Some(name) = &self.current
            && root.join(name).join("tmp").exists()
        {
            run.add(
                Issue::warning(
                    "leftover: temporary files of an interrupted index build; safe to remove",
                )
                .file(format!("{name}/tmp")),
            );
        }
        let summary = match (&self.current, self.dataset_id) {
            (Some(g), Some(id)) => format!("CURRENT names {g}; dataset {id}"),
            (Some(g), None) => format!("CURRENT names {g}"),
            (None, _) => "no usable generation".to_string(),
        };
        self.checks.push(run.done(summary));
        observed
    }

    // -------------------------------------------------------------- generation ------

    fn generation(&mut self, dir: &Path, name: &str) {
        let mut run = Run::new("generation");
        let meta_file = format!("{name}/meta.json");
        let written_by = dir.parent().and_then(crate::commit::read_written_by);
        match crate::builder::read_index_meta(dir, written_by.as_deref()) {
            Ok(m) => self.meta = Some(m),
            Err(e) => run.add(Issue::error(e.to_string()).file(&meta_file)),
        }
        let stats_file = format!("{name}/stats.json");
        match std::fs::read(dir.join("stats.json")) {
            Err(e) => run.add(Issue::error(e.to_string()).file(&stats_file)),
            Ok(b) => match serde_json::from_slice::<Stats>(&b) {
                Err(e) => run.add(Issue::error(format!("does not parse: {e}")).file(&stats_file)),
                Ok(mut s) => {
                    let directory = self.meta.as_ref().and_then(|m| m.directory.as_deref());
                    if let Err(e) = s.map_sets(dir, directory).and_then(|_| s.verify_sets()) {
                        run.add(Issue::error(e.to_string()).file(format!("{name}/stats.bin")));
                    }
                    if let Some(m) = &self.meta
                        && s.quads != m.quads
                    {
                        run.add(
                            Issue::warning(format!(
                                "counts {} quads, meta.json {}: planner statistics are off",
                                s.quads, m.quads
                            ))
                            .file(&stats_file),
                        );
                    }
                    if let Some(why) = s.correlations.refusal() {
                        run.add(Issue::warning(why).file(&stats_file));
                    }
                    if let Some(c) = s.correlations.get()
                        && let Some(why) = crate::builder::correlations::check(&s, c)
                    {
                        run.add(
                            Issue::warning(format!(
                                "correlations: {why}: planner statistics are off"
                            ))
                            .file(&stats_file),
                        );
                    }
                }
            },
        }
        if let (Some(b), Some(m), Some(origin)) = (self.base, &self.meta, &self.origin)
            && origin != "baseline"
            && b.quads != m.quads
        {
            run.add(
                Issue::warning(format!(
                    "the base commit {} counts {} quads, the index holds {}",
                    b.seq, b.quads, m.quads
                ))
                .file(format!("{name}/commit.json"))
                .seq(b.seq),
            );
        }
        let summary = match (&self.meta, self.base, &self.origin) {
            (Some(m), Some(b), Some(o)) => format!(
                "{name}: {} quads, {} terms; base commit {} ({o})",
                m.quads, m.terms, b.seq
            ),
            (Some(m), _, _) => format!("{name}: {} quads, {} terms", m.quads, m.terms),
            _ => format!("{name}: no usable metadata"),
        };
        self.checks.push(run.done(summary));
    }

    // -------------------------------------------------------------- vocabulary ------

    fn partitioned(&mut self, dir: &Path, name: &str) -> Result<()> {
        let d = self.meta.as_ref().unwrap().directory.as_deref().unwrap();
        d.verify(dir, true, || Ok(()))?;
        let vocab =
            crate::vocab::Vocab::open_partitioned(dir, d, &mut crate::budgeted::Unlimited)?.value;
        self.labels = Some(vocab.ids());
        let mut run = Run::new("vocabulary");
        for p in &d.partitions {
            let stem = p.owner.stem("v");
            let local =
                Self::scan_vocabulary(dir, name, &stem, Some(p.terms), p.fsst.is_some(), self.full);
            run.extend(local.run.issues);
        }
        self.checks.push(run.done(format!(
            "{} keys across {} partitions",
            vocab.len(),
            d.partitions.len()
        )));
        let mut totals = Run::new("permutations");
        let mut expected = None;
        for perm in Perm::ALL {
            let mut summary = Run::new(format!("perm.{}", perm.name()));
            let index = crate::index::PermIndex::open_ranges(
                dir,
                perm,
                d,
                &mut crate::budgeted::Unlimited,
            )?;
            if perm == Perm::Spo {
                index.validate_run_ids(
                    self.labels.as_ref().unwrap(),
                    self.meta.as_ref().unwrap().virtual_gspo(),
                    None,
                    || Ok(()),
                )?;
            }
            let mut digest = (0u64, 0u64);
            let virtual_graph = perm == Perm::Gspo
                && self
                    .meta
                    .as_ref()
                    .unwrap()
                    .has_feature(crate::builder::FEATURE_DEFAULT_GSPO);
            if self.full && (virtual_graph || d.layout.is_some()) {
                let mut previous = None;
                for b in 0..index.blocks.len() {
                    let block = index.decode_block(b)?;
                    for row in 0..index.blocks[b].rows as usize {
                        let key = block.key(row);
                        if (virtual_graph && key[0] != Id::DEFAULT_GRAPH.0)
                            || previous.is_some_and(|k| k >= key)
                        {
                            return Err(Error::Corrupt("invalid logical permutation row".into()));
                        }
                        previous = Some(key);
                        let (a, h) = quad_hash(&perm.to_quad(&key));
                        digest.0 = digest.0.wrapping_add(a);
                        digest.1 = digest.1.wrapping_add(h);
                    }
                }
            }
            for r in d.permutations.get(perm) {
                let stem = r.owner.stem(perm.name());
                let scan =
                    crate::store::tier::with_member(d, dir, &format!("{stem}.dat"), |path| {
                        Ok(scan_perm(
                            dir,
                            name,
                            perm,
                            Some(r.rows),
                            self.labels.as_ref(),
                            self.full,
                            Some((&stem, d.shift, path)),
                        ))
                    })?;
                summary.extend(scan.check.issues);
                summary.extend(scan.id_issues);
                if d.layout.is_none()
                    && let Some((a, b)) = scan.hash
                {
                    digest.0 = digest.0.wrapping_add(a);
                    digest.1 = digest.1.wrapping_add(b);
                }
            }
            if self.full
                && expected
                    .replace(digest)
                    .is_some_and(|prior| prior != digest)
            {
                totals.add(Issue::error(format!(
                    "{} contains different quads",
                    perm.name()
                )));
            }
            self.checks
                .push(summary.done(format!("{} rows", index.rows)));
        }
        self.checks.push(totals.done("7 logical permutations"));
        Ok(())
    }

    fn vocabulary(&mut self, dir: &Path, name: &str) -> VocabRun {
        let meta = self.meta.as_ref();
        let result = Self::scan_vocabulary(
            dir,
            name,
            "vocab",
            meta.map(|m| m.terms),
            meta.is_some_and(|m| m.has_feature(crate::builder::FEATURE_FSST_VOCAB)),
            self.full,
        );
        self.labels = meta.map(|m| crate::vocab::VocabIds::format5(m.terms));
        result
    }
    fn scan_vocabulary(
        dir: &Path,
        name: &str,
        stem: &str,
        terms: Option<u64>,
        coded: bool,
        full: bool,
    ) -> VocabRun {
        let mut run = Run::new("vocabulary");
        let off_file = format!("{name}/{stem}.off");
        let dat_file = format!("{name}/{stem}.dat");
        let off = match std::fs::read(dir.join(stem).with_extension("off")) {
            Ok(b) => b,
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(&off_file));
                return VocabRun {
                    millis: run.millis(),
                    run,
                    summary: "unreadable".into(),
                };
            }
        };
        let data = match map(&dir.join(stem).with_extension("dat")) {
            Ok(m) => m,
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(&dat_file));
                return VocabRun {
                    millis: run.millis(),
                    run,
                    summary: "unreadable".into(),
                };
            }
        };
        let data: &[u8] = data.as_deref().unwrap_or(&[]);
        // the FSST tables of a vocabulary whose meta.json says it is FSST-coded
        let fsst_file = format!("{name}/{stem}.fsst");
        let fsst = match coded {
            true => {
                match std::fs::read(dir.join(stem).with_extension("fsst"))
                    .map_err(Error::from)
                    .and_then(|b| crate::vocab::fsst::Tables::decode(&b))
                {
                    Ok(t) => Some(t),
                    Err(e) => {
                        run.add(Issue::error(e.to_string()).file(&fsst_file));
                        return VocabRun {
                            millis: run.millis(),
                            run,
                            summary: "unreadable".into(),
                        };
                    }
                }
            }
            _ => None,
        };
        let fsst = fsst.as_ref();
        if off.len() < 8 || off.len() % 8 != 0 {
            run.add(
                Issue::error(format!(
                    "{} bytes: not a list of 8-byte offsets and a count",
                    off.len()
                ))
                .file(&off_file),
            );
            return VocabRun {
                millis: run.millis(),
                run,
                summary: "unreadable".into(),
            };
        }
        let u64_at = |i: usize| u64::from_le_bytes(off[i * 8..i * 8 + 8].try_into().unwrap());
        let count = u64_at(off.len() / 8 - 1);
        let nb = off.len() / 8 - 1;
        let mut summary = format!("{count} terms in {nb} blocks");
        if nb as u64 != count.div_ceil(FC_BLOCK as u64) {
            run.add(
                Issue::error(format!(
                    "{nb} blocks cannot hold {count} terms ({FC_BLOCK} per block)"
                ))
                .file(&off_file),
            );
            return VocabRun {
                millis: run.millis(),
                run,
                summary,
            };
        }
        if let Some(terms) = terms
            && terms != count
        {
            run.add(
                Issue::error(format!("{count} terms, but meta.json counts {}", terms))
                    .file(&off_file),
            );
        }
        let offsets: Vec<usize> = (0..nb).map(|b| u64_at(b) as usize).collect();
        for b in 0..nb {
            let bad = offsets[b] >= data.len() || (b > 0 && offsets[b] <= offsets[b - 1]);
            if bad {
                run.add(
                    Issue::error(format!(
                        "block {b} starts at byte {}, out of order or past the end of vocab.dat ({} bytes)",
                        offsets[b],
                        data.len()
                    ))
                    .file(&off_file)
                    .block(b),
                );
                return VocabRun {
                    millis: run.millis(),
                    run,
                    summary,
                };
            }
        }
        // ids are usable from here on (the order is what makes them comparable)

        let block_len = |b: usize| FC_BLOCK.min(count as usize - b * FC_BLOCK);
        if full {
            // every key, blocks in parallel chunks; a block must end where the next begins
            let chunk = 4096;
            let parts: Vec<ChunkScan> = (0..nb.div_ceil(chunk))
                .into_par_iter()
                .map(|ci| {
                    let mut issues = Vec::new();
                    let mut first: Option<Vec<u8>> = None;
                    let mut key: Vec<u8> = Vec::new();
                    let mut have_prev = false;
                    for b in ci * chunk..((ci + 1) * chunk).min(nb) {
                        let end = if b + 1 < nb {
                            offsets[b + 1]
                        } else {
                            data.len()
                        };
                        let mut pos = offsets[b];
                        let n = block_len(b);
                        for i in 0..n {
                            let id = (b * FC_BLOCK + i) as u64;
                            let at = pos as u64;
                            let parsed = read_varint_checked(data, &mut pos).and_then(|shared| {
                                let word = read_varint_checked(data, &mut pos)? as usize;
                                // an FSST-coded entry after the first of its block
                                // stores its length shifted, with the low bit set
                                // when its bytes are codes
                                Some(match fsst {
                                    Some(_) if i > 0 => (shared as usize, word >> 1, word & 1 == 1),
                                    _ => (shared as usize, word, false),
                                })
                            });
                            let Some((shared, len, coded)) = parsed.filter(|&(s, l, _)| {
                                (i > 0 || s == 0)
                                    && s <= key.len()
                                    && pos.checked_add(l).is_some_and(|e| e <= end)
                            }) else {
                                issues.push(
                                    Issue::error(format!(
                                        "term {id} is not a valid front-coded entry"
                                    ))
                                    .block(b)
                                    .offset(at)
                                    .id(id.to_string()),
                                );
                                // the rest of the block cannot be decoded
                                have_prev = false;
                                break;
                            };
                            let prev = std::mem::take(&mut key);
                            key.extend_from_slice(&prev[..shared]);
                            let bytes = &data[pos..pos + len];
                            match fsst {
                                Some(t) if coded => {
                                    let t = t.table(id);
                                    if !t.valid(bytes) {
                                        issues.push(
                                            Issue::error(format!(
                                                "term {id} has FSST codes that the table does not hold"
                                            ))
                                            .block(b)
                                            .offset(at)
                                            .id(id.to_string()),
                                        );
                                    }
                                    t.decode_exact(bytes, &mut key);
                                }
                                _ => key.extend_from_slice(bytes),
                            }
                            pos += len;
                            if have_prev && key <= prev {
                                issues.push(
                                    Issue::error(format!(
                                        "term {id} does not sort after term {}",
                                        id - 1
                                    ))
                                    .block(b)
                                    .offset(at)
                                    .id(id.to_string()),
                                );
                            } else if i > 0
                                && shared < prev.len()
                                && shared < key.len()
                                && key[shared] == prev[shared]
                            {
                                // a lookup compares keys by their shared prefixes and
                                // needs the longest one (`Vocab::find_in_block`)
                                issues.push(
                                    Issue::error(format!(
                                        "term {id} stores a shorter shared prefix than it has with term {}",
                                        id - 1
                                    ))
                                    .block(b)
                                    .offset(at)
                                    .id(id.to_string()),
                                );
                            }
                            if first.is_none() {
                                first = Some(key.clone());
                            }
                            have_prev = true;
                        }
                        if have_prev && pos != end {
                            issues.push(
                                Issue::error(format!(
                                    "block {b} ends at byte {pos}, the next starts at {end}"
                                ))
                                .block(b)
                                .offset(pos as u64),
                            );
                        }
                    }
                    let ends = first.map(|f| (f, key));
                    (issues, ends)
                })
                .collect();
            let mut prev_last: Option<Vec<u8>> = None;
            for (ci, (issues, ends)) in parts.into_iter().enumerate() {
                run.extend(issues.into_iter().map(|i| i.file(&dat_file)));
                if let Some((first, last)) = ends {
                    if let Some(p) = &prev_last
                        && first <= *p
                    {
                        let id = ci * chunk * FC_BLOCK;
                        run.add(
                            Issue::error(format!("term {id} does not sort after term {}", id - 1))
                                .file(&dat_file)
                                .block(ci * chunk)
                                .id(id.to_string()),
                        );
                    }
                    prev_last = Some(last);
                }
            }
            summary.push_str(", every key checked for order");
            if fsst.is_some() {
                summary.push_str(" and its FSST codes");
            }
        } else {
            // the first key of each block: what lookups binary-search
            let mut prev: Option<&[u8]> = None;
            for (b, &start) in offsets.iter().enumerate() {
                let mut pos = start;
                let first = read_varint_checked(data, &mut pos)
                    .filter(|&s| s == 0)
                    .and_then(|_| read_varint_checked(data, &mut pos))
                    .and_then(|len| data.get(pos..pos.checked_add(usize::try_from(len).ok()?)?));
                match first {
                    None => run.add(
                        Issue::error(format!("the first key of block {b} is not a valid entry"))
                            .file(&dat_file)
                            .block(b)
                            .offset(start as u64),
                    ),
                    Some(k) => {
                        if prev.is_some_and(|p| k <= p) {
                            run.add(
                                Issue::error(format!(
                                    "block {b} does not sort after block {}",
                                    b - 1
                                ))
                                .file(&dat_file)
                                .block(b)
                                .offset(start as u64),
                            );
                        }
                        prev = Some(k);
                    }
                }
            }
            summary.push_str(", block first keys checked for order");
        }
        match crate::vocab::verify_sparse_index(&dir.join(stem), &offsets, data) {
            Ok(n) => summary.push_str(&format!(", sparse index of {n} keys")),
            // index format 5 requires the sparse index, so a missing one or one that
            // does not describe this vocabulary is an error, as the open refuses it
            Err(m) => run.add(Issue::error(m).file(format!("{name}/{stem}.idx"))),
        }
        match crate::vocab::verify_numeric_column(&dir.join(stem), coded, full) {
            None => {}
            Some(Ok(n)) => summary.push_str(&format!(", numeric column of {n} values")),
            Some(Err((error, m))) => run.add(
                if error {
                    Issue::error(m)
                } else {
                    Issue::warning(m)
                }
                .file(format!("{name}/{stem}.num")),
            ),
        }
        VocabRun {
            millis: run.millis(),
            run,
            summary,
        }
    }

    /// The predicate patterns (`patterns.bin`): their layout, and in a full check their
    /// checksum and every subject's pattern against SPO. A version this build does not
    /// read is a warning, since queries then read the permutations.
    fn patterns(&mut self, dir: &Path, name: &str) {
        let mut run = Run::new("patterns");
        let file = format!("{name}/{}", crate::patterns::FILE);
        let recorded = self.meta.as_ref().and_then(|m| m.patterns.clone());
        let summary = match crate::patterns::PatternFile::open(dir) {
            Ok(None) => {
                if recorded.as_ref().is_some_and(|p| p.format > 0) {
                    run.add(
                        Issue::warning(
                            "meta.json records predicate patterns but the file is missing: queries read the permutations",
                        )
                        .file(&file),
                    );
                }
                match recorded.and_then(|p| p.skipped) {
                    Some(why) => format!("none ({why})"),
                    None => "none".to_string(),
                }
            }
            Err(e @ Error::Unsupported(_)) => {
                run.add(Issue::warning(e.to_string()).file(&file));
                "not used".to_string()
            }
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(&file));
                "unreadable".to_string()
            }
            Ok(Some(f)) if !self.full => format!("{} bytes", f.bytes()),
            Ok(Some(_)) => match crate::patterns::verify(dir, MAX_ISSUES) {
                Ok((problems, summary)) => {
                    for p in problems {
                        run.add(Issue::error(p).file(&file));
                    }
                    summary
                }
                Err(e) => {
                    run.add(Issue::error(e.to_string()).file(&file));
                    "unreadable".to_string()
                }
            },
        };
        self.checks.push(run.done(summary));
    }

    /// The reifier proposition-term index (`reifiers.bin`): its layout, and in a full
    /// check its checksum, order and exact entries against POS. A version this build
    /// does not read is a warning, since claim lookups fall back to scanning.
    fn reifiers(&mut self, dir: &Path, name: &str) {
        let mut run = Run::new("reifiers");
        let file = format!("{name}/{}", crate::reifiers::FILE);
        let recorded = self.meta.as_ref().and_then(|m| m.reifiers.clone());
        let fsst = self
            .meta
            .as_ref()
            .is_some_and(|m| m.has_feature(crate::builder::FEATURE_FSST_VOCAB));
        let summary = match crate::reifiers::ReifierFile::open(dir) {
            Ok(None) => {
                if recorded
                    .as_ref()
                    .is_some_and(|r| r.entries > 0 || r.bytes > 0)
                {
                    run.add(
                        Issue::warning(
                            "meta.json records a reifier index but the file is missing: claim lookups fall back to scanning",
                        )
                        .file(&file),
                    );
                }
                "none".to_string()
            }
            Err(e @ Error::Unsupported(_)) => {
                run.add(Issue::warning(e.to_string()).file(&file));
                "not used".to_string()
            }
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(&file));
                "unreadable".to_string()
            }
            Ok(Some(f)) => {
                if let Some(mismatch) =
                    crate::reifiers::metadata_mismatch(dir, &f, recorded.as_ref())
                {
                    run.add(Issue::error(mismatch).file(&file));
                }
                if !self.full {
                    format!("{} entries, {} bytes", f.entries(), f.bytes())
                } else {
                    match crate::reifiers::verify(dir, fsst, MAX_ISSUES) {
                        Ok((problems, summary)) => {
                            for p in problems {
                                run.add(Issue::error(p).file(&file));
                            }
                            summary
                        }
                        Err(e) => {
                            run.add(Issue::error(e.to_string()).file(&file));
                            "unreadable".to_string()
                        }
                    }
                }
            }
        };
        self.checks.push(run.done(summary));
    }

    fn delta_vocabulary(&mut self, dir: &Path, name: &str) {
        let mut run = Run::new("delta-vocabulary");
        let file = format!("{name}/delta.vocab");
        let buf = match std::fs::read(dir.join("delta.vocab")) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(&file));
                self.checks.push(run.done("unreadable"));
                return;
            }
        };
        let parsed = match parse_delta(&buf) {
            Ok(p) => p,
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(&file));
                self.checks.push(run.done("unreadable"));
                return;
            }
        };
        let (keys, pos) = (parsed.keys, parsed.end);
        // zero bytes after the last chunk are space preallocated for the next ones
        let preallocated = buf[pos..].iter().all(|&b| b == 0);
        if pos != buf.len() && !preallocated {
            run.add(
                Issue::warning(format!(
                    "{} bytes of a torn entry at the end: dropped on open",
                    buf.len() - pos
                ))
                .file(&file)
                .offset(pos as u64),
            );
        }
        if self.full {
            let mut seen: rustc_hash::FxHashMap<&[u8], usize> = Default::default();
            for (i, k) in keys.iter().enumerate() {
                if let Some(j) = seen.insert(k, i) {
                    run.add(
                        Issue::error(format!(
                            "entry {i} repeats entry {j}: every later delta id would shift on open"
                        ))
                        .file(&file)
                        .id(i.to_string()),
                    );
                }
            }
        }
        self.dvocab_len = Some(keys.len() as u64);
        let mut summary = format!("{} terms added by updates", keys.len());
        if parsed.chunks > 0 {
            summary.push_str(&format!(", {} chunks", parsed.chunks));
        }
        if pos != buf.len() && preallocated {
            summary.push_str(&format!("; {} bytes preallocated", buf.len() - pos));
        }
        self.checks.push(run.done(summary));
    }

    // ------------------------------------------------------------ permutations ------

    fn permutations(&mut self, dir: &Path, name: &str) -> IdRefs {
        let full = self.full;
        let quads = self.meta.as_ref().map(|m| m.quads);
        let labels = self.labels.as_ref();
        // every generation this build reads is segmented (spec X07 §6.5)
        let scans: Vec<PermScan> = Perm::ALL
            .par_iter()
            .map(|&p| scan_perm(dir, name, p, quads, labels, full, None))
            .collect();
        let t0 = Instant::now();
        let mut refs = IdRefs::default();
        let mut run = Run::new("permutations");
        let rows: Vec<(Perm, u64)> = scans
            .iter()
            .filter_map(|s| s.rows.map(|r| (s.perm, r)))
            .collect();
        if let Some(&(_, r0)) = rows.first()
            && rows.iter().any(|&(_, r)| r != r0)
        {
            let list: Vec<String> = rows
                .iter()
                .map(|(p, r)| format!("{} {r}", p.name()))
                .collect();
            run.add(Issue::error(format!(
                "the permutations hold different numbers of rows: {}",
                list.join(", ")
            )));
        }
        let mut summary = match rows.first() {
            Some((_, r)) => format!("{} permutations, {r} rows each (metadata)", rows.len()),
            None => "no readable permutation".into(),
        };
        if full {
            let hashes: Vec<(Perm, (u64, u64))> = scans
                .iter()
                .filter_map(|s| s.hash.map(|h| (s.perm, h)))
                .collect();
            let hash_of = |p: Perm| hashes.iter().find(|(q, _)| *q == p).map(|(_, h)| *h);
            // the most common hash stands for the intended set of quads
            let mut votes: Vec<((u64, u64), usize)> = Vec::new();
            for (_, h) in &hashes {
                match votes.iter_mut().find(|(v, _)| v == h) {
                    Some(v) => v.1 += 1,
                    None => votes.push((*h, 1)),
                }
            }
            votes.sort_by_key(|v| std::cmp::Reverse(v.1));
            let majority = votes
                .first()
                .filter(|v| v.1 * 2 > hashes.len())
                .map(|v| v.0);
            if let (Some(spo), Some(gspo)) = (hash_of(Perm::Spo), hash_of(Perm::Gspo))
                && spo != gspo
            {
                run.add(Issue::error("SPO and GSPO do not hold the same quads"));
            }
            for (p, h) in &hashes {
                if majority.is_none_or(|m| m != *h) {
                    run.add(
                        Issue::error(format!(
                            "{} does not hold the same quads as the other permutations",
                            p.name()
                        ))
                        .file(format!("{name}/{}.dat", p.name())),
                    );
                }
            }
            let skipped = Perm::ALL.len() - hashes.len();
            summary = if skipped == 0 {
                match rows.first() {
                    Some((_, r)) => format!("all 7 permutations hold the same {r} quads"),
                    None => summary,
                }
            } else {
                format!(
                    "{} of 7 permutations compared ({skipped} could not be decoded)",
                    hashes.len()
                )
            };
        }
        let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
        for s in scans {
            refs.checked += s.ids_checked;
            refs.issues.extend(s.id_issues);
            self.checks.push(s.check);
        }
        let mut check = run.done(summary);
        check.millis = elapsed;
        self.checks.push(check);
        refs
    }

    // --------------------------------------------------------------------- WAL ------

    fn wal_check(&mut self, dir: &Path, name: &str) {
        let mut run = Run::new("wal");
        let file = format!("{name}/wal.log");
        let buf = match std::fs::read(dir.join("wal.log")) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                run.add(Issue::warning("missing: created on open").file(&file));
                Vec::new()
            }
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(&file));
                self.checks.push(run.done("unreadable"));
                return;
            }
        };
        // a writer writes a commit's new delta terms at the same time as its WAL records,
        // so after a crash only commits that were not durable yet can name terms that
        // delta.vocab lacks (a torn tail). Counted again now, it covers every commit
        // before them. On a live store the last commit's terms can still be on their
        // way: the file is read again a few times before they count as missing.
        let terms = || match std::fs::read(dir.join("delta.vocab")) {
            Ok(b) => parse_delta(&b).ok().map(|p| p.keys.len() as u64),
            Err(_) => self.dvocab_len,
        };
        let named = buf
            .as_chunks::<WAL_REC>()
            .0
            .iter()
            .filter(|r| matches!(r[0], WAL_INSERT | WAL_DELETE))
            .flat_map(|r| {
                (0..4).map(move |j| {
                    Id(u64::from_le_bytes(
                        r[1 + j * 8..9 + j * 8].try_into().unwrap(),
                    ))
                })
            })
            .filter(|id| id.tag() == Tag::Delta)
            .map(|id| id.payload() + 1)
            .max()
            .unwrap_or(0);
        let mut dvocab_len = terms();
        for _ in 0..4 {
            if dvocab_len.is_none_or(|n| n >= named) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
            dvocab_len = terms();
        }
        // the commit the base holds
        let base_seq = self.base.map(|b| b.seq);
        let base_ts = self.base.map_or(i64::MIN, |b| b.timestamp_ms);
        // The first record by the open's rule, on the whole file: a header record, or
        // the zeros of a header torn at the log's creation. The pre-release headerless
        // log and a record of zeros with bytes after it are refused as open refuses them.
        if let Err(e) = crate::store::wal::committed_version_of(&buf, &dir.join("wal.log")) {
            run.add(
                Issue::error(format!("{e}: open refuses the database"))
                    .file(&file)
                    .offset(0),
            );
            self.checks.push(run.done("refused"));
            return;
        }
        // zero bytes after the last record are space preallocated for the next commits
        let zero = |r: &[u8]| r.iter().all(|&b| b == 0);
        let logical = buf
            .iter()
            .rposition(|&b| b != 0)
            .map_or(0, |p| (p + 1).next_multiple_of(WAL_REC).min(buf.len()));
        let preallocated = buf.len() - logical;
        let buf = &buf[..logical];
        let recs = buf.as_chunks::<WAL_REC>().0;
        // whether damage at record `i` is a torn tail that open truncates, by the rule
        // open uses
        let torn_at = |i: usize, prev_seq: Option<u64>| {
            crate::store::wal_torn_from(buf, i, prev_seq.map_or(0, |s| s + 1))
        };
        // the commits that have an annotation, to find a commit of a group that reached
        // the disk without the one it asked for (see `commit::WAL_FLAG_ANNOTATED`)
        let annotated = self
            .dataset_id
            .and_then(|id| crate::annotations::seqs_of(self.root, id));
        let (mut prev_seq, mut prev_ts) = (base_seq, base_ts);
        let mut commits: Vec<(u64, i64, u8)> = Vec::new();
        let mut control: Vec<crate::control::WalFrame> = Vec::new();
        let mut txn_control: Vec<u8> = Vec::new();
        let mut data_recs = 0usize;
        let mut txn_start = 0usize;
        let mut good = 0usize;
        let mut torn = false;
        // the log's version: 0 without a header record
        let mut version = 0u32;
        let mut ids_checked = 0u64;
        // the id problems of the current transaction, reported when its commit record
        // shows whether it is torn; and whether one is a delta id beyond delta.vocab
        let mut txn_issues: Vec<Issue> = Vec::new();
        let mut txn_missing_terms = false;
        for (i, rec) in recs.iter().enumerate() {
            let at = (i * WAL_REC) as u64;
            let q: [Id; 4] = std::array::from_fn(|j| {
                Id(u64::from_le_bytes(
                    rec[1 + j * 8..9 + j * 8].try_into().unwrap(),
                ))
            });
            match rec[0] {
                // the header record of a log written by a release with log versions
                WAL_HEADER if i == 0 => {
                    match crate::store::wal::header_version(rec, &dir.join("wal.log")) {
                        Ok(v) => version = v,
                        Err(e) => {
                            run.add(Issue::error(e.to_string()).file(&file).offset(0));
                            torn = true;
                            break;
                        }
                    }
                    txn_start = 1;
                    good = WAL_REC;
                }
                WAL_INSERT | WAL_DELETE => {
                    data_recs += 1;
                    for (pos, id) in q.iter().enumerate() {
                        ids_checked += 1;
                        if let Some(p) = id_problem(*id, pos, self.labels.as_ref(), dvocab_len) {
                            txn_missing_terms |= id.tag() == Tag::Delta
                                && dvocab_len.is_some_and(|n| id.payload() >= n);
                            txn_issues.push(
                                Issue::error(format!("record {i}: {p}"))
                                    .file(&file)
                                    .offset(at)
                                    .row(i as u64)
                                    .id(id_str(*id)),
                            );
                        }
                    }
                }
                WAL_CONFIGURATION => {}
                WAL_CONTROL => txn_control.extend_from_slice(&rec[1..]),
                WAL_COMMIT => {
                    let data = &buf[txn_start * WAL_REC..i * WAL_REC];
                    let n = i - txn_start;
                    let n = format!("{n} transaction record{}", if n == 1 { "" } else { "s" });
                    let meta = commit::open_wal_commit(rec, data);
                    if meta.is_none() {
                        let suffix_torn = torn_at(i, prev_seq);
                        let message = if suffix_torn {
                            format!(
                                "the transaction ({n} from offset {}) has lost its modern commit metadata, and no later commit shows it was durable: it is treated as torn and truncated on open",
                                txn_start * WAL_REC
                            )
                        } else {
                            format!(
                                "missing modern commit metadata in the transaction ({n} from offset {}) ending at byte {}: a later commit proves it durable, so open refuses the database",
                                txn_start * WAL_REC,
                                (i + 1) * WAL_REC
                            )
                        };
                        let issue = if suffix_torn {
                            Issue::warning(message)
                        } else {
                            Issue::error(message)
                        };
                        run.add(issue.file(&file).offset(at).row(i as u64));
                        torn = true;
                        break;
                    }
                    if !matches!(meta, Some(Err(())))
                        && let Err(error) = crate::store::wal::configuration_records(
                            data,
                            version,
                            match &meta {
                                Some(Ok((_, _, _, flags))) => *flags,
                                _ => 0,
                            },
                        )
                    {
                        run.add(
                            Issue::error(error.to_string())
                                .file(&file)
                                .offset(at)
                                .row(i as u64),
                        );
                        torn = true;
                        break;
                    }
                    let issues = std::mem::take(&mut txn_issues);
                    let missing_terms = std::mem::take(&mut txn_missing_terms);
                    // damage that no later commit record shows was durable is a torn tail
                    let torn_here = (matches!(meta, Some(Err(())))
                        || (missing_terms && matches!(meta, Some(Ok(_)))))
                        && torn_at(i, prev_seq);
                    if torn_here && missing_terms && matches!(meta, Some(Ok(_))) {
                        run.add(
                            Issue::warning(format!(
                                "the transaction ({n} from offset {}) names delta terms that delta.vocab lacks, and no later commit shows it was durable: the terms did not reach the disk before a crash, so it is treated as torn and truncated on open",
                                txn_start * WAL_REC
                            ))
                            .file(&file)
                            .offset(at)
                            .row(i as u64),
                        );
                        torn = true;
                        break;
                    }
                    if let (Some(set), Some(Ok((seq, _, _, flags)))) = (&annotated, &meta)
                        && flags & commit::WAL_FLAG_ANNOTATED != 0
                        && !set.contains(seq)
                    {
                        if torn_at(i, prev_seq) {
                            run.add(
                                Issue::warning(format!(
                                    "the annotation of commit {seq} is missing from annotations.bin, and no later commit shows it was durable: it did not reach the disk before a crash, so the commit is treated as torn and truncated on open"
                                ))
                                .file(&file)
                                .offset(at)
                                .row(i as u64)
                                .seq(*seq),
                            );
                            torn = true;
                            break;
                        }
                        run.add(
                            Issue::warning(format!(
                                "the annotation of commit {seq} is missing from annotations.bin; a later commit shows it was durable, so it keeps its place without its message"
                            ))
                            .file("annotations.bin")
                            .seq(*seq),
                        );
                    }
                    // a torn transaction is truncated whole, whatever ids it names
                    if !torn_here {
                        for issue in issues {
                            run.add(issue);
                        }
                    }
                    match meta {
                        Some(Err(())) if torn_here => {
                            run.add(
                                Issue::warning(format!(
                                    "the transaction ({n} from offset {}) fails its checksum, and no later commit shows it was durable: it is treated as torn and truncated on open",
                                    txn_start * WAL_REC
                                ))
                                .file(&file)
                                .offset(at)
                                .row(i as u64),
                            );
                            torn = true;
                            break;
                        }
                        Some(Err(())) => {
                            run.add(
                                Issue::error(format!(
                                    "checksum mismatch in the transaction ({n} from offset {}) ending at byte {}: open refuses the database",
                                    txn_start * WAL_REC,
                                    (i + 1) * WAL_REC
                                ))
                                .file(&file)
                                .offset(at)
                                .row(i as u64),
                            );
                            // go on as if it were the next commit, to find further damage
                            let seq = prev_seq.map_or(0, |s| s + 1);
                            prev_seq = Some(seq);
                            commits.push((seq, prev_ts, 255));
                        }
                        Some(Ok((seq, ts, kind, _))) => {
                            let expect = prev_seq.map_or(0, |s| s + 1);
                            if seq != expect {
                                run.add(
                                    Issue::error(match prev_seq {
                                        Some(p) => format!("commit {seq} follows commit {p}: open refuses the database"),
                                        None => format!("commit {seq} is the first commit, expected {expect}"),
                                    })
                                    .file(&file)
                                    .offset(at)
                                    .seq(seq),
                                );
                            }
                            if ts < prev_ts {
                                run.add(
                                    Issue::warning(format!(
                                        "commit {seq} is timestamped before the commit it follows"
                                    ))
                                    .file(&file)
                                    .offset(at)
                                    .seq(seq),
                                );
                            }
                            prev_seq = Some(seq);
                            prev_ts = prev_ts.max(ts);
                            commits.push((seq, ts, kind.code()));
                            if !txn_control.is_empty() {
                                match crate::control::Frame::from_chunks(&txn_control) {
                                    Ok(frame) => control
                                        .push(crate::control::WalFrame { commit: seq, frame }),
                                    Err(e) => run.add(
                                        Issue::error(format!("commit {seq}: {e}"))
                                            .file(&file)
                                            .offset(at)
                                            .seq(seq),
                                    ),
                                }
                            }
                        }
                        // a record without metadata ended the scan above
                        None => {}
                    }
                    good = (i + 1) * WAL_REC;
                    txn_start = i + 1;
                    txn_control.clear();
                }
                op => {
                    if !torn_at(i, prev_seq) {
                        run.add(
                            Issue::error(format!(
                                "record {i} has unknown type {op}, and a later commit record shows its transaction was durable: open refuses the database"
                            ))
                            .file(&file)
                            .offset(at)
                            .row(i as u64),
                        );
                        continue;
                    }
                    let what = if zero(rec) {
                        "is zeros, so its transaction did not reach the disk whole".to_string()
                    } else {
                        format!(
                            "has unknown type {op}, and no later commit shows its transaction was durable"
                        )
                    };
                    run.add(
                        Issue::warning(format!(
                            "record {i} {what}: the tail from offset {good} is truncated on open"
                        ))
                        .file(&file)
                        .offset(at)
                        .row(i as u64),
                    );
                    torn = true;
                    break;
                }
            }
        }
        // Records after the last commit are truncated on open, whatever ids they name. The
        // terms they name may not have reached delta.vocab, and a record that a power loss
        // tore at a block boundary holds zeros where its ids were. Their other problems are
        // warnings, since open drops the records whole.
        if !torn {
            for mut issue in txn_issues {
                if !issue.message.contains("beyond the delta vocabulary") {
                    issue.status = Status::Warning;
                    issue
                        .message
                        .push_str(", in the incomplete transaction that open truncates");
                    run.add(issue);
                }
            }
        }
        if !torn && good < recs.len() * WAL_REC {
            run.add(
                Issue::warning(format!(
                    "{} records after the last commit form an incomplete transaction: truncated on open",
                    recs.len() - good / WAL_REC
                ))
                .file(&file)
                .offset(good as u64),
            );
        }
        let partial = buf.len() % WAL_REC;
        if partial != 0 {
            run.add(
                Issue::warning(format!(
                    "{partial} bytes of a torn record at the end: truncated on open"
                ))
                .file(&file)
                .offset((buf.len() - partial) as u64),
            );
        }
        let head = prev_seq.unwrap_or(0);
        let mut summary = format!("{} records, {} commits", recs.len(), commits.len());
        if let (Some(f), Some(l)) = (commits.first(), commits.last()) {
            summary.push_str(&format!(" ({}..{})", f.0, l.0));
        }
        summary.push_str(&format!("; head {head}; version {version}"));
        if preallocated > 0 {
            summary.push_str(&format!("; {preallocated} bytes preallocated"));
        }
        if self.full || data_recs > 0 {
            summary.push_str(&format!("; {ids_checked} ids checked"));
        }
        self.wal = Some(WalInfo {
            head,
            commits,
            control,
            version,
        });
        self.checks.push(run.done(summary));
    }

    // ----------------------------------------------------------------- catalog ------

    fn catalog(&mut self, bytes: std::io::Result<Vec<u8>>) {
        let mut run = Run::new("catalog");
        let file = "commits.bin";
        let base = self.base;
        let head = self
            .wal
            .as_ref()
            .map_or(base.map_or(0, |b| b.seq), |w| w.head);
        let lost = |s: u64| {
            if s > 0 {
                format!("; the history before commit {s} cannot be recovered")
            } else {
                String::new()
            }
        };
        let bytes = match bytes {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let from = base.map_or(0, |b| b.seq);
                run.add(
                    Issue::warning(format!("missing: rebuilt on open{}", lost(from))).file(file),
                );
                self.checks.push(run.done("missing"));
                return;
            }
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(file));
                self.checks.push(run.done("unreadable"));
                return;
            }
        };
        let Some((id, first)) = commit::decode_header(&bytes) else {
            let from = base.map_or(0, |b| b.seq);
            let msg = format!(
                "the header is damaged: open replaces the catalog{}",
                lost(from)
            );
            run.add(if from > 0 {
                Issue::error(msg).file(file).offset(0)
            } else {
                Issue::warning(msg).file(file).offset(0)
            });
            self.checks.push(run.done("unreadable header"));
            return;
        };
        if let Some(ds) = self.dataset_id
            && id != ds
        {
            run.add(
                Issue::error(format!(
                    "belongs to dataset {id}, not {ds}: open refuses the database"
                ))
                .file(file),
            );
        }
        let rec = commit::REC;
        let body = &bytes[rec..];
        let recs = body.as_chunks::<{ commit::REC }>().0;
        let base_seq = base.map_or(0, |b| b.seq);
        // the records open reads: the valid, consecutive prefix
        let mut valid: Vec<CommitInfo> = Vec::new();
        let mut intact = true;
        for (i, r) in recs.iter().enumerate() {
            let expect = first + i as u64;
            let at = ((i + 1) * rec) as u64;
            let problem = match commit::decode_record(r) {
                None => Some(format!("record for commit {expect} fails its checksum")),
                Some(c) if c.seq != expect => Some(format!(
                    "record {i} holds commit {}, expected {expect}: the sequence has a gap",
                    c.seq
                )),
                Some(c) => {
                    if intact {
                        valid.push(c);
                    }
                    None
                }
            };
            if let Some(p) = problem {
                // records the WAL or commit.json still hold are rebuilt; older ones are lost
                let issue = if expect < base_seq {
                    Issue::error(format!(
                        "{p}: open discards the catalog up to commit {base_seq}, losing that history"
                    ))
                } else {
                    Issue::warning(format!("{p}: rebuilt from the WAL on open"))
                };
                run.add(issue.file(file).offset(at).row(i as u64).seq(expect));
                intact = false;
            }
        }
        let partial = body.len() % rec;
        if partial != 0 {
            run.add(
                Issue::warning(format!(
                    "{partial} bytes of a torn record at the end: rewritten on open"
                ))
                .file(file)
                .offset((bytes.len() - partial) as u64),
            );
        }
        if let Some(last) = valid.last() {
            if last.seq > head {
                run.add(
                    Issue::error(format!(
                        "lists commits up to {} but the data ends at commit {head}: acknowledged commits are missing from the WAL",
                        last.seq
                    ))
                    .file(file)
                    .seq(last.seq),
                );
            } else if last.seq < head && intact {
                run.add(
                    Issue::warning(format!(
                        "lags the WAL by {} commit{} (up to {}): rebuilt on open",
                        head - last.seq,
                        if head - last.seq == 1 { "" } else { "s" },
                        last.seq
                    ))
                    .file(file)
                    .seq(last.seq),
                );
            }
        } else if intact {
            run.add(Issue::warning("holds no records: rebuilt on open").file(file));
        }
        if first > base_seq && base.is_some() {
            run.add(
                Issue::warning(format!(
                    "starts at commit {first}, after the generation's base commit {base_seq}: rebuilt on open"
                ))
                .file(file),
            );
        }
        // agreement with commit.json and the WAL where both hold a commit
        let get = |s: u64| {
            s.checked_sub(first)
                .and_then(|i| valid.get(i as usize))
                .copied()
        };
        if let Some(b) = base
            && let Some(c) = get(b.seq)
            && (c.timestamp_ms != b.timestamp_ms || c.kind != b.kind)
        {
            run.add(
                Issue::warning(format!(
                    "the record of commit {} disagrees with {}/commit.json",
                    b.seq,
                    self.current.as_deref().unwrap_or("?")
                ))
                .file(file)
                .seq(b.seq),
            );
        }
        if let Some(w) = &self.wal {
            for &(seq, ts, kind) in &w.commits {
                if kind == 255 {
                    continue; // reconstructed or damaged: nothing to compare
                }
                if let Some(c) = get(seq)
                    && (c.timestamp_ms != ts || c.kind.code() != kind)
                {
                    run.add(
                        Issue::warning(format!(
                            "the record of commit {seq} disagrees with the WAL"
                        ))
                        .file(file)
                        .seq(seq),
                    );
                }
            }
        }
        let summary = match (valid.first(), valid.last()) {
            (Some(f), Some(l)) => format!("{} records, commits {}..{}", valid.len(), f.seq, l.seq),
            _ => "no records".to_string(),
        };
        self.checks.push(run.done(summary));
    }

    // ------------------------------------------------------------- spatial index ------

    fn geo(&mut self, p: crate::geo::GeoProbe) {
        if !p.configured {
            return;
        }
        let mut run = Run::new("geo");
        if let Some(e) = p.config_error {
            run.add(Issue::error(format!("{e}: the spatial index does not open")).file("geo.json"));
            self.checks.push(run.done("invalid configuration"));
            return;
        }
        if p.unsupported {
            self.checks.push(
                run.done("configured, but this build has no GeoSPARQL support: index not checked"),
            );
            return;
        }
        for (f, problem) in &p.damaged {
            run.add(Issue::warning(format!("{problem}: rebuilt on open")).file(f.clone()));
        }
        let preds = p.config.as_ref().map_or(0, |c| c.predicates.len());
        let files = match (p.files.len(), p.damaged.is_empty()) {
            (0, true) => "no index files yet: built when opened".to_string(),
            (n, _) => format!(
                "{n} index files ({} bytes) {}",
                p.file_bytes,
                if self.full {
                    "with their checksums"
                } else {
                    "(headers and index sections)"
                }
            ),
        };
        self.checks
            .push(run.done(format!("configured for {preds} predicates; {files}")));
    }

    // ----------------------------------------------------------- vector indexes ------

    /// `vector.json` and the current generation's index files (`gen_dir/vectors/`).
    fn vector(&mut self, root: &Path, gen_dir: &Path) {
        let t0 = Instant::now();
        let file = crate::vector::config::CONFIG_FILE;
        let cfg = match std::fs::read(root.join(file)) {
            Ok(b) => serde_json::from_slice::<crate::vector::VectorConfigFile>(&b)
                .map_err(|e| e.to_string())
                .and_then(|f| f.validate().map(|()| f).map_err(|e| e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !gen_dir.join(crate::vector::persist::DIR).exists() {
                    return;
                }
                Ok(Default::default())
            }
            Err(e) => Err(e.to_string()),
        };
        let mut run = Run::new("vector");
        let cfg = match cfg {
            Ok(c) => c,
            Err(e) => {
                run.add(Issue::error(format!("{e}: the vector indexes do not open")).file(file));
                self.checks.push(run.done("invalid configuration"));
                return;
            }
        };
        let bad = crate::vector::check_files(gen_dir, self.full);
        for (f, problem) in &bad {
            run.add(
                Issue::warning(format!("{problem}: built again on open"))
                    .file(format!("{}/{f}", crate::vector::persist::DIR)),
            );
        }
        for (f, problem) in crate::vector::projection_file::check_files(gen_dir, self.full) {
            run.add(
                Issue::warning(format!("{problem}: the projection is computed again"))
                    .file(format!("{}/{f}", crate::vector::persist::DIR)),
            );
        }
        let mut done = run.done(format!(
            "{} indexes configured; {} {}",
            cfg.indexes.len(),
            if bad.is_empty() {
                "index files open"
            } else {
                "some index files are damaged"
            },
            if self.full {
                "with their checksums"
            } else {
                "(headers, ids and graph metadata)"
            }
        ));
        done.millis = t0.elapsed().as_secs_f64() * 1000.0;
        self.checks.push(done);
    }

    // --------------------------------------------------------------- full-text ------

    fn text(&mut self, p: crate::text::TextProbe) {
        if !p.configured {
            return;
        }
        let mut run = Run::new("text");
        if let Some(e) = p.pending_error {
            run.add(Issue::error(format!("{e}: open fails")).file("text.pending.json"));
            self.checks
                .push(run.done("unreadable pending configuration"));
            return;
        }
        if p.pending {
            let message = if p.pending_installed {
                "the index matches the pending full-text configuration, which is promoted on open"
            } else {
                "an online full-text configuration is pending"
            };
            run.add(Issue::warning(message).file("text.pending.json"));
        }
        if let Some(e) = p.config_error {
            run.add(Issue::error(format!("{e}: open fails")).file("text.json"));
            self.checks.push(run.done("unreadable configuration"));
            return;
        }
        if p.unsupported {
            self.checks.push(
                run.done("configured, but this build has no full-text support: index not checked"),
            );
            return;
        }
        if !p.index_dir {
            run.add(Issue::warning("the index is missing: rebuilt on open").file("text"));
            self.checks.push(run.done("no index"));
            return;
        }
        if p.changed {
            run.add(
                Issue::warning("the index changed during inspection: run check again")
                    .file("text/meta.json"),
            );
            self.checks.push(run.done("index changed during check"));
            return;
        }
        if let Some(e) = p.open_error {
            run.add(
                Issue::warning(format!("the index does not open ({e}): rebuilt on open"))
                    .file("text"),
            );
            self.checks.push(run.done("unreadable index"));
            return;
        }
        if p.dirty {
            run.add(
                Issue::warning("the index may hold unsynced writes: verified on open")
                    .file("text.dirty"),
            );
        }
        for (f, problem) in &p.damaged {
            let msg = format!("segment file {problem}");
            run.add(
                if p.dirty {
                    Issue::warning(format!("{msg}: rebuilt on open"))
                } else {
                    Issue::error(format!(
                        "{msg}: rebuild the index (`sparkles text-index --loc DB --rebuild`)"
                    ))
                }
                .file(format!("text/{f}")),
            );
        }
        let head = self.wal.as_ref().map(|w| w.head);
        let mut at = String::new();
        match (&p.payload, p.payload_error) {
            (_, Some(e)) => run.add(
                Issue::warning(format!("unreadable commit payload ({e}): rebuilt on open"))
                    .file("text/meta.json"),
            ),
            (Some(pl), None) if !pl.format_ok => run.add(
                Issue::warning("written by another index format: rebuilt on open")
                    .file("text/meta.json"),
            ),
            (Some(pl), None) if !pl.config_matches => run.add(
                Issue::warning("built for another text.json configuration: rebuilt on open")
                    .file("text/meta.json"),
            ),
            (Some(pl), None) => {
                at = format!(" at commit {}", pl.seq);
                if let (Some(head), Some(w)) = (head, &self.wal) {
                    let first_wal = w.commits.first().map(|c| c.0);
                    if pl.seq > head {
                        run.add(
                            Issue::warning(format!(
                                "the index is at commit {}, ahead of the data (commit {head}): rebuilt on open",
                                pl.seq
                            ))
                            .file("text/meta.json")
                            .seq(pl.seq),
                        );
                    } else if pl.seq < head {
                        let covered = first_wal.is_some_and(|f| f <= pl.seq + 1);
                        let msg = if covered {
                            format!(
                                "the index is at commit {}, behind the data (commit {head}): caught up from the WAL on open",
                                pl.seq
                            )
                        } else {
                            format!(
                                "the index is at commit {}, older than the WAL (commit {head}): rebuilt on open",
                                pl.seq
                            )
                        };
                        run.add(Issue::warning(msg).file("text/meta.json").seq(pl.seq));
                    }
                }
            }
            (None, None) => {}
        }
        let verified = if self.full { "verified" } else { "present" };
        self.checks.push(run.done(format!(
            "{} documents in {} segments{at}; {} files {verified}",
            p.docs, p.segments, p.files
        )));
    }

    // --------------------------------------------------------------- reasoning ------

    /// The branch table (`branches.json`): every listed or retired branch has its
    /// directory, which
    /// names this dataset, distinct ordinals below the next one, and a linked
    /// generation whose upstream files hold what its link names; merge records with
    /// valid checksums.
    fn branches(&mut self) {
        let mut run = Run::new("branches");
        let file = crate::store::BRANCHES_FILE;
        let t = match crate::store::read_branch_table(self.root) {
            Ok(None) => {
                self.checks.push(run.done("no branches"));
                return;
            }
            Ok(Some(t)) => t,
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(file));
                self.checks.push(run.done("unreadable"));
                return;
            }
        };
        if let (Some(ds), Some(id)) = (self.dataset_id, t["datasetId"].as_str())
            && ds.to_string() != id
        {
            run.add(Issue::error(format!("belongs to dataset {id}, not {ds}")).file(file));
        }
        let next = t["nextOrdinal"].as_u64().unwrap_or(1);
        let mut ordinals = std::collections::BTreeSet::new();
        let mut entries = t["branches"].as_array().cloned().unwrap_or_default();
        let n = entries.len();
        // retired branches keep their directories for the branches created from them
        let retired = t["retired"].as_array().cloned().unwrap_or_default();
        entries.extend(retired.iter().cloned());
        let mut linked = 0usize;
        for e in &entries {
            let name = e["name"].as_str().unwrap_or("?");
            let id = e["id"].as_str().unwrap_or("");
            let o = e["ordinal"].as_u64().unwrap_or(0);
            if o == 0 || o >= next || !ordinals.insert(o) {
                run.add(
                    Issue::error(format!(
                        "branch {name} has ordinal {o}: ordinals are distinct, from 1 to below {next}"
                    ))
                    .file(file),
                );
            }
            let dir = self.root.join(crate::store::BRANCHES_DIR).join(id);
            let bf = dir.join("branch.json");
            match std::fs::read(&bf)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            {
                Some(b) if b["id"] == e["id"] => {}
                Some(_) => run.add(
                    Issue::error(format!("branch {name}: branch.json names another branch"))
                        .file(file),
                ),
                None => {
                    run.add(
                        Issue::error(format!(
                            "branch {name}: its directory is missing or unreadable"
                        ))
                        .file(file),
                    );
                    continue;
                }
            }
            if self.branch_generation(&dir, name, &mut run, |first, pass| {
                self.branch_link(first, name, pass)
            }) {
                linked += 1;
            }
            for (m, what) in [
                (self.root.join("merges.bin"), "main"),
                (dir.join("merges.bin"), name),
            ] {
                if let Ok(b) = std::fs::read(&m)
                    && b.len() % 48 != 0
                {
                    run.add(Issue::warning(format!(
                        "{what}: merges.bin ends in a partial record (the next open cuts it)"
                    )));
                }
            }
        }
        let summary = format!(
            "{n} branch{} besides main, {linked} linked{}; ordinals below {next}",
            if n == 1 { "" } else { "es" },
            match retired.len() {
                0 => String::new(),
                r => format!(", {r} retired"),
            }
        );
        self.checks.push(run.done(summary));
    }

    /// Branch compaction can switch its own CURRENT without changing main's.
    /// Keep each attempt's counts and issues private until its pointer is stable.
    fn branch_generation(
        &self,
        dir: &Path,
        name: &str,
        run: &mut Run,
        mut inspect: impl FnMut(&Path, &mut Run) -> bool,
    ) -> bool {
        let current = dir.join("CURRENT");
        let file = current.strip_prefix(self.root).unwrap().to_string_lossy();
        for attempt in 0..3 {
            let before = match std::fs::read_to_string(&current) {
                Ok(value) => value,
                Err(e) => {
                    run.add(Issue::error(format!("branch {name}: CURRENT: {e}")).file(file));
                    return false;
                }
            };
            let generation = before.trim();
            let first = dir.join(generation);
            let mut pass = Run::new("branches");
            let linked = if is_gen_name(generation) && first.is_dir() {
                inspect(&first, &mut pass)
            } else {
                pass.add(Issue::error(format!(
                    "branch {name}: CURRENT names an invalid or missing generation {generation:?}"
                )).file(&*file));
                false
            };
            if std::fs::read_to_string(&current)
                .as_deref()
                .map(str::trim)
                .ok()
                != Some(generation)
            {
                if attempt < 2 {
                    continue;
                }
                pass.add(Issue::warning(format!(
                    "branch {name}: CURRENT changed during the check (from {generation}); check again"
                )).file(&*file));
            }
            run.status = run.status.max(pass.status);
            run.errors += pass.errors;
            run.warnings += pass.warnings;
            run.issues
                .extend(pass.issues.into_iter().take(MAX_ISSUES - run.issues.len()));
            return linked;
        }
        unreachable!()
    }

    fn branch_link(&self, first: &Path, name: &str, run: &mut Run) -> bool {
        let file = crate::store::BRANCHES_FILE;
        let link = match crate::store::read_link_file(first) {
            Ok(link) => link,
            Err(e) => {
                run.add(
                    Issue::error(format!("branch {name}: {e}")).file(
                        first
                            .join("link.json")
                            .strip_prefix(self.root)
                            .unwrap()
                            .to_string_lossy(),
                    ),
                );
                None
            }
        };
        let Some(link) = link else {
            return false;
        };
        for seg in link {
            let sdir = self.root.join(&seg.0);
            let wal = std::fs::metadata(sdir.join("wal.log"))
                .map(|m| m.len())
                .unwrap_or(0);
            if wal < seg.1 {
                run.add(
                    Issue::error(format!(
                        "branch {name}: its link reads {} bytes of {}/wal.log, which has {wal}",
                        seg.1, seg.0
                    ))
                    .file(file),
                );
            }
            let terms = std::fs::read(sdir.join("delta.vocab"))
                .ok()
                .and_then(|b| Some(parse_delta(&b).ok()?.keys.len() as u64))
                .unwrap_or(0);
            if !seg.0.contains("branches/") && terms < seg.2 {
                run.add(
                    Issue::error(format!(
                        "branch {name}: its link names {} delta terms of {}, which has {terms}",
                        seg.2, seg.0
                    ))
                    .file(file),
                );
            }
        }
        true
    }

    fn reasoning(&mut self) {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        #[allow(dead_code)]
        struct Reasoning {
            profile: String,
            inferred: u64,
            at: String,
            #[serde(default)]
            commit: Option<u64>,
            #[serde(default)]
            dataset_id: Option<String>,
        }
        let mut run = Run::new("reasoning");
        let file = "reasoning.json";
        let b = match std::fs::read(self.root.join(file)) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.checks.push(run.done("no materialized inferences"));
                return;
            }
            Err(e) => {
                run.add(Issue::error(e.to_string()).file(file));
                self.checks.push(run.done("unreadable"));
                return;
            }
        };
        let r: Reasoning = match serde_json::from_slice(&b) {
            Ok(r) => r,
            Err(e) => {
                run.add(
                    Issue::error(format!(
                        "does not parse ({e}): the reasoning status is lost"
                    ))
                    .file(file),
                );
                self.checks.push(run.done("unreadable"));
                return;
            }
        };
        if let (Some(d), Some(ds)) = (&r.dataset_id, self.dataset_id)
            && *d != ds.to_string()
        {
            run.add(Issue::warning(format!("recorded for dataset {d}, not {ds}")).file(file));
        }
        let head = self
            .wal
            .as_ref()
            .map(|w| w.head)
            .or(self.base.map(|b| b.seq));
        if let (Some(c), Some(h)) = (r.commit, head)
            && c > h
        {
            run.add(
                Issue::warning(format!(
                    "names commit {c}, which does not exist (the head is {h})"
                ))
                .file(file)
                .seq(c),
            );
        }
        let at = r
            .commit
            .map_or(String::new(), |c| format!(" at commit {c}"));
        self.checks
            .push(run.done(format!("{}: {} inferred{at}", r.profile, r.inferred)));
    }
}

/// The result of checking one permutation.
struct PermScan {
    perm: Perm,
    check: Check,
    /// total rows per the block metadata
    rows: Option<u64>,
    /// hash of its quads (full mode, when every block decoded)
    hash: Option<(u64, u64)>,
    ids_checked: u64,
    id_issues: Vec<Issue>,
}

/// One decoded block.
struct BlockScan {
    issues: Vec<Issue>,
    id_issues: Vec<Issue>,
    /// decoded first and last keys (`None`: a column did not decode)
    ends: Option<(Key, Key)>,
    hash: (u64, u64),
}

#[test]
fn format6_offline_scan_checks_both_codec_mismatches_and_format5_versions() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut writer = crate::index::PermWriter::create(dir, Perm::Spo).unwrap();
    writer.push([1, 2, 3, 4]).unwrap();
    writer.finish(dir, Perm::Spo).unwrap();
    let seg = dir.join("spo.seg");
    let dat = dir.join("spo.dat");
    let mut header = std::fs::read(&seg).unwrap();
    let scan = |range| {
        scan_perm(dir, "gen", Perm::Spo, Some(1), None, true, range)
            .check
            .issues
    };
    let check_message = |issues: Vec<Issue>, expected: &str| {
        assert!(
            issues.iter().any(|i| i.message.contains(expected)),
            "{issues:?}"
        );
    };
    for version in [b"BP02", b"BP01"] {
        header[12..16].copy_from_slice(version);
        std::fs::write(&seg, &header).unwrap();
        check_message(scan(None), "unsupported segment codec version");
        assert!(crate::index::PermIndex::open(dir, Perm::Spo).is_err());
    }
    let range = Some(("spo", 40, dat.as_path()));
    check_message(scan(range), "mismatched segment frame version");
    header[12..16].fill(0);
    std::fs::write(&seg, header).unwrap();
    let mut bytes = std::fs::read(&dat).unwrap();
    bytes[..4].copy_from_slice(b"BP1\xff");
    std::fs::write(&dat, bytes).unwrap();
    check_message(scan(range), "mismatched segment frame version");
    check_message(scan(None), "mismatched segment frame version");
    assert!(
        crate::index::PermIndex::open(dir, Perm::Spo)
            .unwrap()
            .decode_block(0)
            .is_err()
    );
}

#[test]
fn a_block_offset_near_the_integer_limit_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut writer = crate::index::PermWriter::create(dir, Perm::Spo).unwrap();
    writer.push([1, 2, 3, 4]).unwrap();
    writer.finish(dir, Perm::Spo).unwrap();
    let path = dir.join("spo.meta");
    let meta = std::fs::read(&path).unwrap();
    for offset in [u64::MAX, u64::MAX - 1, 1 << 63] {
        let mut changed = meta.clone();
        changed[64..72].copy_from_slice(&offset.to_le_bytes());
        std::fs::write(&path, changed).unwrap();
        for full in [false, true] {
            let scan = scan_perm(dir, "gen", Perm::Spo, Some(1), None, full, None);
            let issues = &scan.check.issues;
            for expected in [
                format!("starts at byte {offset}, expected 0"),
                "truncated from block 0".into(),
            ] {
                assert!(
                    issues.iter().any(|i| i.message.contains(&expected)),
                    "{issues:?}"
                );
            }
            assert!(scan.hash.is_none());
        }
    }
}

#[test]
fn a_first_key_length_near_the_integer_limit_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // one block at byte 0 that holds one term
    let off: Vec<u8> = [0u64, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
    std::fs::write(dir.join("vocab.off"), off).unwrap();
    for len in [u64::MAX, u64::MAX - 1, 1 << 63] {
        let mut data = vec![0];
        crate::vocab::write_varint(&mut data, len);
        data.extend_from_slice(b"key");
        std::fs::write(dir.join("vocab.dat"), data).unwrap();
        for (full, expected) in [
            (false, "the first key of block 0 is not a valid entry"),
            (true, "term 0 is not a valid front-coded entry"),
        ] {
            let scan = Checker::scan_vocabulary(dir, "gen", "vocab", Some(1), false, full);
            let issues = &scan.run.issues;
            assert!(
                issues.iter().any(|i| i.message.contains(expected)),
                "{issues:?}"
            );
        }
    }
}

fn scan_perm(
    dir: &Path,
    gen_name: &str,
    perm: Perm,
    quads: Option<u64>,
    labels: Option<&crate::vocab::VocabIds>,
    full: bool,
    range: Option<(&str, u8, &Path)>,
) -> PermScan {
    let local = dir.join(format!("{}.dat", perm.name()));
    let (name, shift, path) = range.unwrap_or((perm.name(), 0, &local));
    let mut run = Run::new(format!("perm.{name}"));
    let meta_file = format!("{gen_name}/{name}.meta");
    let dat_file = format!("{gen_name}/{name}.dat");
    let seg_file = format!("{gen_name}/{name}.seg");
    let fail = |run: Run, summary: &str| PermScan {
        perm,
        check: run.done(summary),
        rows: None,
        hash: None,
        ids_checked: 0,
        id_issues: Vec::new(),
    };
    let meta = match std::fs::read(dir.join(format!("{name}.meta"))) {
        Ok(m) => m,
        Err(e) => {
            run.add(Issue::error(e.to_string()).file(&meta_file));
            return fail(run, "unreadable");
        }
    };
    let data = match map(path) {
        Ok(d) => d,
        Err(e) => {
            run.add(Issue::error(e.to_string()).file(&dat_file));
            return fail(run, "unreadable");
        }
    };
    let data: &[u8] = data.as_deref().unwrap_or(&[]);
    if meta.len() % META_BYTES != 0 {
        run.add(
            Issue::error(format!(
                "{} bytes, not a whole number of {META_BYTES}-byte block records: open fails",
                meta.len()
            ))
            .file(&meta_file),
        );
    }
    let blocks: Vec<BlockMeta> = meta
        .as_chunks::<META_BYTES>()
        .0
        .iter()
        .map(|c| BlockMeta::read(c))
        .collect();
    // block metadata: contiguous, sorted, within the file
    let (mut rows, mut end) = (0u64, 0u64);
    let mut in_file = vec![true; blocks.len()];
    for (b, m) in blocks.iter().enumerate() {
        let rec = (b * META_BYTES) as u64;
        if m.rows == 0 || m.rows as usize > BLOCK_ROWS {
            run.add(
                Issue::error(format!("{} rows (1 to {BLOCK_ROWS} expected)", m.rows))
                    .file(&meta_file)
                    .block(b)
                    .offset(rec),
            );
        }
        if m.row_start != rows {
            run.add(
                Issue::error(format!("starts at row {}, expected {rows}", m.row_start))
                    .file(&meta_file)
                    .block(b)
                    .offset(rec),
            );
        }
        if m.offset != end {
            run.add(
                Issue::error(format!("starts at byte {}, expected {end}", m.offset))
                    .file(&meta_file)
                    .block(b)
                    .offset(rec),
            );
        }
        if m.first > m.last {
            run.add(
                Issue::error(format!(
                    "first key {:?} is after its last key {:?}",
                    m.first, m.last
                ))
                .file(&meta_file)
                .block(b)
                .offset(rec),
            );
        }
        if b > 0 && blocks[b - 1].last >= m.first {
            run.add(
                Issue::error(format!(
                    "first key {:?} does not follow the last key {:?} of block {}",
                    m.first,
                    blocks[b - 1].last,
                    b - 1
                ))
                .file(&meta_file)
                .block(b)
                .offset(rec),
            );
        }
        let len: u64 = m.col_len.iter().map(|&l| l as u64).sum();
        // an end past `u64::MAX` is outside the file as well
        in_file[b] = m
            .offset
            .checked_add(len)
            .is_some_and(|e| e <= data.len() as u64);
        rows += m.rows as u64;
        end = m.offset.max(end).saturating_add(len);
    }
    if let Some(b) = in_file.iter().position(|ok| !ok) {
        run.add(
            Issue::error(format!(
                "{} bytes, but its blocks need {end}: truncated from block {b} on ({} blocks cannot be read)",
                data.len(),
                in_file.iter().filter(|ok| !**ok).count()
            ))
            .file(&dat_file)
            .block(b)
            .offset(data.len() as u64),
        );
    } else if end < data.len() as u64 {
        run.add(
            Issue::error(format!(
                "{} bytes after the last block (the blocks end at byte {end})",
                data.len() as u64 - end
            ))
            .file(&dat_file)
            .offset(end),
        );
    }
    // the segment directory: its header, and one entry per segment of every block
    let seg_bytes = match std::fs::read(dir.join(format!("{name}.seg"))) {
        Ok(b) => Some(b),
        Err(e) => {
            run.add(Issue::error(format!("{e}: a segmented index needs it")).file(&seg_file));
            None
        }
    };
    // Segment size, each block's first entry, and the header's codec.
    let mut directory = None;
    if let Some(bytes) = &seg_bytes {
        match parse_segment_header(bytes, range.is_some()) {
            Err(e) => run.add(Issue::error(e.to_string()).file(&seg_file)),
            Ok((n, packed)) => {
                let mut start = Vec::with_capacity(blocks.len() + 1);
                let mut total = 0usize;
                for m in &blocks {
                    start.push(total);
                    total += (m.rows as usize).div_ceil(n);
                }
                start.push(total);
                let want = 16 + total * SEG_ENTRY;
                if bytes.len() != want {
                    run.add(
                        Issue::error(format!(
                            "{} bytes, {want} expected for {total} segments: open fails",
                            bytes.len()
                        ))
                        .file(&seg_file),
                    );
                } else {
                    directory = Some((n, start, packed));
                }
            }
        }
    }
    if let Some(q) = quads
        && q != rows
    {
        run.add(
            Issue::error(format!("{rows} rows, but meta.json counts {q} quads")).file(&meta_file),
        );
    }
    if !full {
        let summary = format!("{} blocks, {rows} rows (metadata)", blocks.len());
        return PermScan {
            perm,
            check: run.done(summary),
            rows: Some(rows),
            hash: None,
            ids_checked: 0,
            id_issues: Vec::new(),
        };
    }
    // decode every block
    let scans: Vec<Option<BlockScan>> = blocks
        .par_iter()
        .enumerate()
        .map(|(b, m)| {
            in_file[b].then(|| {
                // the block's directory entries, or none when the directory is unreadable
                let segs = match (&directory, &seg_bytes) {
                    (Some((n, start, packed)), Some(bytes)) => Some((
                        *n,
                        &bytes[16 + start[b] * SEG_ENTRY..16 + start[b + 1] * SEG_ENTRY],
                        *packed,
                    )),
                    _ => None,
                };
                if segs.is_none() {
                    return BlockScan {
                        issues: Vec::new(),
                        id_issues: Vec::new(),
                        ends: None,
                        hash: (0, 0),
                    };
                }
                scan_block(data, perm, b, m, labels, &dat_file, segs, shift)
            })
        })
        .collect();
    let mut hash = Some((0u64, 0u64));
    let mut id_issues = Vec::new();
    let mut prev: Option<(usize, Key)> = None;
    for (b, s) in scans.into_iter().enumerate() {
        let Some(s) = s else {
            hash = None;
            continue;
        };
        run.extend(s.issues);
        id_issues.extend(s.id_issues);
        match s.ends {
            None => hash = None,
            Some((first, last)) => {
                if let Some((pb, pl)) = prev
                    && pb + 1 == b
                    && pl >= first
                {
                    run.add(
                        Issue::error(format!(
                            "block {b} starts with {first:?}, not after the last key {pl:?} of block {pb}"
                        ))
                        .file(&dat_file)
                        .block(b)
                        .offset(blocks[b].offset),
                    );
                }
                prev = Some((b, last));
                if let Some(h) = hash.as_mut() {
                    h.0 = h.0.wrapping_add(s.hash.0);
                    h.1 = h.1.wrapping_add(s.hash.1);
                }
            }
        }
    }
    let summary = format!("{} blocks, {rows} rows decoded and checked", blocks.len());
    PermScan {
        perm,
        check: run.done(summary),
        rows: Some(rows),
        hash,
        ids_checked: rows * 4,
        id_issues,
    }
}

/// Decode a format 3 column of `rows` values from its frames, whose lengths in column
/// `c` the block's directory `entries` give.
fn decode_segmented(
    bytes: &[u8],
    rows: usize,
    seg_rows: usize,
    entries: &[u8],
    c: usize,
    shift: u8,
    packed: bool,
) -> crate::error::Result<crate::index::Col> {
    let bad = |m: String| crate::error::Error::Corrupt(m);
    let mut col = vec![0u64; rows];
    let mut at = 0usize;
    for (out, e) in col.chunks_mut(seg_rows).zip(entries.chunks(SEG_ENTRY)) {
        let len = u32::from_le_bytes(e[32 + c * 4..36 + c * 4].try_into().unwrap()) as usize;
        let frame = bytes
            .get(at..at + len)
            .ok_or_else(|| bad("its frames end past the column".into()))?;
        check_frame_codec(packed, frame)?;
        decode_frame_into(frame, out)?;
        crate::index::ranges::restore(out, shift);
        at += len;
    }
    if at != bytes.len() {
        return Err(bad(format!(
            "its frames cover {at} of its {} bytes",
            bytes.len()
        )));
    }
    Ok(crate::index::Col::from(col))
}

#[allow(clippy::too_many_arguments)]
fn scan_block(
    data: &[u8],
    perm: Perm,
    b: usize,
    m: &BlockMeta,
    labels: Option<&crate::vocab::VocabIds>,
    file: &str,
    segs: Option<(usize, &[u8], bool)>,
    shift: u8,
) -> BlockScan {
    let mut out = BlockScan {
        issues: Vec::new(),
        id_issues: Vec::new(),
        ends: None,
        hash: (0, 0),
    };
    let n = m.rows as usize;
    let mut cols: Vec<crate::index::Col> = Vec::with_capacity(4);
    let mut off = m.offset as usize;
    for c in 0..4 {
        let len = m.col_len[c] as usize;
        let decoded = match segs {
            None => decode_column(&data[off..off + len], n),
            Some((seg_rows, entries, packed)) => decode_segmented(
                &data[off..off + len],
                n,
                seg_rows,
                entries,
                c,
                shift,
                packed,
            ),
        };
        match decoded {
            Ok(v) => cols.push(v),
            Err(e) => out.issues.push(
                Issue::error(format!("column {c} does not decode to {n} rows: {e}"))
                    .file(file)
                    .block(b)
                    .offset(off as u64),
            ),
        }
        off += len;
    }
    if cols.len() < 4 || n == 0 {
        return out;
    }
    let key = |i: usize| -> Key { [cols[0][i], cols[1][i], cols[2][i], cols[3][i]] };
    if let Some((seg_rows, entries, _)) = segs {
        // each directory entry's first key is the first row of its segment
        for (s, e) in entries.chunks(SEG_ENTRY).enumerate() {
            let first: Key = std::array::from_fn(|c| {
                u64::from_le_bytes(e[c * 8..c * 8 + 8].try_into().unwrap())
            });
            if first != key(s * seg_rows) {
                out.issues.push(
                    Issue::error(format!(
                        "segment {s} starts with {:?}, but its directory entry says {first:?}",
                        key(s * seg_rows)
                    ))
                    .file(file)
                    .block(b)
                    .offset(m.offset),
                );
                break;
            }
        }
    }
    let (first, last) = (key(0), key(n - 1));
    if first != m.first || last != m.last {
        out.issues.push(
            Issue::error(format!(
                "decoded keys {first:?}..{last:?} differ from the block metadata {:?}..{:?}",
                m.first, m.last
            ))
            .file(file)
            .block(b)
            .offset(m.offset),
        );
    }
    let (mut disorder, mut first_bad) = (0usize, None);
    let mut prev = first;
    let (mut ha, mut hb) = (0u64, 0u64);
    let mut id_bad = 0usize;
    for i in 0..n {
        let k = key(i);
        if i > 0 && k <= prev {
            disorder += 1;
            first_bad.get_or_insert((i, prev, k));
        }
        prev = k;
        let q = perm.to_quad(&k);
        let (a, h) = quad_hash(&q);
        ha = ha.wrapping_add(a);
        hb = hb.wrapping_add(h);
        for (pos, id) in q.iter().enumerate() {
            if let Some(p) = id_problem(*id, pos, labels, None) {
                id_bad += 1;
                if out.id_issues.len() < 4 {
                    out.id_issues.push(
                        Issue::error(p)
                            .file(file)
                            .block(b)
                            .row(i as u64)
                            .id(id_str(*id)),
                    );
                }
            }
        }
    }
    if id_bad > out.id_issues.len() {
        out.id_issues.push(
            Issue::error(format!(
                "{} more invalid ids in this block",
                id_bad - out.id_issues.len()
            ))
            .file(file)
            .block(b),
        );
    }
    if let Some((i, p, k)) = first_bad {
        let what = if p == k { "repeats" } else { "sorts before" };
        out.issues.push(
            Issue::error(format!(
                "key {k:?} {what} the previous key {p:?} ({disorder} row{} out of order in the block)",
                if disorder == 1 { "" } else { "s" }
            ))
            .file(file)
            .block(b)
            .row(i as u64)
            .offset(m.offset),
        );
    }
    out.ends = Some((first, last));
    out.hash = (ha, hb);
    out
}
