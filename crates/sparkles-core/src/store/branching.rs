//! The branches of a persistent dataset: the branch table (`branches.json`), branch
//! stores opened lazily, creation, deletion, protection, the holds that keep upstream
//! generations on disk, merge records and merge bases.
//!
//! The dataset's own store is the branch `main` and owns the [`BranchSet`]. Every other
//! branch is a [`Store`] rooted at `<dataset>/branches/<branch id>/`, which the set opens
//! on first use and keeps open. Branch stores refer to the set weakly, so that dropping
//! the dataset's store closes them all.
//!
//! Lock order: a store's writer lock, then the set's table lock, then a store's history
//! lock. An upstream's history lock may be taken while a branch's writer lock is held,
//! never the reverse.

mod capture;
pub(super) mod readonly;
#[cfg(all(test, unix))]
pub(in crate::store) use capture::canonical_test_table;

use super::link::{LINK_FILE, LinkFile, Segment};
use super::*;
use crate::branch::{
    self, BranchError, BranchErrorKind, BranchInfo, BranchOptions, BranchStorage, CommitRef, MAIN,
    NamedCommitRef,
};
use crate::history::{At, Hold};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap as Map, HashMap, HashSet};
use std::sync::Weak;

/// The branch table of a dataset.
pub const BRANCHES_FILE: &str = "branches.json";
/// The directory of the branch stores.
pub const BRANCHES_DIR: &str = "branches";
/// A branch store's identity file.
pub const BRANCH_FILE: &str = "branch.json";
/// A store's merge records.
pub const MERGES_FILE: &str = "merges.bin";

/// Configuration files a new branch copies from its upstream.
const COPIED_FILES: [&str; 22] = [
    "reasoning.json",
    "reasoning-imports.json",
    "rdfs.json",
    "rdfs-schema.nt",
    crate::guard::config::CONFIG_FILE,
    crate::guard::config::SHACL_SHAPES_FILE,
    crate::guard::config::SHEX_SCHEMA_SHEXC_FILE,
    crate::guard::config::SHEX_SCHEMA_SHEXJ_FILE,
    crate::guard::quality::SHACL_FILE,
    crate::guard::quality::SHEX_FILE,
    crate::guard::quality::SHACL_BACKFILL_FILE,
    crate::guard::quality::SHEX_BACKFILL_FILE,
    "text.json",
    crate::algo::catalog::FILE,
    crate::geo::CONFIG_FILE,
    crate::vector::config::CONFIG_FILE,
    compaction::COMPACTION_FILE,
    describe::DESCRIBE_FILE,
    super::aggregates::AGGREGATE_ERRORS_FILE,
    changelog::CHANGE_LOG_FILE,
    "origin.json",
    "cypher.json",
];

// ------------------------------------------------------------------ files ------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FromRef {
    pub branch_id: uuid::Uuid,
    pub seq: u64,
}

impl From<FromRef> for CommitRef {
    fn from(f: FromRef) -> CommitRef {
        CommitRef {
            branch_id: f.branch_id,
            seq: f.seq,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GenHold {
    pub branch_id: uuid::Uuid,
    pub generation: String,
}

/// Refuse a list of required gate suites that is too long, names a suite that is not an
/// absolute IRI or twice, or carries a revision or an input digest that is not a
/// `sha256:` digest.
fn check_required_suites(suites: &[RequiredSuite]) -> Result<()> {
    if suites.len() > MAX_REQUIRED_SUITES {
        return Err(branch::invalid_branch(format!(
            "at most {MAX_REQUIRED_SUITES} required gate suites"
        )));
    }
    let digest = |d: &str| {
        let hex = d.strip_prefix("sha256:").unwrap_or("");
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
    };
    let mut seen = HashSet::new();
    for r in suites {
        if NamedNode::new(r.iri.as_str()).is_err() {
            return Err(branch::invalid_branch(format!(
                "the gate suite {:?} is not an absolute IRI",
                r.iri
            )));
        }
        if !digest(&r.revision) {
            return Err(branch::invalid_branch(format!(
                "the revision of gate suite <{}> is not a sha256: digest",
                r.iri
            )));
        }
        if let Some((g, _)) = r
            .inputs
            .iter()
            .find(|(g, d)| NamedNode::new(g.as_str()).is_err() || !digest(d))
        {
            return Err(branch::invalid_branch(format!(
                "the input <{g}> of gate suite <{}> is not an IRI with a sha256: digest",
                r.iri
            )));
        }
        if !seen.insert(r.iri.as_str()) {
            return Err(branch::invalid_branch(format!(
                "the gate suite <{}> is listed twice",
                r.iri
            )));
        }
    }
    Ok(())
}

/// The most gate suites one branch requires.
pub const MAX_REQUIRED_SUITES: usize = 32;

/// A gate suite required on a protected branch's merges: the suite's IRI and the
/// SHA-256 revision of its canonical N-Triples at configuration time. A merge into the
/// branch refuses unless the suite's graph matches the pinned revision, the suite
/// passes on the merge candidate, or an authorized override is recorded.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RequiredSuite {
    pub iri: String,
    pub revision: String,
    /// The `sha256:` digest of each graph the suite reads from the state a merge
    /// starts from, such as a SHACL shapes graph, by graph IRI, pinned with the
    /// revision. A merge whose starting state holds other inputs is not judged until the
    /// suite is required again, so an ordinary merge cannot change the rules that
    /// later merges meet.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub inputs: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    pub name: String,
    pub id: uuid::Uuid,
    pub ordinal: u16,
    pub from: FromRef,
    pub created: String,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub note: Option<String>,
    /// the upstream generations the branch's link reads (empty once it rebuilt)
    #[serde(default)]
    pub holds: Vec<GenHold>,
    /// the upstream commit kept readable for merges
    #[serde(default)]
    pub base_hold: Option<FromRef>,
    /// set on a scratch branch (C17 §5.7)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<branch::Scratch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_suites: Vec<RequiredSuite>,
    /// merges into the branch need an approved change request (spec U12, item 627)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub change_requests: bool,
}

impl Entry {
    fn depends_on(&self, id: uuid::Uuid) -> bool {
        self.id != id && (self.from.branch_id == id || self.holds.iter().any(|h| h.branch_id == id))
    }
}

/// A deleted branch: kept so that the commits other branches merged from it still have
/// a known starting point.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Tombstone {
    pub name: String,
    pub id: uuid::Uuid,
    pub ordinal: u16,
    pub from: FromRef,
    /// Second parents of the deleted branch, in commit order. A surviving
    /// branch can have merged any prefix of this history.
    #[serde(default, skip_serializing_if = "<[MergeRec]>::is_empty")]
    pub merges: Arc<[MergeRec]>,
}

impl Tombstone {
    // Apply the same checks to records from the resident cache, a cold
    // member log and a previously published branch table.
    fn validate_merges(&self) -> Result<()> {
        let mut prev = self.from.seq;
        for m in self.merges.iter() {
            if m.seq <= prev || m.source.branch_id == self.id {
                return Err(Error::Corrupt(format!(
                    "{BRANCHES_FILE}: invalid deleted merge history for {}",
                    self.id
                )));
            }
            prev = m.seq;
        }
        Ok(())
    }

    fn archive(entry: &Entry, records: Vec<MergeRec>) -> Result<Self> {
        let tombstone = Self {
            name: entry.name.clone(),
            id: entry.id,
            ordinal: entry.ordinal,
            from: entry.from,
            merges: records.into(),
        };
        tombstone.validate_merges()?;
        Ok(tombstone)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MainEntry {
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_suites: Vec<RequiredSuite>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub change_requests: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TableFile {
    /// 1, 2 while the table lists retired branches, which an older build that reads
    /// format 1 would remove, 3 while a scratch branch is kept from expiry, which an
    /// older build that reads format 2 would expire, 4 while a branch requires gate
    /// suites, which an older build would not enforce, 5 while a `git/<remote>/<ref>`
    /// tracking branch exists, whose name older builds refuse, 6 while a branch takes
    /// merges only through approved change requests, which an older build would not
    /// enforce either, and 7 while any scratch branch carries a `sharedWith` handoff
    /// list (C33). Format 8 fences managed runs and 9 preserves the merge
    /// ancestry of deleted branches (see [`TableFile::stamped_format`]).
    pub format: u32,
    pub dataset_id: uuid::Uuid,
    pub next_ordinal: u32,
    /// Format 8 fences older writers after the first managed gate record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_namespace: Option<uuid::Uuid>,
    #[serde(default)]
    pub main: MainEntry,
    #[serde(default)]
    pub branches: Vec<Entry>,
    /// Deleted branches whose storage other branches still need: their starting points
    /// and log segments lie in the history of branches created from them. A retired
    /// branch has no name that requests reach, holds what it held, and goes once no
    /// branch, listed or retired, starts from it or reads its files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<Entry>,
    /// predicates whose cells never conflict in this dataset's merges (IRIs)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<Tombstone>,
}

impl TableFile {
    /// The version the table is written as: the oldest that holds what it holds, so a
    /// table without retired branches or kept scratch branches stays readable by older
    /// releases.
    pub(crate) fn stamped_format(&self) -> u32 {
        // a `git/<remote>/<ref>` tracking branch, whose name older builds do not read,
        // whether it is live, retired or deleted
        let tracking = self
            .branches
            .iter()
            .chain(&self.retired)
            .any(|e| branch::is_git_tracking_name(&e.name))
            || self
                .deleted
                .iter()
                .any(|t| branch::is_git_tracking_name(&t.name));
        let has_suites = !self.main.required_suites.is_empty()
            || self.branches.iter().any(|e| !e.required_suites.is_empty());
        let kept = self
            .branches
            .iter()
            .chain(&self.retired)
            .any(|e| e.scratch.as_ref().is_some_and(|s| s.keep));
        let has_requests =
            self.main.change_requests || self.branches.iter().any(|e| e.change_requests);
        let has_v7 = self.branches.iter().chain(&self.retired).any(|e| {
            e.scratch
                .as_ref()
                .is_some_and(branch::Scratch::uses_format_7)
        });
        if self.deleted.iter().any(|t| !t.merges.is_empty()) {
            9
        } else if self.runs_namespace.is_some() {
            8
        } else if has_v7 {
            7
        } else if has_requests {
            6
        } else if tracking {
            5
        } else if has_suites {
            4
        } else if kept {
            3
        } else if self.retired.is_empty() {
            1
        } else {
            2
        }
    }

    fn new(dataset_id: uuid::Uuid) -> TableFile {
        TableFile {
            format: 1,
            dataset_id,
            next_ordinal: 1,
            runs_namespace: None,
            main: MainEntry::default(),
            branches: Vec::new(),
            retired: Vec::new(),
            exempt: Vec::new(),
            deleted: Vec::new(),
        }
    }

    fn by_name(&self, name: &str) -> Option<&Entry> {
        self.branches.iter().find(|e| e.name == name)
    }

    fn by_id(&self, id: uuid::Uuid) -> Option<&Entry> {
        self.branches.iter().find(|e| e.id == id)
    }

    /// A listed or a retired branch.
    fn any_by_id(&self, id: uuid::Uuid) -> Option<&Entry> {
        crate::history::uncontrolled(self.any_by_id_with(id, &crate::budgeted::Unlimited))
    }

    fn any_by_id_with<C: crate::budgeted::Control>(
        &self,
        id: uuid::Uuid,
        limit: &C,
    ) -> Result<Option<&Entry>> {
        for entry in self.branches.iter().chain(&self.retired) {
            limit.check(0)?;
            if entry.id == id {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    /// The listed and the retired branches.
    fn all(&self) -> impl Iterator<Item = &Entry> {
        self.branches.iter().chain(self.retired.iter())
    }

    /// Plan leaf-first so deletion can check gates and fence every possible
    /// removal before it reads any merge logs.
    fn prune_candidates(&self) -> Vec<uuid::Uuid> {
        let mut remaining: Vec<_> = self.retired.iter().collect();
        let mut candidates = Vec::new();
        while let Some(i) = remaining.iter().position(|r| {
            !self
                .branches
                .iter()
                .chain(remaining.iter().copied())
                .any(|c| c.depends_on(r.id))
        }) {
            candidates.push(remaining.remove(i).id);
        }
        candidates
    }

    /// Pruning is opportunistic. Leave a failed member in the table so the
    /// dependency check also keeps every upstream whose files it needs.
    fn prune_retired(
        &mut self,
        candidates: Vec<uuid::Uuid>,
        load: impl Fn(uuid::Uuid) -> Result<Vec<MergeRec>>,
    ) -> Vec<uuid::Uuid> {
        let mut gone = Vec::new();
        for id in candidates {
            if self.all().any(|c| c.depends_on(id)) {
                continue;
            }
            let i = self
                .retired
                .iter()
                .position(|r| r.id == id)
                .expect("retired candidate");
            match load(id).and_then(|records| Tombstone::archive(&self.retired[i], records)) {
                Ok(tombstone) => {
                    self.deleted.push(tombstone);
                    self.retired.remove(i);
                    gone.push(id);
                }
                Err(error) => tracing::warn!(target: "sparkles::store::branching",
                    %id, %error, "keeping retired branch whose merge history could not be archived"),
            }
        }
        gone
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BranchFile {
    pub format: u32,
    pub dataset_id: uuid::Uuid,
    pub name: String,
    pub id: uuid::Uuid,
    pub ordinal: u16,
    pub from: FromRef,
    pub created: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration_origin: Option<crate::history::BranchConfigurationOrigin>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl BranchFile {
    pub(crate) fn check_configuration(&self, encoded: &[u8]) -> Result<()> {
        if self.format == 1 {
            if self.configuration_origin.is_some() {
                return Err(Error::Corrupt(
                    "a legacy branch cannot certify configuration".into(),
                ));
            }
            return Ok(());
        }
        crate::formats::check_settings(BRANCH_FILE, &serde_json::json!({"format":self.format}))?;
        let origin = self
            .configuration_origin
            .as_ref()
            .ok_or_else(|| Error::Corrupt("branch configuration origin is missing".into()))?;
        origin.validate(self.dataset_id, self.from.seq)?;
        if self.dataset_id.is_nil()
            || self.id.is_nil()
            || self.name.len() > 64
            || self.created.len() > 64
            || !self.extra.is_empty()
            || encoded.len() > 16 << 10
            || serde_json::to_vec_pretty(self)
                .map_err(|_| Error::Corrupt("branch identity does not encode".into()))?
                != encoded
        {
            return Err(Error::Corrupt(
                "invalid canonical branch configuration origin".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) fn read_branch_file(root: &Path) -> Result<Option<BranchFile>> {
    let path = root.join(BRANCH_FILE);
    match super::read_real_file_opt(&path, BRANCH_FILE)? {
        Some(b) => {
            let mut v: serde_json::Value = serde_json::from_slice(&b)
                .map_err(|e| Error::Corrupt(format!("{}: {e}", path.display())))?;
            crate::formats::check_settings(BRANCH_FILE, &v)?;
            // a file without the member is format 1
            if let Some(o) = v.as_object_mut() {
                o.entry("format").or_insert(1.into());
            }
            let branch: BranchFile = serde_json::from_value(v)
                .map_err(|e| Error::Corrupt(format!("{}: {e}", path.display())))?;
            branch.check_configuration(&b)?;
            Ok(Some(branch))
        }
        None => Ok(None),
    }
}

fn read_family_branch_file(
    root: &Path,
    dataset_id: uuid::Uuid,
    entry: &Entry,
) -> Result<Option<BranchFile>> {
    match super::reject_symlink_if_exists(root, "branch directory")? {
        None => return Ok(None),
        Some(meta) if !meta.file_type().is_dir() => {
            return Err(Error::Corrupt("branch directory is not a directory".into()));
        }
        Some(_) => {}
    }
    let file = read_branch_file(root)?;
    if let Some(file) = &file
        && (file.dataset_id != dataset_id
            || file.id != entry.id
            || file.ordinal != entry.ordinal
            || file.from != entry.from)
    {
        return Err(Error::Corrupt(
            "branch descriptor disagrees with its family table".into(),
        ));
    }
    Ok(file)
}

pub(super) fn require_family_branch_file(
    root: &Path,
    dataset_id: uuid::Uuid,
    entry: &Entry,
) -> Result<BranchFile> {
    super::require_real_dir(root, "branch directory")?;
    read_family_branch_file(root, dataset_id, entry)?.ok_or_else(|| {
        Error::Corrupt(format!(
            "branch {} is missing its {BRANCH_FILE} descriptor",
            entry.name
        ))
    })
}

fn read_table(root: &Path) -> Result<Option<TableFile>> {
    let path = root.join(BRANCHES_FILE);
    let Some(bytes) = super::read_real_file_opt(&path, BRANCHES_FILE)? else {
        return Ok(None);
    };
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| Error::Corrupt(format!("{}: {e}", path.display())))?;
    crate::formats::check_settings(BRANCHES_FILE, &v)?;
    let t: TableFile = serde_json::from_value(v)
        .map_err(|e| Error::Corrupt(format!("{}: {e}", path.display())))?;
    if t.format < 9 && (t.format == 8) != t.runs_namespace.is_some() {
        return Err(Error::Corrupt(format!(
            "{}: invalid runs namespace for format {}",
            path.display(),
            t.format
        )));
    }
    for tombstone in &t.deleted {
        tombstone.validate_merges()?;
    }
    if (t.format == 9) != t.deleted.iter().any(|d| !d.merges.is_empty()) {
        return Err(Error::Corrupt(format!(
            "{BRANCHES_FILE}: invalid deleted merge history"
        )));
    }
    Ok(Some(t))
}

fn write_table(root: &Path, t: &TableFile) -> Result<()> {
    let mut t = t.clone();
    t.format = t.stamped_format();
    write_atomic(
        &root.join(BRANCHES_FILE),
        &serde_json::to_vec_pretty(&t).expect("the table serializes"),
    )
}

/// Write the name in branch `root`'s identity file, if it differs (after a rename).
fn sync_branch_file(root: &Path, name: &str) -> Result<()> {
    let Some(file) = read_branch_file(root)? else {
        return Ok(());
    };
    write_branch_name(root, file, name)
}

fn write_branch_name(root: &Path, mut file: BranchFile, name: &str) -> Result<()> {
    if file.name != name {
        super::require_real_dir(root, "branch directory")?;
        super::reject_symlink_if_exists(&root.join(BRANCH_FILE), BRANCH_FILE)?;
        file.name = name.to_string();
        write_atomic(
            &root.join(BRANCH_FILE),
            &serde_json::to_vec_pretty(&file).expect("serializes"),
        )?;
    }
    Ok(())
}

/// Finish an interrupted rename during family open, with the family process lock
/// already held. The caller has checked the descriptor before trying a member lock.
fn recover_branch_name(root: &Path, dataset_id: uuid::Uuid, entry: &Entry) -> Result<()> {
    check_existing_root(root, Some(entry.id), true)?;
    require_family_branch_file(root, dataset_id, entry)?;
    let _lock = lock_database(root)?;
    check_existing_root(root, Some(entry.id), true)?;
    let file = require_family_branch_file(root, dataset_id, entry)?;
    write_branch_name(root, file, &entry.name)
}

/// Write the branch table of a new dataset (a clone) whose data may hold blank nodes of
/// branch ordinals below `next_ordinal`.
pub(crate) fn write_initial_table(root: &Path, id: uuid::Uuid, next_ordinal: u64) -> Result<()> {
    let mut t = TableFile::new(id);
    t.next_ordinal = next_ordinal.min(u16::MAX as u64 + 1) as u32;
    write_table(root, &t)
}

/// Verify live and retired members without opening or repairing a store.
#[doc(hidden)]
pub fn recovery_branches(root: &Path, dataset: uuid::Uuid) -> Result<HashSet<String>> {
    let mut members = HashSet::new();
    if let Some(table) = read_table(root)? {
        if table.dataset_id != dataset {
            return Err(Error::Corrupt("foreign branch table".into()));
        }
        for entry in table.all() {
            let name = entry.id.to_string();
            let member = root.join(BRANCHES_DIR).join(&name);
            let descriptor = require_family_branch_file(&member, dataset, entry)?;
            if descriptor.name != entry.name || !members.insert(name) || entry.id == dataset {
                return Err(Error::Corrupt("ambiguous branch identity".into()));
            }
            check_existing_root(&member, Some(entry.id), true)?;
        }
    }
    Ok(members)
}

/// The branch table of a database directory, read without opening it (`None` when the
/// dataset has no branches).
pub fn read_branch_table(root: &Path) -> Result<Option<serde_json::Value>> {
    Ok(read_table(root)?.map(|t| serde_json::to_value(t).expect("the table serializes")))
}

// ---------------------------------------------------------------- merge log ------

/// One merge record: the merge commit on this store and the source commit it merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MergeRec {
    pub seq: u64,
    pub source: CommitRef,
    pub resolved: u64,
    pub flags: u32,
}

/// A merge that was a fast-forward.
pub(crate) const MERGE_FAST_FORWARD: u32 = 1;
/// A commit that replays the source commit, in a replayed fast-forward.
pub(crate) const MERGE_REPLAYED: u32 = 2;

pub(super) const MERGE_REC: usize = 48;

impl MergeRec {
    fn encode(&self) -> [u8; MERGE_REC] {
        let mut r = [0u8; MERGE_REC];
        r[0..8].copy_from_slice(&self.seq.to_le_bytes());
        r[8..24].copy_from_slice(self.source.branch_id.as_bytes());
        r[24..32].copy_from_slice(&self.source.seq.to_le_bytes());
        r[32..40].copy_from_slice(&self.resolved.to_le_bytes());
        r[40..44].copy_from_slice(&self.flags.to_le_bytes());
        let mut c = flate2::Crc::new();
        c.update(&r[..44]);
        r[44..48].copy_from_slice(&c.sum().to_le_bytes());
        r
    }

    fn decode(r: &[u8]) -> Option<MergeRec> {
        let mut c = flate2::Crc::new();
        c.update(&r[..44]);
        if c.sum().to_le_bytes() != r[44..48] {
            return None;
        }
        Some(MergeRec {
            seq: u64::from_le_bytes(r[0..8].try_into().ok()?),
            source: CommitRef {
                branch_id: uuid::Uuid::from_slice(&r[8..24]).ok()?,
                seq: u64::from_le_bytes(r[24..32].try_into().ok()?),
            },
            resolved: u64::from_le_bytes(r[32..40].try_into().ok()?),
            flags: u32::from_le_bytes(r[40..44].try_into().ok()?),
        })
    }
}

/// A store's merge records (`merges.bin`), in commit order.
#[derive(Default)]
pub(crate) struct MergeLog {
    path: Option<PathBuf>,
    pub recs: Vec<MergeRec>,
}

impl MergeLog {
    /// Read `merges.bin` of the store rooted at `root`, keeping the records of commits
    /// up to `head`: a record above it belongs to a merge whose commit never became
    /// durable, and is cut off the file.
    pub fn open(root: &Path, head: u64) -> Result<MergeLog> {
        let path = root.join(MERGES_FILE);
        let Some(buf) = super::read_real_file_opt(&path, MERGES_FILE)? else {
            return Ok(MergeLog {
                path: Some(path),
                recs: Vec::new(),
            });
        };
        let recs = Self::prefix(&buf, head);
        let good = (recs.len() * MERGE_REC) as u64;
        if good != buf.len() as u64 {
            super::open_nofollow_write(&path, MERGES_FILE)?.set_len(good)?;
        }
        Ok(MergeLog {
            path: Some(path),
            recs,
        })
    }

    fn prefix(buf: &[u8], head: u64) -> Vec<MergeRec> {
        let mut recs = Vec::new();
        for r in buf.as_chunks::<MERGE_REC>().0 {
            match MergeRec::decode(r) {
                Some(m)
                    if m.seq <= head && recs.last().is_none_or(|l: &MergeRec| l.seq < m.seq) =>
                {
                    recs.push(m)
                }
                _ => break,
            }
        }
        recs
    }

    /// A merge record reaches disk before its WAL commit. Apply the same
    /// head cutoff as open, without repairing or opening a cold writer.
    fn archived(root: &Path, id: uuid::Uuid) -> Result<Vec<MergeRec>> {
        let dir = root.join(BRANCHES_DIR);
        let member = dir.join(id.to_string());
        for path in [&dir, &member] {
            if super::reject_symlink_if_exists(path, BRANCHES_DIR)?.is_none() {
                return Ok(Vec::new());
            }
        }
        let Some(bytes) = super::read_real_file_opt(&member.join(MERGES_FILE), MERGES_FILE)? else {
            return Ok(Vec::new());
        };
        if bytes.len() < MERGE_REC {
            return Ok(Vec::new());
        }
        let head = readonly::committed_head(&member, id)?;
        Ok(Self::prefix(&bytes, head))
    }

    /// Append a record durably (before the merge commit is written).
    pub fn append(&mut self, m: MergeRec) -> Result<()> {
        let Some(path) = &self.path else {
            self.recs.push(m);
            return Ok(());
        };
        let new = super::reject_symlink_if_exists(path, MERGES_FILE)?.is_none();
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let mut f = match opts.open(path) {
            Ok(f) => f,
            #[cfg(unix)]
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                return Err(Error::Corrupt(format!(
                    "{MERGES_FILE} must not be a symbolic link"
                )));
            }
            Err(e) => return Err(e.into()),
        };
        f.write_all(&m.encode())?;
        f.sync_data()?;
        if new {
            sync_dir(path.parent().unwrap_or(Path::new(".")))?;
        }
        self.recs.push(m);
        Ok(())
    }

    pub fn get(&self, seq: u64) -> Option<MergeRec> {
        self.recs
            .binary_search_by_key(&seq, |m| m.seq)
            .ok()
            .map(|i| self.recs[i])
    }

    pub fn latest_in(&self, after: u64, through: u64) -> Option<u64> {
        if after >= through {
            return None;
        }
        let pos = self.recs.partition_point(|r| r.seq <= through);
        let seq = pos.checked_sub(1).map(|i| self.recs[i].seq)?;
        (seq > after).then_some(seq)
    }
}

#[cfg(test)]
mod merge_log_tests {
    use super::*;

    fn rec(seq: u64) -> MergeRec {
        MergeRec {
            seq,
            source: CommitRef {
                branch_id: uuid::Uuid::nil(),
                seq,
            },
            resolved: 0,
            flags: MERGE_REPLAYED,
        }
    }

    #[test]
    fn merge_log_latest_in_respects_half_open_bounds() {
        let mut log = MergeLog::default();
        assert_eq!(log.latest_in(0, 0), None);
        assert_eq!(log.latest_in(0, 10), None);

        log.recs = vec![rec(3), rec(7), rec(12)];
        // Empty or inverted half-open intervals always return None.
        assert_eq!(log.latest_in(7, 7), None);
        assert_eq!(log.latest_in(8, 7), None);
        // Exact lower boundary `after` is excluded; exact upper boundary `through` is included.
        assert_eq!(log.latest_in(3, 6), None);
        assert_eq!(log.latest_in(3, 7), Some(7));
        assert_eq!(log.latest_in(6, 7), Some(7));
        assert_eq!(log.latest_in(7, 11), None);
        // Before first entry, between entries, and past last entry.
        assert_eq!(log.latest_in(0, 2), None);
        assert_eq!(log.latest_in(0, 3), Some(3));
        assert_eq!(log.latest_in(0, 10), Some(7));
        assert_eq!(log.latest_in(0, 100), Some(12));
        assert_eq!(log.latest_in(12, 100), None);
    }
}

// ----------------------------------------------------------- store identity ------

/// The identity of a branch store (not `main`).
#[derive(Clone, Debug)]
pub(crate) struct Ident {
    pub name: String,
    pub ordinal: u16,
    /// the dataset's id (the store's own id is the branch id)
    pub dataset_id: uuid::Uuid,
    pub from: CommitRef,
    pub configuration_origin: Option<crate::history::BranchConfigurationOrigin>,
}

/// How a store reaches the dataset's branch set.
#[derive(Default)]
pub(crate) enum SetRef {
    /// an in-memory store, or one opened outside a dataset
    #[default]
    None,
    /// the dataset's own store owns the set
    Owner(Arc<BranchSet>),
    /// a branch store
    Member(Arc<super::lifecycle::WeakLink<BranchSet>>),
}

/// Shared atomic handoff state for writer-mutex cleanup after branch deletion,
/// retirement, or compaction tap abandonment.
#[derive(Default)]
pub(crate) struct WriterCleanup {
    pub pending: AtomicBool,
    pub deleted: AtomicBool,
    pub retired: AtomicBool,
}

/// Returns a process-unique token identifying the current OS thread.
/// Uses a `const`-initialized non-drop TLS cell so it registers no TLS destructor
/// and remains callable during thread-local teardown (unlike `std::thread::current().id()`).
fn current_thread_token() -> u64 {
    static NEXT_THREAD_TOKEN: AtomicU64 = AtomicU64::new(1);
    const _: () = assert!(!std::mem::needs_drop::<std::cell::Cell<u64>>());
    thread_local! {
        static TOKEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    TOKEN.with(|cell| {
        let id = cell.get();
        if id != 0 {
            id
        } else {
            let fresh = NEXT_THREAD_TOKEN.fetch_add(1, Ordering::Relaxed);
            cell.set(fresh);
            fresh
        }
    })
}

/// Tracks direct (non-grouped) publications that have crossed `publish_fence` and are
/// finishing their post-commit tail (`CommitGuard::committed`, snapshot installation,
/// vector/history maintenance). Stores per-thread tokens inside its mutex so reentrancy
/// checks are scoped to the exact store instance and stay usable during TLS teardown.
#[derive(Default)]
pub(crate) struct PublishTails {
    owners: Mutex<Vec<u64>>,
    zero: parking_lot::Condvar,
}

/// RAII guard for one admitted direct publication tail.
pub(crate) struct PublishTailGuard<'a> {
    tails: &'a PublishTails,
    thread: u64,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PublishTails {
    /// Register an admitted publication tail on the current thread. Call while still
    /// holding `publish_fence` so any subsequent branch deletion or retirement is
    /// guaranteed to wait for it (or refuse reentrant deletion on the same thread).
    pub(crate) fn enter(&self) -> PublishTailGuard<'_> {
        let thread = current_thread_token();
        self.owners.lock().push(thread);
        PublishTailGuard {
            tails: self,
            thread,
            _thread: std::marker::PhantomData,
        }
    }

    /// Whether the current thread owns an active direct publication tail on this store.
    pub(crate) fn owns_current_thread(&self) -> bool {
        let owners = self.owners.lock();
        if owners.is_empty() {
            return false;
        }
        owners.contains(&current_thread_token())
    }

    /// Wait until every admitted direct publication tail has finished.
    pub(crate) fn drain(&self) {
        let mut owners = self.owners.lock();
        while !owners.is_empty() {
            self.zero.wait(&mut owners);
        }
    }
}

impl Drop for PublishTailGuard<'_> {
    fn drop(&mut self) {
        let mut owners = self.tails.owners.lock();
        if let Some(pos) = owners.iter().rposition(|t| *t == self.thread) {
            owners.remove(pos);
        }
        if owners.is_empty() {
            self.tails.zero.notify_all();
        }
    }
}

/// What a store knows about branches.
#[derive(Default)]
pub(crate) struct Branching {
    pub ident: Option<Ident>,
    /// the branch's name, which a rename changes (empty for `main`)
    pub name: parking_lot::RwLock<String>,
    /// the branch was deleted and is kept only for the branches created from it
    pub retired: AtomicBool,
    /// the branch was deleted and its storage is being removed (no further sidecar writes)
    pub deleted: AtomicBool,
    /// Serializes durable commit/switch points on this branch against branch deletion or
    /// retirement's `branches.json` commit point. No user callback (`CommitGuard::committed`,
    /// `CommitGuard::rekey`, `prefix_filter`, `PublishHook`, `progress`) may run while held.
    pub publish_fence: Arc<parking_lot::RwLock<()>>,
    /// Direct publication tails admitted under `publish_fence` and still completing.
    pub publish_tails: PublishTails,
    /// serializes derived sidecar publication and bulk build-dir creation against branch
    /// deletion or retirement
    pub sidecar_fence: parking_lot::RwLock<()>,
    /// Race-free writer cleanup handoff for deletion, retirement, and abandoned taps.
    pub writer_cleanup: Arc<WriterCleanup>,
    pub set: SetRef,
    /// writes other than merges are refused
    pub protected: AtomicBool,
    pub merges: Mutex<MergeLog>,
    /// the dataset's next branch ordinal: blank nodes of lower ordinals may exist
    pub next_ordinal: AtomicU64,
}

impl Branching {
    pub fn set(&self) -> Option<Arc<BranchSet>> {
        match &self.set {
            SetRef::None => None,
            SetRef::Owner(s) => Some(s.clone()),
            SetRef::Member(w) => w.upgrade(),
        }
    }
}

/// What a branch store is opened with.
pub(crate) struct OpenCtx {
    pub ident: Ident,
    pub entry: Entry,
    pub set: Arc<super::lifecycle::WeakLink<BranchSet>>,
    pub cache: Arc<BlockCache>,
    pub quota: Arc<quota::Quota>,
    pub protected: bool,
    pub next_ordinal: u64,
    /// generations whose block-cache identities the store's linked generation shares
    pub share: Vec<Arc<Generation>>,
    pub family: Arc<family::Family>,
}

// --------------------------------------------------------------- branch set ------

type MainRoleLock = Arc<parking_lot::RwLock<crate::replication::Role>>;
type MemoryBases = HashMap<(uuid::Uuid, u64), (CommitInfo, Arc<Snapshot>)>;

/// A fork's hold of the upstream commit it captured, released when dropped.
struct ForkBaseHold {
    history: Arc<Mutex<crate::history::MemHistory>>,
    seq: u64,
}

impl Drop for ForkBaseHold {
    fn drop(&mut self) {
        self.history.lock().release_fork_base(self.seq);
    }
}

pub(super) struct Opening {
    pub(super) store: Weak<Store>,
    pub(super) complete: Weak<()>,
}
impl Opening {
    fn finished(&self) -> bool {
        self.store.strong_count() == 0 && self.complete.strong_count() == 0
    }
}

#[cfg(any(test, feature = "failpoints"))]
type OpenAfterTableHook = Arc<dyn Fn(uuid::Uuid) + Send + Sync>;

/// A family with member-local timers must run its ordinary startup path.
pub(super) fn background_members(root: &Path, id: uuid::Uuid) -> Result<Vec<String>> {
    let Some(table) = read_table(root)? else {
        return Ok(Vec::new());
    };
    if table.dataset_id != id {
        return Err(Error::Corrupt("branch table identity mismatch".into()));
    }
    let mut names = Vec::new();
    for e in &table.branches {
        let member = root.join(BRANCHES_DIR).join(e.id.to_string());
        super::require_real_dir(&root.join(BRANCHES_DIR), BRANCHES_DIR)?;
        check_existing_root(&member, Some(e.id), true)?;
        require_family_branch_file(&member, id, e)?;
        if e.scratch.is_some()
            || super::background_files(&member)?
            || super::history_timers(&member, e.id)?
        {
            names.push(e.name.clone());
        }
    }
    Ok(names)
}

/// The branches of one persistent or in-memory dataset.
pub struct BranchSet {
    memory: bool,
    memory_bases: Mutex<MemoryBases>,
    root: PathBuf,
    dataset_id: uuid::Uuid,
    opts: StoreOptions,
    cache: Arc<BlockCache>,
    quota: Arc<quota::Quota>,
    pub(super) table: Arc<Mutex<TableFile>>,
    pub(super) requests: Mutex<super::merge_requests::Requests>,
    /// Serializes branch metadata mutations (scratch handoffs, revocations, renames,
    /// deletions) against commit publication hooks (`before_publish` + publish).
    /// Lock order: `holds.publishing` -> `store.writer` -> `holds.state` ->
    /// `metadata_publish_gate` -> `table`.
    pub(super) metadata_publish_gate: Arc<parking_lot::RwLock<()>>,
    // A fork may have captured a base that retention no longer lists. Reconciliation
    // excludes in-flight captures while releasing holds based on retained history.
    forks: Arc<parking_lot::RwLock<()>>,
    /// open branch stores (not `main`)
    pub(super) stores: Mutex<HashMap<uuid::Uuid, Arc<Store>>>,
    pub(super) openings: Mutex<HashMap<usize, Opening>>,
    /// Retirement and publication exclude opens. Recovery of distinct UUIDs
    /// may proceed concurrently, but each member has only one opener.
    pub(super) opening: parking_lot::RwLock<()>,
    /// Take the member gate before `opening`. A reopen waiting for Store::drop
    /// must not hold a read lock that blocks a writer ahead of a close callback.
    member_gates: Mutex<HashMap<uuid::Uuid, Weak<Mutex<()>>>>,
    /// UUID and thread token of the one member closing in this family.
    /// Close callbacks can open siblings, so two unloads must never overlap.
    unloading: Mutex<Option<(uuid::Uuid, u64)>>,
    /// merge records by the id of the branch that made the merge commit
    merges: parking_lot::RwLock<HashMap<uuid::Uuid, Vec<MergeRec>>>,
    /// listed branches whose directory is missing or unreadable
    broken: Mutex<HashSet<uuid::Uuid>>,
    /// monotonic per-branch rename counters updated under `table` at each rename commit point
    rename_epochs: parking_lot::RwLock<HashMap<uuid::Uuid, u64>>,
    /// a branch released its holds: upstream stores may collect
    pub(crate) unlinked: AtomicBool,
    /// the dataset's own store's current state, whose generation a linked branch shares
    /// cached blocks with
    main_current: Mutex<Weak<ArcSwap<Snapshot>>>,
    // A branch cannot own the main store. Its clone still needs the
    // authoritative digest bindings and retained history at its fork.
    main_sources: Mutex<super::source_manifests::MainSources>,
    /// the replication role of the dataset's own store, set at its open
    main_role: Mutex<Option<MainRoleLock>>,
    pub(super) me: Arc<super::lifecycle::WeakLink<BranchSet>>,
    /// Outlive all resident member resources without owning the main Store.
    family: Arc<family::Family>,
    #[cfg(any(test, feature = "failpoints"))]
    pub(super) open_after_table: Mutex<Option<OpenAfterTableHook>>,
}

/// The generation holds that the generations of the branch rooted at `root` need: the
/// segments of the links of its current generation and of the older ones still on
/// disk. A generation numbered past `CURRENT` was never published, so its link holds
/// nothing. `None` when anything cannot be read, so that no hold is released.
fn link_holds_on_disk(root: &Path, id: uuid::Uuid) -> Option<Vec<GenHold>> {
    check_existing_root(root, Some(id), true).ok()?;
    let current = super::validate_current_generation(root).ok()?;
    let generations = crate::history::scan_generations(root, id).ok()?;
    // The attributed generations cannot establish hold ownership when CURRENT
    // points outside of them. Leave the table alone until the member is readable.
    let current = generations
        .iter()
        .find_map(|(no, name, _)| (name == &current).then_some(*no))?;
    let mut holds = Vec::new();
    for (no, name, _) in generations {
        if no > current {
            continue;
        }
        let Some(file) = link::read_link(&root.join(name)).ok()? else {
            continue;
        };
        for segment in file.segments {
            let hold = GenHold {
                branch_id: segment.branch_id,
                generation: segment.generation,
            };
            if !holds.contains(&hold) {
                holds.push(hold);
            }
        }
    }
    Some(holds)
}

/// Drop the holds of listed and retired branches that none of their generations on
/// disk need. A relink that crashed after recording its hold on the upstream's
/// generation, and before its branch's `CURRENT` named the relinked generation,
/// leaves such a hold, and the branch may never be opened again to release it.
/// Holds are only ever removed here. Returns whether any changed.
fn release_stale_holds(
    dir: &Path,
    table: &mut TableFile,
    unavailable: &HashSet<uuid::Uuid>,
) -> bool {
    let mut changed = false;
    for e in table.branches.iter_mut().chain(table.retired.iter_mut()) {
        if e.holds.is_empty() || unavailable.contains(&e.id) {
            continue;
        }
        let Some(needed) = link_holds_on_disk(&dir.join(e.id.to_string()), e.id) else {
            continue;
        };
        let before = e.holds.len();
        e.holds.retain(|h| needed.contains(h));
        if e.holds.len() != before {
            tracing::info!(target: "sparkles::store::branching",
                branch = e.name,
                released = before - e.holds.len(),
                "released upstream generation holds that no generation of the branch needs"
            );
            changed = true;
        }
    }
    changed
}

impl BranchSet {
    /// The dataset root the set belongs to.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the set's branches live in memory.
    pub(crate) fn is_memory(&self) -> bool {
        self.memory
    }

    pub(crate) fn memory(
        dataset_id: uuid::Uuid,
        opts: &StoreOptions,
        cache: Arc<BlockCache>,
        quota: Arc<quota::Quota>,
        family: Arc<family::Family>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            memory: true,
            memory_bases: Default::default(),
            root: PathBuf::new(),
            dataset_id,
            opts: opts.clone(),
            cache,
            quota,
            table: Arc::new(Mutex::new(TableFile::new(dataset_id))),
            requests: Default::default(),
            metadata_publish_gate: Arc::new(parking_lot::RwLock::new(())),
            forks: Arc::default(),
            stores: Default::default(),
            openings: Default::default(),
            opening: Default::default(),
            member_gates: Default::default(),
            unloading: Default::default(),
            merges: Default::default(),
            broken: Default::default(),
            rename_epochs: Default::default(),
            unlinked: AtomicBool::new(false),
            main_current: Default::default(),
            main_sources: Default::default(),
            main_role: Default::default(),
            me: super::lifecycle::WeakLink::new(me.clone()),
            family,
            #[cfg(any(test, feature = "failpoints"))]
            open_after_table: Mutex::new(None),
        })
    }

    fn save(&self, table: &TableFile) -> Result<()> {
        if self.memory {
            Ok(())
        } else {
            write_table(&self.root, table)
        }
    }

    /// The branch set of the dataset rooted at `root`, recovering from interrupted
    /// creations and deletions (see the crash-safety rules in F09).
    pub(crate) fn load(
        root: &Path,
        dataset_id: uuid::Uuid,
        opts: &StoreOptions,
        cache: Arc<BlockCache>,
        quota: Arc<quota::Quota>,
        family: Arc<family::Family>,
    ) -> Result<Arc<BranchSet>> {
        let requests = super::merge_requests::Requests::load(root)?;
        let table = match read_table(root)? {
            Some(t) if t.dataset_id != dataset_id => {
                return Err(Error::Corrupt(format!(
                    "{BRANCHES_FILE} belongs to dataset {}, not {dataset_id}",
                    t.dataset_id
                )));
            }
            Some(t) => t,
            None => TableFile::new(dataset_id),
        };
        let mut table = table;
        // Finish pruning retired branches whose last dependent disappeared
        // before a crash. The directory sweep below removes unlisted members.
        let candidates = table.prune_candidates();
        let pruned = table.prune_retired(candidates, |id| MergeLog::archived(root, id));
        if !pruned.is_empty() {
            write_table(root, &table)?;
        }
        let mut broken = HashSet::new();
        let dir = root.join(BRANCHES_DIR);
        let branches_dir_exists = match super::reject_symlink_if_exists(&dir, BRANCHES_DIR)? {
            Some(meta) if meta.file_type().is_dir() => true,
            Some(_) => {
                return Err(Error::Corrupt(format!(
                    "{} is not a directory",
                    dir.display()
                )));
            }
            None => false,
        };
        if branches_dir_exists {
            let listed: HashSet<String> = table.all().map(|e| e.id.to_string()).collect();
            for e in std::fs::read_dir(&dir)? {
                let e = e?;
                let name = e.file_name().to_string_lossy().into_owned();
                let path = e.path();
                let ft = e.file_type()?;
                if ft.is_symlink() || !ft.is_dir() {
                    if !listed.contains(&name) {
                        tracing::warn!(target: "sparkles::store::branching",
                            "{}: not a branch directory of this dataset; left alone",
                            path.display()
                        );
                    }
                    continue;
                }
                if crate::formats::transient_branch_directory(&name) {
                    std::fs::remove_dir_all(&path)?;
                    continue;
                }
                // a staged load's build, which the open reclaimed or left alone
                if crate::formats::load_stage_directory(&name) {
                    continue;
                }
                if listed.contains(&name) {
                    continue;
                }
                // a branch whose deletion committed before its directory went
                match read_branch_file(&path) {
                    Ok(Some(b)) if b.dataset_id == dataset_id => {
                        std::fs::remove_dir_all(&path)?;
                    }
                    _ => tracing::warn!(target: "sparkles::store::branching",
                        "{}: not a branch of this dataset; left alone",
                        path.display()
                    ),
                }
            }
            sync_dir(&dir)?;
        }
        let mut unavailable = HashSet::new();
        for e in table.all() {
            let member = dir.join(e.id.to_string());
            let recovery = match read_family_branch_file(&member, dataset_id, e) {
                Ok(Some(file)) if file.name != e.name => {
                    recover_branch_name(&member, dataset_id, e)
                }
                Ok(Some(_)) => Ok(()),
                Ok(None) => {
                    tracing::error!(target: "sparkles::store::branching",
                        "branch {} ({}) is listed but its directory is missing; its holds are kept",
                        e.name,
                        e.id
                    );
                    broken.insert(e.id);
                    unavailable.insert(e.id);
                    continue;
                }
                Err(err) => Err(err),
            };
            if let Err(err) = recovery {
                // An unavailable member cannot show that its upstream holds are obsolete.
                unavailable.insert(e.id);
                tracing::warn!(target: "sparkles::store::branching",
                    branch = e.name, error = %err, "could not reconcile {BRANCH_FILE} at startup"
                );
            }
        }
        if release_stale_holds(&dir, &mut table, &unavailable) {
            write_table(root, &table)?;
        }
        if let Some(namespace) = table.runs_namespace {
            let _ = family.managed.runs.set(namespace);
        }
        Ok(Arc::new_cyclic(|me| BranchSet {
            memory: false,
            memory_bases: Default::default(),
            root: root.to_path_buf(),
            dataset_id,
            opts: opts.clone(),
            cache,
            quota,
            table: Arc::new(Mutex::new(table)),
            requests: Mutex::new(requests),
            metadata_publish_gate: Arc::new(parking_lot::RwLock::new(())),
            forks: Arc::default(),
            stores: Default::default(),
            openings: Default::default(),
            opening: Default::default(),
            member_gates: Default::default(),
            unloading: Default::default(),
            merges: Default::default(),
            broken: Mutex::new(broken),
            rename_epochs: Default::default(),
            unlinked: AtomicBool::new(false),
            main_current: Mutex::new(Weak::new()),
            main_sources: Default::default(),
            main_role: Default::default(),
            me: super::lifecycle::WeakLink::new(me.clone()),
            family,
            #[cfg(any(test, feature = "failpoints"))]
            open_after_table: Mutex::new(None),
        }))
    }

    /// Install the trust boundary before writing any indexed record. A crash
    /// between this and the merge leaves an empty, protected index.
    pub(super) fn runs_namespace(&self) -> Result<uuid::Uuid> {
        let mut t = self.table.lock();
        if let Some(id) = t.runs_namespace {
            return Ok(id);
        }
        let id = uuid::Uuid::new_v4();
        let mut next = t.clone();
        next.runs_namespace = Some(id);
        self.save(&next)?;
        *t = next;
        let _ = self.family.managed.runs.set(id);
        Ok(id)
    }

    pub(crate) fn table_len(&self) -> usize {
        self.table.lock().branches.len()
    }

    /// The gate suites required on the merges into the branch with id `id` (the
    /// dataset id for `main`). A branch the table no longer lists requires none.
    pub(crate) fn required_suites_by_id(&self, id: uuid::Uuid) -> Vec<RequiredSuite> {
        let t = self.table.lock();
        if id == self.dataset_id {
            t.main.required_suites.clone()
        } else {
            t.by_id(id)
                .map(|e| e.required_suites.clone())
                .unwrap_or_default()
        }
    }

    /// Whether merges into the branch with id `id` (the dataset id for `main`) need an
    /// approved change request. A branch the table no longer lists needs none.
    pub(crate) fn change_requests_by_id(&self, id: uuid::Uuid) -> bool {
        let t = self.table.lock();
        if id == self.dataset_id {
            t.main.change_requests
        } else {
            t.by_id(id).is_some_and(|e| e.change_requests)
        }
    }

    pub(crate) fn required_suites_for(&self, branch: &str) -> Vec<RequiredSuite> {
        let t = self.table.lock();
        if branch == branch::MAIN {
            t.main.required_suites.clone()
        } else {
            t.by_name(branch)
                .map(|e| e.required_suites.clone())
                .unwrap_or_default()
        }
    }

    fn branch_root(&self, id: uuid::Uuid) -> PathBuf {
        self.root.join(BRANCHES_DIR).join(id.to_string())
    }

    /// The holds the branches place on the store `id`'s generations and commits.
    pub(crate) fn holds_on(&self, id: uuid::Uuid) -> Holds {
        let t = self.table.lock();
        holds_in(&t, id)
    }

    /// The current snapshot of the open store `id` (the dataset's own store for its
    /// id), or `None` when that store is not open.
    #[cfg(feature = "text")]
    pub(crate) fn current_of(&self, id: uuid::Uuid) -> Option<Arc<Snapshot>> {
        if id == self.dataset_id {
            self.main_current.lock().upgrade().map(|c| c.load_full())
        } else {
            self.stores.lock().get(&id).map(|s| s.snapshot())
        }
    }

    /// Remember the dataset's own store's current state (at its open).
    pub(crate) fn set_main(&self, store: &Store) {
        *self.main_current.lock() = Arc::downgrade(&store.current);
        *self.main_sources.lock() = super::source_manifests::MainSources::new(store);
        *self.main_role.lock() = Some(store.role.clone());
    }

    /// The role of the dataset's own store, once that store has opened.
    pub(super) fn main_role(&self) -> Option<MainRoleLock> {
        self.main_role.lock().clone()
    }

    pub(super) fn inherited_sources(
        &self,
        mut from: CommitRef,
        mut unresolved: bool,
        includes: &dyn Fn(&str) -> Result<bool>,
    ) -> Result<Option<super::source_manifests::SnapshotSources>> {
        // Follow branch-local sequence spaces to the cut on main. A merge
        // or replay may bring in sources from beyond that cut.
        let mut seen = HashSet::new();
        while from.branch_id != self.dataset_id {
            if !seen.insert(from.branch_id) {
                return Err(Error::Corrupt("cyclic branch ancestry".into()));
            }
            let parent = self.open_store(from.branch_id)?;
            let fork = parent
                .branch_from()
                .ok_or_else(|| Error::Corrupt("missing branch fork".into()))?;
            unresolved |= parent.latest_provenance_break(fork.seq, from.seq).is_some();
            from = fork;
        }
        let head = self
            .main_current
            .lock()
            .upgrade()
            .ok_or(Error::Poisoned)?
            .load()
            .commit;
        let cut = if unresolved { head } else { from.seq };
        let merged = self
            .merges
            .read()
            .get(&self.dataset_id)
            .and_then(|records| records.iter().rev().find(|r| r.seq <= cut).map(|r| r.seq));
        let main = self.main_sources.lock().clone();
        main.clone_at(cut, merged, unresolved, includes)
    }

    /// The predicates exempt from conflicts in every merge of the dataset.
    pub(crate) fn exempt(&self) -> Vec<NamedNode> {
        self.table
            .lock()
            .exempt
            .iter()
            .filter_map(|p| NamedNode::new(p.clone()).ok())
            .collect()
    }

    pub(crate) fn main_protected(&self) -> bool {
        self.table.lock().main.protected
    }

    pub(crate) fn next_ordinal(&self) -> u64 {
        self.table.lock().next_ordinal as u64
    }

    /// Reserve ranges already carried by copied data before this memory family forks.
    pub(crate) fn reserve_memory_ordinals(&self, next: u64) -> Result<()> {
        if !self.memory || next > u16::MAX as u64 + 1 {
            return Err(Error::invalid("invalid copied memory-family branch ranges"));
        }
        let mut table = self.table.lock();
        table.next_ordinal = table.next_ordinal.max(next as u32);
        Ok(())
    }

    /// Record the merges of store `id` (at its open) or one more (after a merge).
    pub(crate) fn note_merges(&self, id: uuid::Uuid, recs: &[MergeRec], replace: bool) {
        let mut m = self.merges.write();
        let v = m.entry(id).or_default();
        if replace {
            v.clear();
        }
        v.extend_from_slice(recs);
    }

    /// Give every open store of the dataset the holds the table places on it.
    fn refresh_holds(&self, main: &Store) {
        if self.memory {
            let t = self.table.lock();
            let needed: HashSet<_> = t
                .all()
                .flat_map(|e| [(e.id, e.from.seq), (e.from.branch_id, e.from.seq)])
                .collect();
            self.memory_bases
                .lock()
                .retain(|key, _| needed.contains(key));
        }
        // retired stores too: branches created from them read their files
        let Some(_use) = self.me.enter() else {
            return;
        };
        let stores: Vec<Arc<Store>> = self.stores.lock().values().cloned().collect();
        main.install_branch_holds(self);
        for s in stores {
            s.install_branch_holds(self);
        }
    }

    pub(super) fn has_residents(&self) -> bool {
        !self.stores.lock().is_empty()
    }

    /// A close callback owns the member gates even after the store leaves
    /// the resident map. Check before waiting on either the facade or core.
    #[doc(hidden)]
    pub fn check_member_wait(&self, id: uuid::Uuid) -> Result<()> {
        self.check_member_wait_with(id, &crate::budgeted::Unlimited)
    }

    fn check_member_wait_with(
        &self,
        id: uuid::Uuid,
        limit: &impl crate::budgeted::Control,
    ) -> Result<()> {
        if *limit.lock(&self.unloading)? == Some((id, current_thread_token())) {
            return Err(Error::Conflict(
                "branch operation would wait for its own close callback".into(),
            ));
        }
        Ok(())
    }

    fn member_gate(&self, id: uuid::Uuid) -> Arc<Mutex<()>> {
        let mut gates = self.member_gates.lock();
        gates.retain(|_, gate| gate.strong_count() != 0);
        if let Some(gate) = gates.get(&id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(id, Arc::downgrade(&gate));
        gate
    }

    fn register_opening(&self, store: &Arc<Store>) {
        let mut openings = self.openings.lock();
        openings.retain(|_, opening| !opening.finished());
        openings.insert(
            Arc::as_ptr(store) as usize,
            Opening {
                store: Arc::downgrade(store),
                complete: Arc::downgrade(&store._close_complete),
            },
        );
    }

    /// The open store of branch `id` (not `main`), opening it if needed.
    pub(crate) fn open_store(&self, id: uuid::Uuid) -> Result<Arc<Store>> {
        self.open_store_with_mode(id, super::OpenMode::Create)
    }

    fn open_store_with_mode(&self, id: uuid::Uuid, mode: super::OpenMode) -> Result<Arc<Store>> {
        let _use = self
            .me
            .enter()
            .ok_or_else(|| branch::no_such_branch(&id.to_string()))?;
        if let Some(s) = self.stores.lock().get(&id) {
            return Ok(s.clone());
        }
        self.check_member_wait(id)?;
        let gate = self.member_gate(id);
        let _member = gate.lock();
        let _opening = self.opening.read();
        if let Some(s) = self.stores.lock().get(&id) {
            return Ok(s.clone());
        }
        if self.memory {
            // Memory branches are initialized before their table entry is published.
            // They have no directory from which a missing store could be reopened.
            return Err(branch::no_such_branch(&id.to_string()));
        }
        let (entry, next_ordinal, retired) = {
            let t = self.table.lock();
            let e = t
                .any_by_id(id)
                .cloned()
                .ok_or_else(|| branch::no_such_branch(&id.to_string()))?;
            let retired = t.by_id(id).is_none();
            (e, t.next_ordinal as u64, retired)
        };
        #[cfg(any(test, feature = "failpoints"))]
        {
            let hook = self.open_after_table.lock().clone();
            if let Some(hook) = hook {
                hook(id);
            }
        }
        if self.broken.lock().contains(&id) {
            return Err(BranchError::error(
                BranchErrorKind::Gone,
                "branch-broken",
                format!("branch {}: its directory is missing", entry.name),
            ));
        }
        // the generations already open that the branch's link may share blocks with
        let mut share: Vec<Arc<Generation>> = self
            .stores
            .lock()
            .values()
            .map(|s| s.snapshot().generation.clone())
            .collect();
        if let Some(c) = self.main_current.lock().upgrade() {
            share.push(c.load().generation.clone());
        }
        let branches_dir = self.root.join(BRANCHES_DIR);
        let root = self.branch_root(id);
        let existing_only = matches!(mode, super::OpenMode::Existing(_));
        let configuration_origin = if existing_only {
            super::require_real_dir(&branches_dir, BRANCHES_DIR)?;
            require_family_branch_file(&root, self.dataset_id, &entry)?.configuration_origin
        } else {
            read_family_branch_file(&root, self.dataset_id, &entry)?
                .and_then(|file| file.configuration_origin)
        };
        let ctx = OpenCtx {
            ident: Ident {
                name: entry.name.clone(),
                ordinal: entry.ordinal,
                dataset_id: self.dataset_id,
                from: entry.from.into(),
                configuration_origin,
            },
            entry: entry.clone(),
            set: self.me.clone(),
            cache: self.cache.clone(),
            quota: self.quota.clone(),
            // a retired branch takes no more commits
            protected: entry.protected || retired,
            next_ordinal,
            share,
            family: self.family.clone(),
        };
        let store = Arc::new(Store::open_branch(&root, self.opts.clone(), ctx, mode)?);
        if existing_only {
            super::require_real_dir(&branches_dir, BRANCHES_DIR)?;
            require_family_branch_file(&root, self.dataset_id, &entry)?;
        }
        // Revalidate against the live branch table under `table` before caching so a
        // concurrent deletion or retirement cannot race with this cold open (lock order:
        // `opening -> table -> stores`).
        {
            let t = self.table.lock();
            let Some(live_entry) = t.any_by_id(id) else {
                store.branching.deleted.store(true, Ordering::Release);
                store.lock_writer_mutex().poisoned = true;
                return Err(branch::no_such_branch(&entry.name));
            };
            let now_retired = t.by_id(id).is_none();
            if live_entry.name != entry.name {
                *store.branching.name.write() = live_entry.name.clone();
            }
            store
                .branching
                .retired
                .store(now_retired, Ordering::Release);
            store
                .branching
                .protected
                .store(live_entry.protected || now_retired, Ordering::Release);
            self.stores.lock().insert(id, store.clone());
        }
        self.register_opening(&store);
        Ok(store)
    }

    /// Like [`open_store`](Self::open_store), bounding lock waits and cold branch opens
    /// to `o`'s deadline and cancellation controls.
    pub(crate) fn open_store_until(
        self: &Arc<Self>,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<Arc<Store>> {
        if !o.no_wait && o.deadline.is_none() && o.cancel.is_none() && o.cancellation.is_none() {
            return self.open_store(id);
        }
        o.check()?;
        let _use = loop {
            o.check()?;
            match self.me.try_enter() {
                Ok(Some(permit)) => break permit,
                Ok(None) => return Err(branch::no_such_branch(&id.to_string())),
                Err(Error::WriterBusy) if !o.no_wait => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => return Err(e),
            }
        };
        if let Some(s) = crate::budgeted::Control::lock(o, &self.stores)?.get(&id) {
            return Ok(s.clone());
        }
        // The cold-open helper cannot identify the caller's close callback.
        self.check_member_wait_with(id, o)?;
        let opening = crate::budgeted::Control::read_lock(o, &self.opening)?;
        if let Some(s) = crate::budgeted::Control::lock(o, &self.stores)?.get(&id) {
            return Ok(s.clone());
        }
        if self.memory {
            return Err(branch::no_such_branch(&id.to_string()));
        }
        {
            let t = crate::budgeted::Control::lock(o, &self.table)?;
            if t.any_by_id(id).is_none() {
                return Err(branch::no_such_branch(&id.to_string()));
            }
        }
        o.check()?;
        if o.no_wait {
            return Err(Error::WriterBusy);
        }
        // Release `opening` and open the cold branch on a helper thread so recovery
        // cannot hold the caller past `o`'s deadline or cancellation. `self.open_store`
        // enters `self.me` so family shutdown waits for the helper if the caller gives up.
        drop(opening);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let set = Arc::clone(self);
        std::thread::Builder::new()
            .name("branch-open".into())
            .spawn(move || {
                let _ = tx.send(set.open_store(id));
            })
            .map_err(Error::Io)?;
        loop {
            o.check()?;
            match rx.recv_timeout(std::time::Duration::from_millis(20)) {
                Ok(res) => return res,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Corrupt(format!(
                        "opening branch {id} stopped unexpectedly"
                    )));
                }
            }
        }
    }

    /// Remove only the exact, exclusively owned member. A concurrent reader,
    /// linked child, history lease or unaccounted weak edge vetoes the close.
    /// Keep the member gate through Store::drop and the file lock release.
    #[doc(hidden)]
    pub fn unload_member(&self, id: uuid::Uuid) -> bool {
        self.unload_member_with(id, || true)
    }

    /// Reserve the family before detaching the facade. A competing unload
    /// leaves both caches intact, even when called from a close callback.
    #[doc(hidden)]
    pub fn unload_member_with(&self, id: uuid::Uuid, close_facade: impl FnOnce() -> bool) -> bool {
        if self.memory {
            return false;
        }
        struct Reservation<'a>(&'a BranchSet);
        impl Drop for Reservation<'_> {
            fn drop(&mut self) {
                *self.0.unloading.lock() = None;
            }
        }
        let _reservation = {
            let Some(mut active) = self.unloading.try_lock() else {
                return false;
            };
            if active.is_some() {
                return false;
            }
            *active = Some((id, current_thread_token()));
            Reservation(self)
        };
        if !close_facade() {
            return false;
        }
        let Some(_use) = self.me.enter() else {
            return false;
        };
        let gate = self.member_gate(id);
        let Some(_member) = gate.try_lock() else {
            return false;
        };
        let Some(opening) = self.opening.try_read() else {
            return false;
        };
        // Keep I/O out of the shared branch table and resident cache.
        let Some(candidate) = self.stores.lock().get(&id).cloned() else {
            return false;
        };
        if candidate.idle_pinned(false) {
            return false;
        }
        let table = self.table.lock();
        let mut stores = self.stores.lock();
        if table.by_id(id).is_none_or(|e| e.scratch.is_some())
            || table.all().any(|e| {
                stores.contains_key(&e.id)
                    && (e.from.branch_id == id || e.holds.iter().any(|h| h.branch_id == id))
            })
        {
            return false;
        }
        let Some(store) = stores.get_mut(&id) else {
            return false;
        };
        if !Arc::ptr_eq(store, &candidate) {
            return false;
        }
        drop(candidate);
        if Arc::strong_count(store) != 1 || store.has_reader_leases(false) {
            return false;
        }
        let address = Arc::as_ptr(store) as usize;
        self.openings.lock().remove(&address);
        if Arc::get_mut(store).is_none() {
            self.register_opening(store);
            return false;
        }
        let store = stores.remove(&id);
        drop(stores);
        drop(table);
        // A close guard may open a cold sibling and need another read lock
        // behind a queued writer. Only this UUID stays fenced through drop.
        drop(opening);
        drop(store);
        true
    }

    /// The open stores of the listed branches (not `main`, nor retired branches).
    pub fn open_stores(&self) -> Vec<Arc<Store>> {
        let Some(_use) = self.me.enter() else {
            return Vec::new();
        };
        self.stores
            .lock()
            .values()
            .filter(|s| !s.branching.retired.load(Ordering::Relaxed))
            .cloned()
            .collect()
    }

    /// The IDs of all listed branches when none are broken, or `None` if any listed
    /// branch is broken (fail-safe for family-wide inspections).
    pub(super) fn listed_branch_ids_if_healthy(&self) -> Option<Vec<uuid::Uuid>> {
        if !self.broken.lock().is_empty() {
            return None;
        }
        Some(self.table.lock().branches.iter().map(|e| e.id).collect())
    }

    /// The nearest listed branch that branch `id` descends from through starting
    /// points: its upstream, or the upstream of a retired branch it started from (the
    /// dataset id for `main`; `None` for `main` itself and unknown branches).
    pub(crate) fn upstream_of(&self, id: uuid::Uuid) -> Option<uuid::Uuid> {
        self.upstream_in(&self.table.lock(), id)
    }

    fn upstream_of_until(
        &self,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<Option<uuid::Uuid>> {
        let t = crate::budgeted::Control::lock(o, &self.table)?;
        Ok(self.upstream_in(&t, id))
    }

    // Resolve against the caller's locked table so rename checks exactly the entry
    // and upstream whose metadata it is about to publish.
    fn upstream_in(&self, t: &TableFile, id: uuid::Uuid) -> Option<uuid::Uuid> {
        self.nearest_listed_in(t, self.start_of(t, id)?.branch_id)
    }

    fn nearest_listed_in(&self, t: &TableFile, mut cur: uuid::Uuid) -> Option<uuid::Uuid> {
        for _ in 0..1024 {
            if cur == self.dataset_id || t.by_id(cur).is_some() {
                return Some(cur);
            }
            cur = self.start_of(t, cur)?.branch_id;
        }
        None
    }

    fn entry(&self, name: &str) -> Result<Entry> {
        self.table
            .lock()
            .by_name(name)
            .cloned()
            .ok_or_else(|| branch::no_such_branch(name))
    }

    fn entry_until(&self, name: &str, o: &crate::guard::WriteOptions) -> Result<Entry> {
        crate::budgeted::Control::lock(o, &self.table)?
            .by_name(name)
            .cloned()
            .ok_or_else(|| branch::no_such_branch(name))
    }

    /// The starting point of branch `id` (`None` for `main` and unknown branches).
    fn start_of(&self, t: &TableFile, id: uuid::Uuid) -> Option<CommitRef> {
        if id == self.dataset_id {
            return None;
        }
        t.any_by_id(id)
            .map(|e| e.from.into())
            .or_else(|| t.deleted.iter().find(|d| d.id == id).map(|d| d.from.into()))
    }

    /// The name of branch `id` (`None` when it was deleted).
    pub(crate) fn name_of(&self, id: uuid::Uuid) -> Option<String> {
        if id == self.dataset_id {
            return Some(MAIN.to_string());
        }
        self.table.lock().by_id(id).map(|e| e.name.clone())
    }

    fn name_of_until(
        &self,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<Option<String>> {
        if id == self.dataset_id {
            return Ok(Some(MAIN.to_string()));
        }
        Ok(crate::budgeted::Control::lock(o, &self.table)?
            .by_id(id)
            .map(|e| e.name.clone()))
    }

    pub(crate) fn named(&self, c: CommitRef) -> NamedCommitRef {
        NamedCommitRef {
            branch: self.name_of(c.branch_id),
            branch_id: c.branch_id,
            seq: c.seq,
        }
    }

    fn named_until(&self, c: CommitRef, o: &crate::guard::WriteOptions) -> Result<NamedCommitRef> {
        Ok(NamedCommitRef {
            branch: self.name_of_until(c.branch_id, o)?,
            branch_id: c.branch_id,
            seq: c.seq,
        })
    }

    /// The branch store whose history serves each of `commits`, which name `main` or a
    /// listed branch: a seq at or below a branch's starting commit is its upstream's.
    pub(super) fn hold_stores(&self, commits: &[CommitRef]) -> Result<Vec<uuid::Uuid>> {
        let t = self.lock_listed(commits.iter().map(|c| c.branch_id))?;
        Ok(commits
            .iter()
            .map(|c| {
                let mut c = *c;
                for _ in 0..1024 {
                    match self.start_of(&t, c.branch_id) {
                        Some(f) if c.seq <= f.seq => c.branch_id = f.branch_id,
                        _ => break,
                    }
                }
                c.branch_id
            })
            .collect())
    }

    /// The branch table, locked, once every one of `ids` is `main` or a listed branch.
    /// The family's holds are locked before the table.
    pub(super) fn lock_listed(
        &self,
        ids: impl Iterator<Item = uuid::Uuid>,
    ) -> Result<parking_lot::MutexGuard<'_, TableFile>> {
        let t = self.table.lock();
        for id in ids {
            if id != self.dataset_id && t.by_id(id).is_none() {
                return Err(branch::no_such_branch(&id.to_string()));
            }
        }
        Ok(t)
    }

    /// The commit `c` names, on the branch that made it: a seq at or below a branch's
    /// starting commit is a commit of its upstream.
    pub(crate) fn normalize(&self, c: CommitRef) -> CommitRef {
        crate::history::uncontrolled(self.normalize_with(c, &crate::budgeted::Unlimited))
    }

    pub(super) fn normalize_with<C: crate::budgeted::Control>(
        &self,
        mut commit: CommitRef,
        limit: &C,
    ) -> Result<CommitRef> {
        let table = limit.lock(&self.table)?;
        for _ in 0..1024 {
            limit.check(0)?;
            let mut from: Option<CommitRef> = if commit.branch_id == self.dataset_id {
                None
            } else {
                table
                    .any_by_id_with(commit.branch_id, limit)?
                    .map(|entry| entry.from.into())
            };
            if from.is_none() && commit.branch_id != self.dataset_id {
                for deleted in &table.deleted {
                    limit.check(0)?;
                    if deleted.id == commit.branch_id {
                        from = Some(deleted.from.into());
                        break;
                    }
                }
            }
            match from {
                Some(from) if commit.seq <= from.seq => commit.branch_id = from.branch_id,
                _ => break,
            }
        }
        Ok(commit)
    }

    /// The listed branches whose files can be read, in table order, each with its id,
    /// ordinal, starting commit and creation time (RFC 3339).
    pub(crate) fn readable_entries(&self) -> Vec<(String, uuid::Uuid, u16, CommitRef, String)> {
        let broken = self.broken.lock().clone();
        self.table
            .lock()
            .branches
            .iter()
            .filter(|e| !broken.contains(&e.id))
            .map(|e| {
                (
                    e.name.clone(),
                    e.id,
                    e.ordinal,
                    e.from.into(),
                    e.created.clone(),
                )
            })
            .collect()
    }

    /// The first-parent chain of commit `c`, from `main` to `c`'s branch: each branch
    /// with the range of its own commits on the chain, `(id, after, through)`.
    pub(crate) fn chain(&self, c: CommitRef) -> Vec<(uuid::Uuid, u64, u64)> {
        let c = self.normalize(c);
        let t = self.table.lock();
        let mut out = Vec::new();
        let mut cur = c;
        for _ in 0..1024 {
            match self.start_of(&t, cur.branch_id) {
                Some(f) => {
                    out.push((cur.branch_id, f.seq, cur.seq));
                    cur = f;
                    // a seq at or below the upstream's own start is inherited from further up
                    while let Some(ff) = self.start_of(&t, cur.branch_id) {
                        if cur.seq <= ff.seq {
                            cur.branch_id = ff.branch_id;
                        } else {
                            break;
                        }
                    }
                }
                None => {
                    out.push((cur.branch_id, 0, cur.seq));
                    break;
                }
            }
        }
        out.reverse();
        out
    }

    /// Ensure branch `id`'s store is open so its merge records are loaded (a record above
    /// the head is dropped at open).
    fn ensure_merges_open(&self, id: uuid::Uuid) -> Result<()> {
        if id != self.dataset_id && self.table.lock().any_by_id(id).is_some() {
            self.open_store(id)?;
        }
        Ok(())
    }

    /// Like [`ensure_merges_open`](Self::ensure_merges_open), bounding table locks and
    /// cold merge-ancestor store opens to `o`'s deadline and cancellation controls.
    fn ensure_merges_open_until(
        self: &Arc<Self>,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<()> {
        o.check()?;
        if id != self.dataset_id
            && crate::budgeted::Control::lock(o, &self.table)?
                .any_by_id(id)
                .is_some()
        {
            self.open_store_until(id, o)?;
        }
        Ok(())
    }

    /// The merges branch `id` made, ensuring the branch's store is open so that its
    /// records are known (a record above the head is dropped at open).
    fn merges_of(&self, id: uuid::Uuid) -> Result<Vec<MergeRec>> {
        self.ensure_merges_open(id)?;
        if let Some(records) = self.merges.read().get(&id) {
            return Ok(records.clone());
        }
        Ok(self
            .table
            .lock()
            .deleted
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.merges.to_vec())
            .unwrap_or_default())
    }

    fn merges_of_until(
        self: &Arc<Self>,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<Vec<MergeRec>> {
        self.ensure_merges_open_until(id, o)?;
        if let Some(records) = crate::budgeted::Control::read_lock(o, &self.merges)?.get(&id) {
            return Ok(records.clone());
        }
        let table = crate::budgeted::Control::lock(o, &self.table)?;
        for tombstone in &table.deleted {
            o.check()?;
            if tombstone.id == id {
                return Ok(tombstone.merges.to_vec());
            }
        }
        Ok(Vec::new())
    }

    #[cfg(test)]
    pub(super) fn hold_merges_write_for_test(&self) -> impl Drop + '_ {
        self.merges.write()
    }

    /// The frontiers of commits: for each, the newest own commit of every branch it
    /// descends from.
    pub(crate) fn frontiers(&self, cs: &[CommitRef]) -> Result<Vec<Frontier>> {
        let mut calc = FrontierCalc {
            set: self,
            set_arc: None,
            controls: None,
            merges: HashMap::new(),
            memo: HashMap::new(),
        };
        cs.iter()
            .map(|c| calc.frontier(self.normalize(*c)))
            .collect()
    }

    /// Like [`frontiers`](Self::frontiers), bounding cold merge-ancestor opens and table
    /// locks to `o`'s deadline and cancellation controls.
    pub(crate) fn frontiers_until(
        self: &Arc<Self>,
        cs: &[CommitRef],
        o: &crate::guard::WriteOptions,
    ) -> Result<Vec<Frontier>> {
        let mut calc = FrontierCalc {
            set: self,
            set_arc: Some(self),
            controls: Some(o),
            merges: HashMap::new(),
            memo: HashMap::new(),
        };
        cs.iter()
            .map(|c| {
                let norm = self.normalize_with(*c, o)?;
                calc.frontier(norm)
            })
            .collect()
    }

    /// The merge bases of two commits: the common ancestors that no other common
    /// ancestor descends from.
    pub(crate) fn merge_bases(&self, a: CommitRef, b: CommitRef) -> Result<Vec<CommitRef>> {
        self.merge_bases_of(&[a], b)
    }

    /// Like [`merge_bases`](Self::merge_bases), bounding cold merge-ancestor opens and
    /// table locks to `o`'s deadline and cancellation controls.
    pub(crate) fn merge_bases_until(
        self: &Arc<Self>,
        a: CommitRef,
        b: CommitRef,
        o: &crate::guard::WriteOptions,
    ) -> Result<Vec<CommitRef>> {
        self.merge_bases_of_until(&[a], b, o)
    }

    /// Best common ancestors of a virtual commit with `parents`, and commit `b`.
    /// A virtual commit descends from every parent but has no persisted identity.
    pub(crate) fn merge_bases_of(
        &self,
        parents: &[CommitRef],
        b: CommitRef,
    ) -> Result<Vec<CommitRef>> {
        let mut calc = FrontierCalc {
            set: self,
            set_arc: None,
            controls: None,
            merges: HashMap::new(),
            memo: HashMap::new(),
        };
        self.merge_bases_with(&mut calc, parents, b)
    }

    pub(crate) fn merge_bases_of_until(
        self: &Arc<Self>,
        parents: &[CommitRef],
        b: CommitRef,
        o: &crate::guard::WriteOptions,
    ) -> Result<Vec<CommitRef>> {
        let mut calc = FrontierCalc {
            set: self,
            set_arc: Some(self),
            controls: Some(o),
            merges: HashMap::new(),
            memo: HashMap::new(),
        };
        self.merge_bases_with(&mut calc, parents, b)
    }

    fn merge_bases_with(
        &self,
        calc: &mut FrontierCalc<'_>,
        parents: &[CommitRef],
        b: CommitRef,
    ) -> Result<Vec<CommitRef>> {
        let mut fa = Frontier::new();
        for a in parents {
            let norm = calc.normalize(*a)?;
            for (id, seq) in calc.frontier(norm)? {
                let current = fa.entry(id).or_insert(0);
                *current = (*current).max(seq);
            }
        }
        let fb = calc.frontier(calc.normalize(b)?)?;
        let mut cands: Vec<CommitRef> = Vec::new();
        for (id, va) in fa.iter() {
            if let Some(vb) = fb.get(id) {
                let c = calc.normalize(CommitRef {
                    branch_id: *id,
                    seq: (*va).min(*vb),
                })?;
                if !cands.contains(&c) {
                    cands.push(c);
                }
            }
        }
        let mut fronts = Vec::with_capacity(cands.len());
        for c in &cands {
            fronts.push(calc.frontier(*c)?);
        }
        let mut bases = Vec::new();
        for (i, c) in cands.iter().enumerate() {
            if let Some(o) = calc.controls
                && i.is_multiple_of(256)
            {
                o.check()?;
            }
            let dominated = cands.iter().enumerate().any(|(j, d)| {
                j != i && d != c && fronts[j].get(&c.branch_id).is_some_and(|v| *v >= c.seq)
            });
            if !dominated {
                bases.push(*c);
            }
        }
        bases.sort();
        Ok(bases)
    }

    /// Own commits of `a` that `b` does not descend from, counted over every branch of
    /// `a`'s frontier, waiting for the branch table under `o`.
    fn ahead_until(
        &self,
        fa: &Frontier,
        fb: &Frontier,
        o: &crate::guard::WriteOptions,
    ) -> Result<u64> {
        let t = crate::budgeted::Control::lock(o, &self.table)?;
        let mut n = 0;
        for (i, (id, va)) in fa.iter().enumerate() {
            if i.is_multiple_of(256) {
                o.check()?;
            }
            let floor = self.start_of(&t, *id).map_or(0, |f| f.seq);
            let seen = fb.get(id).copied().unwrap_or(0).max(floor);
            n += va.saturating_sub(seen);
        }
        Ok(n)
    }
}

/// The holds on one store: its generations that branches read, and its commits that
/// branches keep readable.
pub(crate) type Holds = (Vec<(u32, Hold)>, Vec<(u64, Hold)>);

/// The holds of table `t` on store `id`.
fn holds_in(t: &TableFile, id: uuid::Uuid) -> Holds {
    let mut gens = Vec::new();
    let mut pins = Vec::new();
    for e in t.all() {
        for h in e.holds.iter().filter(|h| h.branch_id == id) {
            gens.push((
                commit::generation_number(&h.generation),
                Hold::Branch(e.name.clone()),
            ));
        }
        if let Some(b) = e.base_hold.filter(|b| b.branch_id == id) {
            pins.push((b.seq, Hold::BranchBase(e.name.clone())));
        }
    }
    (gens, pins)
}

/// A frontier: branch id → newest own commit descended from.
pub(crate) type Frontier = Map<uuid::Uuid, u64>;

/// Frontiers worked out without recursion: `cum(b, i)` is what branch `b`'s starting
/// point and its first `i` merges contribute.
struct FrontierCalc<'a> {
    set: &'a BranchSet,
    set_arc: Option<&'a Arc<BranchSet>>,
    controls: Option<&'a crate::guard::WriteOptions>,
    merges: HashMap<uuid::Uuid, Vec<MergeRec>>,
    memo: HashMap<(uuid::Uuid, usize), Arc<Frontier>>,
}

impl FrontierCalc<'_> {
    fn normalize(&self, c: CommitRef) -> Result<CommitRef> {
        match self.controls {
            Some(o) => self.set.normalize_with(c, o),
            None => Ok(self.set.normalize(c)),
        }
    }

    fn merges(&mut self, id: uuid::Uuid) -> Result<&Vec<MergeRec>> {
        if let Some(o) = self.controls {
            o.check()?;
        }
        if !self.merges.contains_key(&id) {
            let m = match (self.set_arc, self.controls) {
                (Some(arc), Some(o)) => arc.merges_of_until(id, o)?,
                _ => self.set.merges_of(id)?,
            };
            self.merges.insert(id, m);
        }
        Ok(&self.merges[&id])
    }

    /// The key whose cumulative frontier covers commit `c` (normalized).
    fn key_of(&mut self, c: CommitRef) -> Result<(uuid::Uuid, usize)> {
        let i = self
            .merges(c.branch_id)?
            .partition_point(|m| m.seq <= c.seq);
        Ok((c.branch_id, i))
    }

    fn frontier(&mut self, c: CommitRef) -> Result<Frontier> {
        let key = self.key_of(c)?;
        let cum = self.cum(key)?;
        let mut f = (*cum).clone();
        bump(&mut f, c.branch_id, c.seq);
        Ok(f)
    }

    fn cum(&mut self, key: (uuid::Uuid, usize)) -> Result<Arc<Frontier>> {
        let mut stack = vec![key];
        let mut steps = 0u64;
        while let Some(&(b, i)) = stack.last() {
            steps += 1;
            if let Some(o) = self.controls
                && steps.is_multiple_of(256)
            {
                o.check()?;
            }
            if steps > 50_000_000 {
                return Err(Error::Corrupt(
                    "the merge records of the dataset's branches form a cycle".into(),
                ));
            }
            if self.memo.contains_key(&(b, i)) {
                stack.pop();
                continue;
            }
            if i == 0 {
                let from = match self.controls {
                    Some(o) => {
                        let t = crate::budgeted::Control::lock(o, &self.set.table)?;
                        self.set.start_of(&t, b)
                    }
                    None => {
                        let t = self.set.table.lock();
                        self.set.start_of(&t, b)
                    }
                };
                match from {
                    None => {
                        self.memo.insert((b, 0), Arc::new(Frontier::new()));
                        stack.pop();
                    }
                    Some(f) => {
                        let f = self.normalize(f)?;
                        let k = self.key_of(f)?;
                        match self.memo.get(&k) {
                            Some(cf) => {
                                let mut out = (**cf).clone();
                                bump(&mut out, f.branch_id, f.seq);
                                self.memo.insert((b, 0), Arc::new(out));
                                stack.pop();
                            }
                            None => stack.push(k),
                        }
                    }
                }
                continue;
            }
            let src_raw = self.merges(b)?[i - 1].source;
            let src = self.normalize(src_raw)?;
            let k = self.key_of(src)?;
            let prev = self.memo.get(&(b, i - 1)).cloned();
            let other = self.memo.get(&k).cloned();
            match (prev, other) {
                (Some(p), Some(o)) => {
                    let mut out = (*p).clone();
                    for (id, v) in o.iter() {
                        bump(&mut out, *id, *v);
                    }
                    bump(&mut out, src.branch_id, src.seq);
                    self.memo.insert((b, i), Arc::new(out));
                    stack.pop();
                }
                (p, o) => {
                    if p.is_none() {
                        stack.push((b, i - 1));
                    }
                    if o.is_none() {
                        stack.push(k);
                    }
                }
            }
        }
        Ok(self.memo[&key].clone())
    }
}

fn bump(f: &mut Frontier, id: uuid::Uuid, seq: u64) {
    let e = f.entry(id).or_insert(seq);
    *e = (*e).max(seq);
}

// ------------------------------------------------------------ store methods ------

/// A branch's store: the dataset's own store for `main`, an open branch store
/// otherwise.
pub enum BranchStore<'a> {
    Main(&'a Store),
    Other(Arc<Store>),
}

impl std::ops::Deref for BranchStore<'_> {
    type Target = Store;
    fn deref(&self) -> &Store {
        match self {
            BranchStore::Main(s) => s,
            BranchStore::Other(s) => s,
        }
    }
}

impl BranchStore<'_> {
    /// The branch store as an `Arc` (`None` for `main`).
    pub fn shared(&self) -> Option<Arc<Store>> {
        match self {
            BranchStore::Main(_) => None,
            BranchStore::Other(s) => Some(s.clone()),
        }
    }
}

/// Keeps the listed branch identities stable during operation-hold reconciliation.
pub struct ListedBranches {
    _table: Option<parking_lot::ArcMutexGuard<parking_lot::RawMutex, TableFile>>,
    _forks: Option<parking_lot::ArcRwLockWriteGuard<parking_lot::RawRwLock, ()>>,
}

impl Store {
    /// The name of this store's branch (`main` for a dataset's own store).
    pub fn branch_name(&self) -> String {
        match &self.branching.ident {
            Some(_) => self.branching.name.read().clone(),
            None => MAIN.to_string(),
        }
    }

    /// The current committed name and monotonic rename epoch of this store's branch,
    /// read atomically from the branch table. Returns `None` if this branch is no longer
    /// listed (deleted or retired) or if its owning dataset was closed. For `main`, returns
    /// `Some(("main", 0))`.
    pub fn branch_identity(&self) -> Option<(String, u64)> {
        if self.branching.ident.is_none() {
            return Some((MAIN.to_string(), 0));
        }
        let set = self.branching.set()?;
        let t = set.table.lock();
        let entry = t.by_id(self.dataset_id())?;
        let epoch = set
            .rename_epochs
            .read()
            .get(&self.dataset_id())
            .copied()
            .unwrap_or(0);
        Some((entry.name.clone(), epoch))
    }

    /// The id of this store's branch: the dataset id for `main`.
    pub fn branch_id(&self) -> uuid::Uuid {
        self.dataset_id()
    }

    /// The id of the dataset the store belongs to (for a branch store, the dataset
    /// whose branch it is; [`dataset_id`](Self::dataset_id) is then the branch id).
    pub fn owner_dataset_id(&self) -> uuid::Uuid {
        self.branching
            .ident
            .as_ref()
            .map_or(self.dataset_id(), |i| i.dataset_id)
    }

    /// Whether both handles belong to the same open dataset family. A separately
    /// opened copy can have the same persisted UUID without sharing the family.
    pub fn shares_family_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.family, &other.family)
    }

    /// Whether `snap` is a state of this store's own branch in this open dataset family.
    /// A snapshot of a separately opened copy is not, even when its persisted dataset
    /// and branch UUIDs and its commit number are the same as this store's.
    pub fn holds_state(&self, snap: &Snapshot) -> bool {
        snap.dataset_id == self.owner_dataset_id()
            && snap.branch_id == self.branch_id()
            && snap.origin_branch_id == self.branch_id()
            && snap
                .managed
                .as_ref()
                .is_some_and(|m| Arc::ptr_eq(m, &self.family.managed))
    }

    /// Whether this is a branch store (not a dataset's own store).
    pub fn is_branch(&self) -> bool {
        self.branching.ident.is_some()
    }

    /// The branch's ordinal (0 for `main`).
    pub fn branch_ordinal(&self) -> u16 {
        self.branching.ident.as_ref().map_or(0, |i| i.ordinal)
    }

    /// The commit a branch store started from (`None` for `main`).
    pub fn branch_from(&self) -> Option<CommitRef> {
        self.branching.ident.as_ref().map(|i| i.from)
    }

    /// Whether the branch refuses writes other than merges.
    pub fn branch_protected(&self) -> bool {
        self.branching.protected.load(Ordering::Relaxed)
    }

    /// Run `f` with this store's root directory while fenced against branch deletion or
    /// retirement. Returns `Ok(None)` without invoking `f` for in-memory stores, deleted
    /// or retired branches, or when the store root directory no longer exists.
    #[doc(hidden)]
    pub fn with_sidecar_write_fence<T>(
        &self,
        f: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(root) = self.root() else {
            return Ok(None);
        };
        let _fence = self.branching.sidecar_fence.read();
        if self.branching.deleted.load(Ordering::Acquire)
            || self.branching.retired.load(Ordering::Acquire)
        {
            return Ok(None);
        }
        if self.branching.ident.is_some() {
            let Some(set) = self.branching.set() else {
                return Ok(None);
            };
            let id = self.branch_id();
            if !set.table.lock().branches.iter().any(|b| b.id == id) {
                return Ok(None);
            }
        }
        if !root.is_dir() {
            return Ok(None);
        }
        f(root).map(Some)
    }

    /// Refuse writes to a deleted or retired branch regardless of commit kind.
    pub(crate) fn check_branch_writable(&self) -> Result<()> {
        if self.branching.deleted.load(Ordering::Acquire)
            || self.branching.retired.load(Ordering::Acquire)
        {
            return Err(branch::no_such_branch(&self.branch_name()));
        }
        Ok(())
    }

    /// `BranchProtected` for a commit of `kind` on a protected branch: merges, the
    /// embedding worker's commits and the views' commits pass, unless the branch has been deleted or
    /// retired.
    pub(crate) fn check_protected(&self, kind: CommitKind) -> Result<()> {
        self.check_branch_writable()?;
        if self.branch_protected()
            && !matches!(
                kind,
                CommitKind::Merge | CommitKind::Embed | CommitKind::View
            )
        {
            return Err(branch::protected(&self.branch_name()));
        }
        Ok(())
    }

    /// The merge record of commit `seq` of this store.
    pub(crate) fn merge_record(&self, seq: u64) -> Option<MergeRec> {
        self.branching.merges.lock().get(seq)
    }

    /// The branch set, if this is a dataset's own persistent store.
    pub(crate) fn owned_set(&self) -> Result<&Arc<BranchSet>> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        match &self.branching.set {
            SetRef::Owner(s) => Ok(s),
            SetRef::Member(_) => Err(branch::invalid_branch(
                "branch operations are made through the dataset's main store",
            )),
            SetRef::None => Err(BranchError::error(
                BranchErrorKind::Unsupported,
                "branches-unsupported",
                "branches need a persistent dataset",
            )),
        }
    }

    /// The branch set this store belongs to, if any.
    pub fn branch_set(&self) -> Option<Arc<BranchSet>> {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        self.branching.set()
    }

    /// Nonblocking/polled counterpart for controlled lifetime composition.
    #[doc(hidden)]
    pub fn try_branch_set(
        &self,
        options: &crate::guard::WriteOptions,
    ) -> Result<Option<Arc<BranchSet>>> {
        options.check()?;
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let set = match &self.branching.set {
            SetRef::None => None,
            SetRef::Owner(set) => Some(set.clone()),
            SetRef::Member(link) => link.upgrade_with(options)?,
        };
        options.check()?;
        Ok(set)
    }

    /// Clone an exact already resident listed branch, without opening any store.
    ///
    /// Main is not owned by the branch set and is never returned. This supplies
    /// ownership only, not read authority. Controlled callers must retain the
    /// actual main owner separately and revalidate authorization before use.
    pub fn try_resident_branch(
        &self,
        id: uuid::Uuid,
        options: &crate::guard::WriteOptions,
    ) -> Result<Option<Arc<Store>>> {
        options.check()?;
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let Some(set) = self.try_branch_set(options)? else {
            return Ok(None);
        };
        options.check()?;
        let _use = loop {
            options.check()?;
            match set.me.try_enter() {
                Ok(Some(permit)) => {
                    options.check()?;
                    break permit;
                }
                Ok(None) => return Ok(None),
                Err(Error::WriterBusy) if !options.no_wait => {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(error) => return Err(error),
            }
        };
        let table = crate::budgeted::Control::lock(options, &set.table)?;
        if table.by_id(id).is_none() {
            return Ok(None);
        }
        let stores = crate::budgeted::Control::lock(options, &set.stores)?;
        let store = stores
            .get(&id)
            .filter(|store| !store.branching.retired.load(Ordering::Acquire))
            .cloned();
        options.check()?;
        Ok(store)
    }

    /// Hold commit `commit` of this in-memory store, which a fork has just captured,
    /// so that it keeps its original configuration binding until the fork installs it
    /// as a branch base or fails. The fork fails with `410 history-gone` when the
    /// state already left this store's history after the capture, since its binding
    /// may have gone with it.
    fn hold_fork_base(&self, commit: &CommitInfo) -> Result<Option<ForkBaseHold>> {
        let Some(mem) = &self.mem_history else {
            return Ok(None);
        };
        let seq = commit.seq;
        let mut m = mem.lock();
        if !m.has_configurations() {
            return Ok(None);
        }
        // under the history lock, which a publication holds while it swaps the snapshot
        let live = self.snapshot();
        if live.commit != seq && !m.keeps(seq) {
            drop(m);
            return Err(self.mem_gone(seq, live.commit, None, Some(*commit)));
        }
        m.hold_fork_base(seq);
        Ok(Some(ForkBaseHold {
            history: mem.clone(),
            seq,
        }))
    }

    /// Put the holds that `set`'s table places on this store into its history state.
    pub(crate) fn install_branch_holds(&self, set: &BranchSet) {
        if let Some(mem) = &self.mem_history {
            let t = set.table.lock();
            let needed: HashSet<u64> = t
                .all()
                .filter_map(|e| e.base_hold)
                .filter(|b| b.branch_id == self.dataset_id())
                .map(|b| b.seq)
                .chain(self.branching.ident.as_ref().map(|i| i.from.seq))
                .collect();
            let bases = set.memory_bases.lock();
            let mut mem = mem.lock();
            let kept = bases
                .iter()
                .filter(|((id, seq), _)| *id == self.dataset_id() && needed.contains(seq))
                .map(|((_, seq), b)| (*seq, b.clone()))
                .collect();
            mem.set_branch_bases(kept);
            return;
        }
        let Some(h) = &self.history else { return };
        let (gens, pins) = set.holds_on(self.dataset_id());
        let mut h = h.lock();
        h.branch_gens = gens;
        h.branch_pins = pins;
    }

    /// The store of branch `name`: this store for `main`, the open branch store
    /// otherwise.
    pub fn branch(&self, name: &str) -> Result<BranchStore<'_>> {
        if name == MAIN {
            return Ok(BranchStore::Main(self));
        }
        let set = self.owned_set()?;
        let e = set.entry(name)?;
        Ok(BranchStore::Other(set.open_store(e.id)?))
    }

    /// Select a member that already exists with the identity from the family table.
    /// A cold member uses the usual exclusion and recovery, with creation disabled.
    #[doc(hidden)]
    pub fn branch_existing(&self, name: &str) -> Result<BranchStore<'_>> {
        self.branch_existing_with_id(name, self.branch_id_of(name)?)
    }

    /// Resolve only the exact listed member admitted by the caller.
    #[doc(hidden)]
    pub fn branch_existing_with_id(
        &self,
        name: &str,
        expected: uuid::Uuid,
    ) -> Result<BranchStore<'_>> {
        if name == MAIN && expected == self.dataset_id() {
            return Ok(BranchStore::Main(self));
        }
        let set = self.owned_set()?;
        let entry = set.entry(name)?;
        if entry.id != expected {
            return Err(branch::conflict(
                "branch-changed",
                format!("branch {name} changed before open"),
            ));
        }
        let branches_dir = set.root.join(BRANCHES_DIR);
        let root = set.branch_root(entry.id);
        super::require_real_dir(&branches_dir, BRANCHES_DIR)?;
        super::require_real_dir(&root, "branch directory")?;
        let mode = super::OpenMode::Existing(Some(entry.id));
        let store = set.open_store_with_mode(entry.id, mode)?;
        // A cached member may have come from the ordinary open path. Its process
        // lock is still held, so re-check path confinement, lock identity, root
        // metadata, CURRENT generation, and the immutable family descriptor.
        let lock = store
            ._lock
            .as_deref()
            .ok_or_else(|| Error::invalid("an existing branch requires a persistent store"))?;
        super::require_real_dir(&branches_dir, BRANCHES_DIR)?;
        super::require_real_dir(&root, "branch directory")?;
        super::verify_database_lock(&root, lock)?;
        super::check_existing_root(&root, Some(entry.id), true)?;
        require_family_branch_file(&root, set.dataset_id, &entry)?;
        Ok(BranchStore::Other(store))
    }

    /// The store of branch id `id`.
    pub(crate) fn branch_by_id(&self, id: uuid::Uuid) -> Result<BranchStore<'_>> {
        if id == self.dataset_id() {
            return Ok(BranchStore::Main(self));
        }
        let set = self.owned_set()?;
        if set.table.lock().any_by_id(id).is_none() {
            return Err(BranchError::error(
                BranchErrorKind::Gone,
                "merge-base-gone",
                format!("branch {id} was deleted"),
            ));
        }
        Ok(BranchStore::Other(set.open_store(id)?))
    }

    /// The store of branch `name` (`main` for the dataset itself), bounding table
    /// resolution and cold branch opens to `o`'s deadline and cancellation controls.
    pub fn branch_until(
        &self,
        name: &str,
        o: &crate::guard::WriteOptions,
    ) -> Result<BranchStore<'_>> {
        o.check()?;
        if name == MAIN {
            return Ok(BranchStore::Main(self));
        }
        let set = self.owned_set()?;
        let id = {
            let t = crate::budgeted::Control::lock(o, &set.table)?;
            t.by_name(name)
                .ok_or_else(|| branch::no_such_branch(name))?
                .id
        };
        let store = set.open_store_until(id, o)?;
        Ok(BranchStore::Other(store))
    }

    /// The store of listed branch `id` (`main` for the dataset id), bounding table
    /// resolution and cold branch opens to `o`'s deadline and cancellation controls.
    /// Returns `None` when `id` is not a listed branch.
    pub fn listed_branch_by_id_until(
        &self,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<Option<BranchStore<'_>>> {
        o.check()?;
        if id == self.dataset_id() {
            return Ok(Some(BranchStore::Main(self)));
        }
        let set = self.owned_set()?;
        if crate::budgeted::Control::lock(o, &set.table)?
            .by_id(id)
            .is_none()
        {
            return Ok(None);
        }
        let store = set.open_store_until(id, o)?;
        if crate::budgeted::Control::lock(o, &set.table)?
            .by_id(id)
            .is_none()
        {
            return Ok(None);
        }
        Ok(Some(BranchStore::Other(store)))
    }

    /// Open an upstream store whose history can still be selected through a listed
    /// branch, including an upstream that was retired when its name was removed.
    pub fn upstream_store(&self, id: uuid::Uuid) -> Result<BranchStore<'_>> {
        self.branch_by_id(id)
    }

    /// The id of branch `name`.
    pub fn branch_id_of(&self, name: &str) -> Result<uuid::Uuid> {
        if name == MAIN {
            return Ok(self.dataset_id());
        }
        Ok(self.owned_set()?.entry(name)?.id)
    }

    /// The id and the monotonic rename epoch of the branch that `name` lists now, read
    /// together from the branch table without opening the branch. The epoch tells a branch
    /// that was renamed away and back from one that kept its name. `main` has epoch 0.
    /// Call it on the dataset's own store.
    pub fn branch_incarnation(&self, name: &str) -> Result<(uuid::Uuid, u64)> {
        if name == MAIN {
            return Ok((self.dataset_id(), 0));
        }
        let set = self.owned_set()?;
        let t = set.table.lock();
        let id = t
            .by_name(name)
            .ok_or_else(|| branch::no_such_branch(name))?
            .id;
        let epoch = set.rename_epochs.read().get(&id).copied().unwrap_or(0);
        Ok((id, epoch))
    }

    /// Whether branch `name` refuses writes other than merges, read from the branch
    /// table without opening any branch store or taking any writer lock, so it also
    /// answers for a branch whose directory is missing. Waiting for the table honors
    /// `o`'s deadline and cancellation controls.
    pub fn branch_protected_until(
        &self,
        name: &str,
        o: &crate::guard::WriteOptions,
    ) -> Result<bool> {
        o.check()?;
        let set = self.owned_set()?;
        let t = crate::budgeted::Control::lock(o, &set.table)?;
        if name == MAIN {
            return Ok(t.main.protected);
        }
        t.by_name(name)
            .map(|e| e.protected)
            .ok_or_else(|| branch::no_such_branch(name))
    }

    /// The name of branch `name`'s nearest listed upstream branch, read from the
    /// branch table without opening any branch store or taking any writer lock (`None`
    /// for `main` or when no listed upstream remains).
    pub fn branch_upstream_name(&self, name: &str) -> Result<Option<String>> {
        if name == MAIN {
            return Ok(None);
        }
        let set = self.owned_set()?;
        let t = set.table.lock();
        let e = t
            .by_name(name)
            .ok_or_else(|| branch::no_such_branch(name))?;
        let Some(upstream_id) = set.upstream_in(&t, e.id) else {
            return Ok(None);
        };
        if upstream_id == set.dataset_id {
            return Ok(Some(MAIN.to_string()));
        }
        Ok(t.by_id(upstream_id).map(|u| u.name.clone()))
    }

    /// The ids of the listed branches, read from the branch table without taking any
    /// writer. Empty for a store without branches.
    pub fn listed_branch_ids(&self) -> Vec<uuid::Uuid> {
        let SetRef::Owner(set) = &self.branching.set else {
            return Vec::new();
        };
        set.table.lock().branches.iter().map(|b| b.id).collect()
    }

    /// The ids and current names of `main` and every listed branch, read from the
    /// branch table without opening any branch store or taking any writer lock.
    pub fn listed_branch_names(&self) -> HashMap<uuid::Uuid, String> {
        let mut names = HashMap::new();
        names.insert(self.owner_dataset_id(), MAIN.to_string());
        if let SetRef::Owner(set) = &self.branching.set {
            for b in &set.table.lock().branches {
                names.insert(b.id, b.name.clone());
            }
        }
        names
    }

    /// Enumerate the listed branch IDs under reconciliation's lock-wait policy.
    #[doc(hidden)]
    pub fn reconciliation_branch_ids(
        &self,
        options: &crate::guard::WriteOptions,
    ) -> Result<Vec<uuid::Uuid>> {
        let SetRef::Owner(set) = &self.branching.set else {
            return Ok(Vec::new());
        };
        let table = controlled_lock(&set.table, options)?;
        let mut ids = Vec::with_capacity(table.branches.len());
        for branch in &table.branches {
            options.check()?;
            ids.push(branch.id);
        }
        Ok(ids)
    }

    /// Read a listed branch or a reachable retired upstream for reconciliation. A
    /// no-wait scan uses only resident stores because reopening can do lengthy I/O.
    #[doc(hidden)]
    pub fn reconciliation_branch_store(
        &self,
        id: uuid::Uuid,
        options: &crate::guard::WriteOptions,
    ) -> Result<Option<Arc<Store>>> {
        options.check()?;
        if !options.no_wait {
            return self.upstream_store(id).map(|store| store.shared());
        }
        let set = self.owned_set()?;
        Ok(controlled_lock(&set.stores, options)?.get(&id).cloned())
    }

    /// Check that the listed branch identities still match a previous enumeration.
    /// Returns false if the branch table is busy, so this can be used under a source
    /// hold's publication lock without waiting for another dataset's branch table.
    pub fn matches_listed_branch_ids(&self, ids: &[uuid::Uuid]) -> bool {
        let SetRef::Owner(set) = &self.branching.set else {
            return ids.is_empty();
        };
        set.table.try_lock().is_some_and(|table| {
            table
                .branches
                .iter()
                .map(|branch| branch.id)
                .eq(ids.iter().copied())
        })
    }

    /// Keep the previously enumerated branches listed during a durable hold release.
    /// A busy branch table or a different list leaves the release unconfirmed.
    pub fn pin_listed_branch_ids(&self, ids: &[uuid::Uuid]) -> Option<ListedBranches> {
        let SetRef::Owner(set) = &self.branching.set else {
            return ids.is_empty().then_some(ListedBranches {
                _table: None,
                _forks: None,
            });
        };
        let forks = set.forks.try_write_arc()?;
        let table = set.table.try_lock_arc()?;
        table
            .branches
            .iter()
            .map(|branch| branch.id)
            .eq(ids.iter().copied())
            .then_some(ListedBranches {
                _table: Some(table),
                _forks: Some(forks),
            })
    }

    /// The current name of the listed branch whose identity is `id`, `main` for the
    /// dataset id, through the dataset's main store. `None` for a deleted, retired or
    /// unknown identity. Reads only the branch table, so no branch store is opened, and
    /// waits for the table under the cancellation, deadline and no-wait choice of
    /// `options`.
    pub fn listed_branch_name(
        &self,
        id: uuid::Uuid,
        options: &crate::guard::WriteOptions,
    ) -> Result<Option<String>> {
        options.check()?;
        if id == self.dataset_id() && !self.is_branch() {
            return Ok(Some(MAIN.to_string()));
        }
        let SetRef::Owner(set) = &self.branching.set else {
            return Ok(None);
        };
        let table = crate::budgeted::Control::lock(options, &set.table)?;
        for (n, entry) in table.branches.iter().enumerate() {
            if n % 1024 == 0 {
                options.check()?;
            }
            if entry.id == id {
                return Ok(Some(entry.name.clone()));
            }
        }
        Ok(None)
    }

    /// Whether `id` names `main`, a listed branch, a retired branch or a deleted branch
    /// whose starting point the table still records, of this store's dataset, waiting for
    /// the branch table under `preparation`'s controls.
    pub(crate) fn branch_known_prepared(
        &self,
        id: uuid::Uuid,
        preparation: &crate::access::Preparation,
    ) -> Result<bool> {
        preparation.check()?;
        if id == self.owner_dataset_id() {
            return Ok(true);
        }
        let Some(set) = self.branching.set() else {
            return Ok(false);
        };
        let table = preparation.lock(&set.table)?;
        for (n, entry) in table
            .branches
            .iter()
            .chain(&table.retired)
            .map(|e| e.id)
            .chain(table.deleted.iter().map(|d| d.id))
            .enumerate()
        {
            if n % 1024 == 0 {
                preparation.check()?;
            }
            if entry == id {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(test)]
    pub(crate) fn hold_branch_table_for_test(&self) -> parking_lot::MutexGuard<'_, impl Sized> {
        let SetRef::Owner(set) = &self.branching.set else {
            panic!("a main store with branches");
        };
        set.table.lock()
    }

    /// Take the branch table within `timeout`, or `None` when another thread holds it.
    #[cfg(test)]
    pub(crate) fn try_hold_branch_table_for_test(
        &self,
        timeout: std::time::Duration,
    ) -> Option<parking_lot::MutexGuard<'_, impl Sized>> {
        let SetRef::Owner(set) = &self.branching.set else {
            panic!("a main store with branches");
        };
        set.table.try_lock_for(timeout)
    }

    /// Fail with `no-such-branch` unless `branch` is a listed branch of this main.
    pub(super) fn listed_with<C: crate::budgeted::Control>(
        &self,
        branch: uuid::Uuid,
        limit: &C,
    ) -> Result<()> {
        let missing = || crate::branch::no_such_branch(&branch.to_string());
        let set = match &self.branching.set {
            SetRef::Owner(set) => set,
            _ => return Err(missing()),
        };
        let table = limit.lock(&set.table)?;
        for entry in table.branches.iter() {
            limit.check(0)?;
            if entry.id == branch {
                return Ok(());
            }
        }
        Err(missing())
    }

    /// The number of branches, `main` included.
    pub fn branch_count(&self) -> usize {
        match &self.branching.set {
            SetRef::Owner(s) => 1 + s.table.lock().branches.len(),
            _ => 1,
        }
    }

    /// Register a binding's logical caller while its worker holds this writer.
    /// The registration ends before the worker releases the writer, on unwind too.
    #[doc(hidden)]
    pub fn register_transaction_caller(&self, caller: std::thread::ThreadId) -> impl Drop + '_ {
        struct Registration<'a>(&'a Store, std::thread::ThreadId);
        impl Drop for Registration<'_> {
            fn drop(&mut self) {
                let pair = (self.0.branch_id(), self.1);
                let mut callers = self.0.family.transaction_callers.lock();
                if let Some(at) = callers.iter().position(|entry| *entry == pair) {
                    callers.swap_remove(at);
                }
            }
        }
        self.family
            .transaction_callers
            .lock()
            .push((self.branch_id(), caller));
        Registration(self, caller)
    }

    /// Refuse an operation that needs a caller-owned writer. Operations
    /// listing or cleaning up the family can depend on any branch.
    #[doc(hidden)]
    pub fn check_transaction_caller(&self, branch: Option<uuid::Uuid>) -> Result<()> {
        let caller = std::thread::current().id();
        if self
            .family
            .transaction_callers
            .lock()
            .iter()
            .any(|&(id, thread)| thread == caller && branch.is_none_or(|target| target == id))
        {
            return Err(Error::Conflict(
                "branch operation would wait for this caller's open transaction".into(),
            ));
        }
        Ok(())
    }

    /// Bindings that dispatch administration to another thread check both
    /// heads on the host thread, before waiting for a writer permit.
    #[doc(hidden)]
    pub fn check_branch_info_caller(&self, name: &str) -> Result<()> {
        let set = self.owned_set()?;
        self.check_branch_info_writers(set, name)
    }

    /// A binding that dispatches a fork to a worker must check inherited
    /// history on the caller thread. A timestamp can resolve before several
    /// forks, and branch info follows retired parents to a listed upstream.
    #[doc(hidden)]
    pub fn check_branch_create_caller(&self, name: &str, at: &At) -> Result<()> {
        let set = self.owned_set()?;
        let source = self.branch(name)?;
        self.check_branch_writer(set, source.branch_id())?;
        if name == MAIN || matches!(at, At::Head) {
            return Ok(());
        }
        // Probe the committed catalog without taking a writer. Creation itself
        // resolves the request again and reports any history or input errors.
        if let Err(error) =
            source.resolve_in_seq(at, source.snapshot().commit, &crate::budgeted::Unlimited)
            && let Some(parent) = branch::inherited_commit(&error)
        {
            // Follow every fork, including retired branches. Release the table
            // before each writer check and bound the walk on a corrupt cycle.
            let mut id = parent.branch_id;
            let mut seen = HashSet::new();
            while seen.insert(id) {
                self.check_branch_writer(set, id)?;
                let Some(from) = set.start_of(&set.table.lock(), id) else {
                    return Ok(());
                };
                id = from.branch_id;
            }
            return Err(Error::Corrupt("cycle in branch ancestry".into()));
        }
        Ok(())
    }

    /// Every branch, `main` first, then by name.
    pub fn branches(&self) -> Result<Vec<BranchInfo>> {
        self.branches_until(&Default::default())
    }

    /// Like [`branches`](Self::branches), honoring cancellation and deadline controls
    /// while waiting for branch writers, branch tables, and cold branch opens.
    pub fn branches_until(&self, o: &crate::guard::WriteOptions) -> Result<Vec<BranchInfo>> {
        o.check()?;
        self.check_transaction_caller(None)?;
        let set = self.owned_set()?;
        let mut names: Vec<String> = crate::budgeted::Control::lock(o, &set.table)?
            .branches
            .iter()
            .map(|e| e.name.clone())
            .collect();
        names.sort();
        let mut out = vec![self.branch_info_until(MAIN, o)?];
        for n in names {
            o.check()?;
            match self.branch_info_until(&n, o) {
                Ok(i) => out.push(i),
                Err(e) if matches!(&e, Error::Branch(b) if b.code == "no-such-branch") => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Like [`branches_until`](Self::branches_until), inspecting only non-`main` branches
    /// for which `keep(name, scratch)` returns `true` under the branch table before opening
    /// any branch store.
    pub fn branches_matching_until<F>(
        &self,
        o: &crate::guard::WriteOptions,
        mut keep: F,
    ) -> Result<Vec<BranchInfo>>
    where
        F: FnMut(&str, Option<&crate::branch::Scratch>) -> bool,
    {
        o.check()?;
        let set = self.owned_set()?;
        let mut names: Vec<String> = {
            let table = crate::budgeted::Control::lock(o, &set.table)?;
            let mut matched = Vec::new();
            for (i, e) in table.branches.iter().enumerate() {
                if i.is_multiple_of(1024) {
                    o.check()?;
                }
                if keep(&e.name, e.scratch.as_ref()) {
                    matched.push(e.name.clone());
                }
            }
            matched
        };
        names.sort();
        let mut out = Vec::with_capacity(names.len());
        for n in names {
            o.check()?;
            match self.branch_info_until(&n, o) {
                Ok(i) => out.push(i),
                Err(e) if matches!(&e, Error::Branch(b) if b.code == "no-such-branch") => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Refuse before a branch operation waits for this thread's own transaction,
    /// compaction, or admitted direct publication tail. Other threads retain the
    /// ordinary writer-mutex / drain serialization.
    pub(super) fn check_branch_writer(&self, set: &BranchSet, id: uuid::Uuid) -> Result<()> {
        self.check_transaction_caller(Some(id))?;
        let held = if id == self.dataset_id() {
            self.branching.publish_tails.owns_current_thread()
                || crate::sparql::extensions::owns_writer(self)
                || super::compaction::owns_compaction(self)
        } else {
            set.stores.lock().get(&id).is_some_and(|store| {
                store.branching.publish_tails.owns_current_thread()
                    || crate::sparql::extensions::owns_writer(store)
                    || super::compaction::owns_compaction(store)
            })
        };
        if held {
            return Err(Error::Conflict(
                "branch operation would wait for this thread's open write transaction".into(),
            ));
        }
        Ok(())
    }

    fn check_branch_writer_until(
        &self,
        set: &BranchSet,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<()> {
        self.check_transaction_caller(Some(id))?;
        let held = if id == self.dataset_id() {
            self.branching.publish_tails.owns_current_thread()
                || crate::sparql::extensions::owns_writer(self)
                || super::compaction::owns_compaction(self)
        } else {
            crate::budgeted::Control::lock(o, &set.stores)?
                .get(&id)
                .is_some_and(|store| {
                    store.branching.publish_tails.owns_current_thread()
                        || crate::sparql::extensions::owns_writer(store)
                        || super::compaction::owns_compaction(store)
                })
        };
        if held {
            return Err(Error::Conflict(
                "branch operation would wait for this thread's open write transaction".into(),
            ));
        }
        Ok(())
    }

    /// BranchInfo reads both the branch and upstream heads. Metadata setters must
    /// check these dependencies before persisting, rather than partially succeeding
    /// and then refusing while constructing their return value.
    fn check_branch_info_writers(&self, set: &BranchSet, name: &str) -> Result<()> {
        if name == MAIN {
            return self.check_branch_writer(set, self.dataset_id());
        }
        let entry = set.entry(name)?;
        if set.broken.lock().contains(&entry.id) {
            return Ok(());
        }
        self.check_branch_writer(set, entry.id)?;
        if let Some(upstream) = set.upstream_of(entry.id) {
            self.check_branch_writer(set, upstream)?;
        }
        Ok(())
    }

    fn check_branch_info_writers_until(
        &self,
        set: &BranchSet,
        name: &str,
        o: &crate::guard::WriteOptions,
    ) -> Result<()> {
        if name == MAIN {
            return self.check_branch_writer_until(set, self.dataset_id(), o);
        }
        let entry = set.entry_until(name, o)?;
        if crate::budgeted::Control::lock(o, &set.broken)?.contains(&entry.id) {
            return Ok(());
        }
        self.check_branch_writer_until(set, entry.id, o)?;
        if let Some(upstream) = set.upstream_of_until(entry.id, o)? {
            self.check_branch_writer_until(set, upstream, o)?;
        }
        Ok(())
    }

    /// One branch. Refuses with a conflict if its head or its upstream's head
    /// needs a write transaction held by this thread.
    pub fn branch_info(&self, name: &str) -> Result<BranchInfo> {
        self.branch_info_until(name, &Default::default())
    }

    /// Like [`branch_info`](Self::branch_info), honoring cancellation and deadline
    /// controls while waiting for branch writers, branch tables, and cold branch opens.
    pub fn branch_info_until(
        &self,
        name: &str,
        o: &crate::guard::WriteOptions,
    ) -> Result<BranchInfo> {
        o.check()?;
        let set = self.owned_set()?;
        self.check_branch_info_writers_until(set, name, o)?;
        if name == MAIN {
            // Copy the table's fields and release it before the writer, catalog and
            // disk reads below: the history collector takes the writer and then the
            // table, so waiting for the writer under the table can deadlock with it.
            let (protected, note, change_requests) = {
                let t = crate::budgeted::Control::lock(o, &set.table)?;
                (
                    t.main.protected,
                    t.main.note.clone(),
                    t.main.change_requests,
                )
            };
            self.failpoint("branch-info-main-captured");
            let created_ms = commit::read_dataset_created(self.root.as_deref())
                .unwrap_or_else(|| self.catalog.lock().first().map_or(0, |c| c.timestamp_ms));
            return Ok(BranchInfo {
                name: MAIN.into(),
                id: self.dataset_id(),
                ordinal: 0,
                head: Some(self.head_commit_until(o)?),
                from: None,
                upstream: None,
                merge_base: None,
                ahead: 0,
                behind: 0,
                protected,
                change_requests,
                note,
                created_ms,
                storage: BranchStorage {
                    linked: false,
                    own_bytes: self.root.as_ref().map_or(0, |r| {
                        dir_size(r).saturating_sub(dir_size(&r.join(BRANCHES_DIR)))
                    }),
                    held_bytes: 0,
                    generation: self.snapshot().generation.name.clone(),
                },
                broken: false,
                scratch: None,
            });
        }
        let e = set.entry_until(name, o)?;
        let upstream_id = set.upstream_of_until(e.id, o)?;
        let upstream_name = match upstream_id {
            Some(u) => set.name_of_until(u, o)?,
            None => None,
        };
        let created_ms = commit::parse_rfc3339_ms(&e.created).unwrap_or(0);
        let mut info = BranchInfo {
            name: e.name.clone(),
            id: e.id,
            ordinal: e.ordinal,
            head: None,
            from: Some(set.named_until(e.from.into(), o)?),
            upstream: upstream_name.clone(),
            merge_base: None,
            ahead: 0,
            behind: 0,
            protected: e.protected,
            change_requests: e.change_requests,
            note: e.note.clone(),
            created_ms,
            storage: BranchStorage {
                linked: !e.holds.is_empty(),
                own_bytes: if set.memory {
                    0
                } else {
                    dir_size(&set.branch_root(e.id))
                },
                held_bytes: 0,
                generation: String::new(),
            },
            broken: crate::budgeted::Control::lock(o, &set.broken)?.contains(&e.id),
            scratch: e.scratch.clone(),
        };
        if info.broken {
            return Ok(info);
        }
        let store = set.open_store_until(e.id, o)?;
        let head = store.head_commit_until(o)?;
        info.head = Some(head);
        info.storage.generation = store.snapshot().generation.name.clone();
        info.storage.held_bytes = e
            .holds
            .iter()
            .map(|h| {
                let dir = if h.branch_id == self.dataset_id() {
                    self.root.as_ref().map(|r| r.join(&h.generation))
                } else {
                    Some(set.branch_root(h.branch_id).join(&h.generation))
                };
                let current = dir.as_ref().and_then(|d| d.parent()).and_then(|p| {
                    std::fs::read_to_string(p.join("CURRENT"))
                        .ok()
                        .map(|c| c.trim().to_string())
                });
                if current.as_deref() == Some(h.generation.as_str()) {
                    0
                } else {
                    dir.map_or(0, |d| dir_size(&d))
                }
            })
            .sum();
        // relative to the upstream, if it still exists
        if let Some(up) = &upstream_name {
            let up_head = self.branch_until(up, o)?.head_commit_until(o)?.seq;
            let me = CommitRef {
                branch_id: e.id,
                seq: head.seq,
            };
            let them = CommitRef {
                branch_id: upstream_id.unwrap_or(e.from.branch_id),
                seq: up_head,
            };
            let f = set.frontiers_until(&[me, them], o)?;
            info.ahead = set.ahead_until(&f[0], &f[1], o)?;
            info.behind = set.ahead_until(&f[1], &f[0], o)?;
            info.merge_base = set
                .merge_bases_until(me, them, o)?
                .first()
                .map(|c| set.named_until(*c, o))
                .transpose()?;
        }
        Ok(info)
    }

    /// The bytes of this store's own directory: a branch's, or for `main` the
    /// dataset's less its branches.
    pub fn branch_own_bytes(&self) -> u64 {
        match (&self.root, &self.branching.ident) {
            (Some(r), Some(_)) => dir_size(r),
            (Some(r), None) => dir_size(r).saturating_sub(dir_size(&r.join(BRANCHES_DIR))),
            _ => 0,
        }
    }

    /// The bytes the dataset keeps on disk only for its branches: generations that are
    /// no longer current where they were built and that a branch's link still reads,
    /// and the directories of retired branches (0 without branches).
    pub fn branch_held_bytes(&self) -> u64 {
        let Ok(set) = self.owned_set() else { return 0 };
        if set.memory {
            return 0;
        }
        let t = set.table.lock().clone();
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        for e in t.all() {
            for h in &e.holds {
                let dir = if h.branch_id == set.dataset_id {
                    set.root.join(&h.generation)
                } else {
                    set.branch_root(h.branch_id).join(&h.generation)
                };
                let current = dir.parent().and_then(|p| {
                    std::fs::read_to_string(p.join("CURRENT"))
                        .ok()
                        .map(|c| c.trim().to_string())
                });
                if current.as_deref() != Some(h.generation.as_str()) {
                    dirs.insert(dir);
                }
            }
        }
        for r in &t.retired {
            dirs.insert(set.branch_root(r.id));
        }
        // a held generation inside a retired branch's directory counts once
        let retired: Vec<PathBuf> = t.retired.iter().map(|r| set.branch_root(r.id)).collect();
        dirs.iter()
            .filter(|d| !retired.iter().any(|r| d.starts_with(r) && *d != r))
            .map(|d| dir_size(d))
            .sum()
    }

    /// Change a branch's protection (any branch, `main` included). A branch that
    /// requires gate suites stays protected until its requirement is removed, since its
    /// gate checks merges only.
    pub fn set_branch_protected(&self, name: &str, on: bool) -> Result<BranchInfo> {
        self.set_branch_protected_checked(name, None, on)
    }

    fn set_branch_protected_checked(
        &self,
        name: &str,
        expected_id: Option<uuid::Uuid>,
        on: bool,
    ) -> Result<BranchInfo> {
        self.try_update_entry(name, |m, e| {
            let (id, protected, suites, requests) = match e {
                Some(e) => (
                    e.id,
                    &mut e.protected,
                    &e.required_suites,
                    e.change_requests,
                ),
                None => (
                    self.dataset_id(),
                    &mut m.protected,
                    &m.required_suites,
                    m.change_requests,
                ),
            };
            if let Some(want) = expected_id
                && id != want
            {
                return Err(branch::conflict(
                    "branch-changed",
                    format!("branch {name} changed before update; check it and retry"),
                ));
            }
            if !on && requests {
                return Err(branch::conflict(
                    "change-requests-required",
                    format!(
                        "branch {name} takes merges through change requests; remove the \
                         requirement before removing its protection"
                    ),
                ));
            }
            if !on && !suites.is_empty() {
                return Err(branch::conflict(
                    "gate-suites-required",
                    format!(
                        "branch {name} requires gate suites; remove the requirement before \
                         removing its protection"
                    ),
                ));
            }
            *protected = on;
            Ok(())
        })?;
        self.branch_info(name)
    }

    /// The gate suites that merges into branch `name` must pass (spec C31).
    pub fn required_suites(&self, name: &str) -> Result<Vec<RequiredSuite>> {
        let set = self.owned_set()?;
        if name != MAIN {
            set.entry(name)?;
        }
        Ok(set.required_suites_for(name))
    }

    /// Set the gate suites that merges into branch `name` must pass (spec C31, roadmap
    /// item 1136), each pinned to its revision. The branch must be protected, so that
    /// every change reaches it through a gated merge. An empty list removes the
    /// requirement. The caller computes each revision from the suite as the branch holds
    /// it and authorizes the change, which needs the same right as an override.
    pub fn set_required_suites(
        &self,
        name: &str,
        suites: &[RequiredSuite],
    ) -> Result<Vec<RequiredSuite>> {
        let suites = suites.to_vec();
        self.set_required_suites_with(name, &Default::default(), |_| Ok(suites))
    }

    /// [`set_required_suites`](Self::set_required_suites) with the list that `f`
    /// computes from the branch's head. The branch's writer lock is held from before
    /// `f` runs until the table is saved, so the list is pinned on the head that later
    /// merges start from, a merge that read the old requirement under that lock
    /// publishes before this returns, and every merge after it reads the new one. The
    /// wait for the lock stops when `o` is cancelled or past its deadline.
    pub fn set_required_suites_with(
        &self,
        name: &str,
        o: &crate::guard::WriteOptions,
        f: impl FnOnce(&Snapshot) -> Result<Vec<RequiredSuite>>,
    ) -> Result<Vec<RequiredSuite>> {
        let set = self.owned_set()?;
        self.check_branch_info_writers(set, name)?;
        let tgt = self.branch(name)?;
        // the family permit, then the branch's writer, then the table
        let held = tgt.lock_writer(o)?;
        let suites = f(&tgt.snapshot())?;
        check_required_suites(&suites)?;
        let id = tgt.dataset_id();
        self.update_entry_in(set, name, |m, e| {
            // Re-check cancellation and deadline after acquiring the branch-table lock
            // and before publishing the updated requirements.
            o.check()?;
            // The entry is the one whose writer is held: a branch deleted or renamed and
            // another listed under the name meanwhile keeps its own requirement.
            if e.as_ref().is_some_and(|e| e.id != id) {
                return Err(Error::PreconditionFailed(format!(
                    "branch {name} was replaced while its gate suites were set; read it \
                     and retry"
                )));
            }
            let (protected, list) = match e {
                Some(e) => (e.protected, &mut e.required_suites),
                None => (m.protected, &mut m.required_suites),
            };
            if !suites.is_empty() && !protected {
                return Err(branch::conflict(
                    "branch-not-protected",
                    format!(
                        "branch {name} is not protected; protect it before requiring gate \
                         suites, so that every change reaches it through a gated merge"
                    ),
                ));
            }
            *list = suites.clone();
            Ok(())
        })?;
        drop(held);
        Ok(suites)
    }

    /// The name of the listed branch whose id is `id` (the dataset id for `main`).
    pub fn branch_name_of(&self, id: uuid::Uuid) -> Result<Option<String>> {
        if id == self.dataset_id() {
            return Ok(Some(MAIN.to_string()));
        }
        let set = self.owned_set()?;
        Ok(set.table.lock().by_id(id).map(|e| e.name.clone()))
    }

    /// Like [`branch_name_of`](Self::branch_name_of), bounding the branch-table wait to
    /// `o`'s deadline and cancellation controls.
    pub fn branch_name_of_until(
        &self,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<Option<String>> {
        o.check()?;
        if id == self.dataset_id() {
            return Ok(Some(MAIN.to_string()));
        }
        let set = self.owned_set()?;
        let t = crate::budgeted::Control::lock(o, &set.table)?;
        Ok(t.by_id(id).map(|e| e.name.clone()))
    }

    /// The current name of listed branch `id`, or its final name at deletion from core's
    /// retired entries and tombstones (`main` for the dataset id). Returns `None` only
    /// when `id` is unknown to this dataset's branch table.
    pub fn branch_last_name_of(&self, id: uuid::Uuid) -> Result<Option<String>> {
        self.branch_last_name_of_until(id, &crate::guard::WriteOptions::default())
    }

    /// Like [`branch_last_name_of`](Self::branch_last_name_of), bounding the branch-table
    /// wait to `o`'s deadline and cancellation controls.
    pub fn branch_last_name_of_until(
        &self,
        id: uuid::Uuid,
        o: &crate::guard::WriteOptions,
    ) -> Result<Option<String>> {
        o.check()?;
        if id == self.dataset_id() {
            return Ok(Some(MAIN.to_string()));
        }
        let set = self.owned_set()?;
        let t = crate::budgeted::Control::lock(o, &set.table)?;
        if let Some(e) = t.by_id(id) {
            return Ok(Some(e.name.clone()));
        }
        if let Some(e) = t.retired.iter().find(|e| e.id == id) {
            return Ok(Some(e.name.clone()));
        }
        Ok(t.deleted
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.name.clone()))
    }

    /// Normalize a batch of commit references against the dataset's branch table in one
    /// lock acquisition, mapping inherited commits to the branch that made them.
    pub fn normalize_commits(&self, commits: &[CommitRef]) -> Result<Vec<CommitRef>> {
        let set = self.owned_set()?;
        if commits.is_empty() {
            return Ok(Vec::new());
        }
        let table = set.table.lock();
        let mut from_by_id: HashMap<uuid::Uuid, CommitRef> = HashMap::with_capacity(
            table.branches.len() + table.retired.len() + table.deleted.len(),
        );
        for d in &table.deleted {
            from_by_id.insert(d.id, d.from.into());
        }
        for e in &table.retired {
            from_by_id.insert(e.id, e.from.into());
        }
        for e in &table.branches {
            from_by_id.insert(e.id, e.from.into());
        }
        let mut out = Vec::with_capacity(commits.len());
        for &(mut c) in commits {
            for _ in 0..1024 {
                if c.branch_id == set.dataset_id {
                    break;
                }
                match from_by_id.get(&c.branch_id).copied() {
                    Some(from) if c.seq <= from.seq => c.branch_id = from.branch_id,
                    _ => break,
                }
            }
            out.push(c);
        }
        Ok(out)
    }

    /// Merge commit sequence numbers on `target_id` up to `at_seq` whose direct merged
    /// source commit equals `source` after normalization. When `after_seq` is `Some(t0)`
    /// and `exact_next` is `true`, only commit `t0 + 1` (the slot bound by
    /// `expect.target = t0`) is considered. When `exact_next` is `false`, any commit
    /// strictly after `t0` (`seq > t0`) up to `at_seq` is considered for legacy intents
    /// written before slot binding was enforced.
    pub fn merge_commits_of(
        &self,
        target_id: uuid::Uuid,
        at_seq: u64,
        source: CommitRef,
        after_seq: Option<u64>,
        exact_next: bool,
    ) -> Result<Vec<u64>> {
        #[cfg(any(test, feature = "failpoints"))]
        self.merge_history_reads.fetch_add(1, Ordering::SeqCst);
        let set = self.owned_set()?;
        let want = set.normalize(source);
        set.ensure_merges_open(target_id)?;
        let merges = set.merges.read();
        let Some(recs) = merges.get(&target_id) else {
            return Ok(Vec::new());
        };
        Ok(recs
            .iter()
            .filter(|m| {
                m.seq <= at_seq
                    && after_seq.is_none_or(|prev| {
                        if exact_next {
                            Some(m.seq) == prev.checked_add(1)
                        } else {
                            m.seq > prev
                        }
                    })
                    && m.source == want
            })
            .map(|m| m.seq)
            .collect())
    }

    /// Reset the test-only counter of [`Store::merge_commits_of`] calls on this store.
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn reset_merge_history_reads(&self) {
        self.merge_history_reads.store(0, Ordering::SeqCst);
    }

    /// Number of [`Store::merge_commits_of`] calls made on this store since creation or
    /// the last [`Store::reset_merge_history_reads`] call.
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn merge_history_reads(&self) -> usize {
        self.merge_history_reads.load(Ordering::SeqCst)
    }

    /// Whether commit `(branch_id, at_seq)` descends from `ancestor`, covering listed,
    /// retired and deleted branches through the branch set's frontier.
    pub fn descends_from(
        &self,
        branch_id: uuid::Uuid,
        at_seq: u64,
        ancestor: CommitRef,
    ) -> Result<bool> {
        let set = self.owned_set()?;
        let head = CommitRef {
            branch_id,
            seq: at_seq,
        };
        let frontier = set
            .frontiers(&[head])?
            .into_iter()
            .next()
            .unwrap_or_default();
        let anc = set.normalize(ancestor);
        Ok(frontier.get(&anc.branch_id).is_some_and(|v| *v >= anc.seq))
    }

    /// Whether merges into branch `name` need an approved change request (spec U12,
    /// roadmap item 627).
    pub fn change_requests(&self, name: &str) -> Result<bool> {
        let set = self.owned_set()?;
        if name == MAIN {
            return Ok(set.table.lock().main.change_requests);
        }
        Ok(set.entry(name)?.change_requests)
    }

    /// Require, or stop requiring, an approved change request on every merge into
    /// branch `name` (spec U12, roadmap item 627). A merge into such a branch refuses
    /// with `change-request-required` unless its options carry a
    /// [`MergeApproval`](crate::branch::MergeApproval) bound to the source and target
    /// it merges, so every surface that merges (HTTP, MCP, the CLI and the bindings)
    /// fails closed. The branch must be protected, so that every change reaches it
    /// through a merge, and it stays protected while the requirement holds. The
    /// branch's writer lock is held while the table changes, so a merge that read the
    /// old requirement under that lock publishes before this returns. `id`, when given,
    /// is the branch incarnation the caller saw: a branch deleted and listed again under
    /// the name refuses with `precondition-failed`. The caller authorizes the change.
    pub fn set_change_requests(
        &self,
        name: &str,
        on: bool,
        id: Option<uuid::Uuid>,
        o: &crate::guard::WriteOptions,
    ) -> Result<bool> {
        let set = self.owned_set()?;
        self.check_branch_info_writers(set, name)?;
        let tgt = self.branch(name)?;
        let held = tgt.lock_writer(o)?;
        let incarnation = tgt.dataset_id();
        if id.is_some_and(|i| i != incarnation) {
            return Err(Error::PreconditionFailed(format!(
                "branch {name} is not the branch that was read; read it and retry"
            )));
        }
        self.update_entry_in(set, name, |m, e| {
            if e.as_ref().is_some_and(|e| e.id != incarnation) {
                return Err(Error::PreconditionFailed(format!(
                    "branch {name} was replaced while its change-request requirement was \
                     set; read it and retry"
                )));
            }
            let (protected, flag) = match e {
                Some(e) => (e.protected, &mut e.change_requests),
                None => (m.protected, &mut m.change_requests),
            };
            if on && !protected {
                return Err(branch::conflict(
                    "branch-not-protected",
                    format!(
                        "branch {name} is not protected; protect it before requiring change \
                         requests, so that every change reaches it through a merge"
                    ),
                ));
            }
            *flag = on;
            Ok(())
        })?;
        drop(held);
        Ok(on)
    }

    /// The predicates whose cells never conflict in this dataset's merges: both sides'
    /// changes to them are kept, as with the quad scope.
    pub fn merge_exempt(&self) -> Result<Vec<NamedNode>> {
        Ok(self.owned_set()?.exempt())
    }

    /// Set the predicates exempt from conflicts in this dataset's merges (empty: none).
    pub fn set_merge_exempt(&self, predicates: &[NamedNode]) -> Result<Vec<NamedNode>> {
        let _family = self.shared_family(&Default::default())?;
        if predicates.len() > 1024 {
            return Err(branch::invalid_merge("at most 1024 exempt predicates"));
        }
        let set = self.owned_set()?;
        let mut t = set.table.lock();
        let mut next = t.clone();
        next.exempt = predicates.iter().map(|p| p.as_str().to_string()).collect();
        next.exempt.sort();
        next.exempt.dedup();
        set.save(&next)?;
        *t = next;
        drop(t);
        Ok(set.exempt())
    }

    /// Change a branch's note (`None` removes it). Refuses before changing it if
    /// constructing the returned info would wait for this thread's transaction.
    pub fn set_branch_note(&self, name: &str, note: Option<String>) -> Result<BranchInfo> {
        if note.as_ref().is_some_and(|n| n.len() > 1024) {
            return Err(branch::invalid_branch("the note is longer than 1024 bytes"));
        }
        self.update_entry(name, |m, e| match e {
            Some(e) => e.note = note.clone(),
            None => m.note = note.clone(),
        })?;
        self.branch_info(name)
    }

    /// Mark a branch as a scratch branch, or clear the mark (`None`). `main` is never
    /// a scratch branch.
    pub fn set_branch_scratch(
        &self,
        name: &str,
        scratch: Option<branch::Scratch>,
    ) -> Result<BranchInfo> {
        if name == MAIN {
            return Err(branch::invalid_branch("main cannot be a scratch branch"));
        }
        {
            let _gate = self.owned_set()?.metadata_publish_gate.write();
            self.update_entry(name, |_, e| {
                if let Some(e) = e {
                    e.scratch = scratch.clone();
                }
            })?;
        }
        self.branch_info(name)
    }

    /// The live scratch mark of branch `id` (`Ok(None)` when no live branch has `id`).
    /// Takes only the branch table lock, so it is safe to call from a target writer's
    /// `before_publish` hook.
    pub fn branch_scratch_by_id(&self, id: uuid::Uuid) -> Result<Option<Option<branch::Scratch>>> {
        Ok(self
            .branch_name_and_scratch_by_id(id)?
            .map(|(_, scratch)| scratch))
    }

    /// The live branch name and scratch mark of branch `id` (`Ok(None)` when no live
    /// branch has `id`). For `main` (`id == self.dataset_id`), returns `Ok(Some(("main", None)))`.
    /// Takes only the branch table lock, so it is safe to call from a target writer's
    /// `before_publish` hook (under `metadata_publish_gate.read()`).
    pub fn branch_name_and_scratch_by_id(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<(String, Option<branch::Scratch>)>> {
        if id == self.dataset_id() {
            return Ok(Some((MAIN.to_string(), None)));
        }
        let set = self.owned_set()?;
        let t = set.table.lock();
        Ok(t.by_id(id).map(|e| (e.name.clone(), e.scratch.clone())))
    }

    /// Update the scratch mark (and optionally the note) of branch `name` atomically
    /// under `metadata_publish_gate` and the branch table lock, only while `name` still
    /// resolves to `expected_id`.
    pub fn update_branch_scratch_id(
        &self,
        name: &str,
        expected_id: uuid::Uuid,
        note: Option<Option<String>>,
        f: impl Fn(&mut Option<branch::Scratch>) -> Result<()>,
    ) -> Result<BranchInfo> {
        if name == MAIN {
            return Err(branch::invalid_branch("main cannot be a scratch branch"));
        }
        if let Some(Some(n)) = &note
            && n.len() > 1024
        {
            return Err(branch::invalid_branch("the note is longer than 1024 bytes"));
        }
        {
            let _gate = self.owned_set()?.metadata_publish_gate.write();
            self.try_update_entry(name, |_, e| {
                let e = e.ok_or_else(|| branch::no_such_branch(name))?;
                if e.id != expected_id {
                    return Err(branch::conflict(
                        "branch-changed",
                        format!("branch {name} changed before update; check it and retry"),
                    ));
                }
                f(&mut e.scratch)?;
                if let Some(n) = &note {
                    e.note = n.clone();
                }
                Ok(())
            })?;
        }
        self.branch_info(name)
    }

    /// Change the note of branch `name`, refusing if `name` no longer resolves to
    /// `expected_id`.
    pub fn set_branch_note_id(
        &self,
        name: &str,
        expected_id: uuid::Uuid,
        note: Option<String>,
    ) -> Result<BranchInfo> {
        if note.as_ref().is_some_and(|n| n.len() > 1024) {
            return Err(branch::invalid_branch("the note is longer than 1024 bytes"));
        }
        self.try_update_entry(name, |m, e| match e {
            Some(e) => {
                if e.id != expected_id {
                    return Err(branch::conflict(
                        "branch-changed",
                        format!("branch {name} changed before update; check it and retry"),
                    ));
                }
                e.note = note.clone();
                Ok(())
            }
            None => {
                if self.dataset_id() != expected_id {
                    return Err(branch::conflict(
                        "branch-changed",
                        format!("branch {name} changed before update; check it and retry"),
                    ));
                }
                m.note = note.clone();
                Ok(())
            }
        })?;
        self.branch_info(name)
    }

    /// Change `protected` on branch `name`, refusing if `name` no longer resolves to
    /// `expected_id`.
    pub fn set_branch_protected_id(
        &self,
        name: &str,
        expected_id: uuid::Uuid,
        on: bool,
    ) -> Result<BranchInfo> {
        self.set_branch_protected_checked(name, Some(expected_id), on)
    }

    fn update_entry(
        &self,
        name: &str,
        f: impl Fn(&mut MainEntry, Option<&mut Entry>),
    ) -> Result<()> {
        self.try_update_entry(name, |m, e| {
            f(m, e);
            Ok(())
        })
    }

    /// [`update_entry`](Self::update_entry) with a change that can refuse under the
    /// table lock, which leaves the table as it was.
    fn try_update_entry(
        &self,
        name: &str,
        f: impl Fn(&mut MainEntry, Option<&mut Entry>) -> Result<()>,
    ) -> Result<()> {
        let _family = self.shared_family(&Default::default())?;
        let set = self.owned_set()?;
        self.check_branch_info_writers(set, name)?;
        self.update_entry_in(set, name, f)
    }

    /// The table change of [`try_update_entry`](Self::try_update_entry), for a caller
    /// that holds the family permit already (through a branch's writer lock, say).
    fn update_entry_in(
        &self,
        set: &BranchSet,
        name: &str,
        f: impl Fn(&mut MainEntry, Option<&mut Entry>) -> Result<()>,
    ) -> Result<()> {
        let mut t = set.table.lock();
        let mut next = t.clone();
        if name == MAIN {
            f(&mut next.main, None)?;
        } else {
            let mut main = next.main.clone();
            let e = next
                .branches
                .iter_mut()
                .find(|e| e.name == name)
                .ok_or_else(|| branch::no_such_branch(name))?;
            f(&mut main, Some(e))?;
        }
        set.save(&next)?;
        *t = next;
        let protected_main = t.main.protected;
        let by_id: HashMap<uuid::Uuid, bool> =
            t.branches.iter().map(|e| (e.id, e.protected)).collect();
        drop(t);
        self.branching
            .protected
            .store(protected_main, Ordering::Relaxed);
        for s in set.open_stores() {
            if let Some(p) = by_id.get(&s.dataset_id()) {
                s.branching.protected.store(*p, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// Create branch `name` from a commit of another branch. The new branch shares the
    /// index files of the generation that holds the commit, so this writes a few
    /// kilobytes whatever the dataset's size. When the link would chain more than
    /// [`StoreOptions::max_branch_depth`] log segments, the branch's index is built
    /// instead.
    pub fn create_branch(&self, name: &str, o: &BranchOptions) -> Result<BranchInfo> {
        self.create_branch_with_memory_init(name, o, |_, _| Ok(|| {}))
    }

    /// Prepare a facade handle for a memory branch before publishing the store.
    /// The initializer receives the nearest listed upstream and the private new store.
    /// Its infallible completion publishes the handle once the table contains it.
    #[doc(hidden)]
    pub fn create_branch_with_memory_init<F: FnOnce()>(
        &self,
        name: &str,
        o: &BranchOptions,
        prepare: impl FnOnce(&Store, Arc<Store>) -> Result<F>,
    ) -> Result<BranchInfo> {
        self.create_branch_checked(name, o, prepare, false)
    }

    /// [`create_branch_with_memory_init`](Self::create_branch_with_memory_init) for a
    /// `git/<remote>/<ref>` tracking branch, the names that ordinary creation and renames
    /// refuse. Only the Git importer calls it (F25 Phase 3).
    #[doc(hidden)]
    pub fn create_git_tracking_branch_with_memory_init<F: FnOnce()>(
        &self,
        name: &str,
        o: &BranchOptions,
        prepare: impl FnOnce(&Store, Arc<Store>) -> Result<F>,
    ) -> Result<BranchInfo> {
        self.create_branch_checked(name, o, prepare, true)
    }

    fn create_branch_checked<F: FnOnce()>(
        &self,
        name: &str,
        o: &BranchOptions,
        prepare: impl FnOnce(&Store, Arc<Store>) -> Result<F>,
        tracking: bool,
    ) -> Result<BranchInfo> {
        let _family = self.shared_family(&Default::default())?;
        branch::check_name(name, tracking)?;
        if o.note.as_ref().is_some_and(|n| n.len() > 1024) {
            return Err(branch::invalid_branch("the note is longer than 1024 bytes"));
        }
        let set = self.owned_set()?.clone();
        let _fork = set.forks.read();
        if set.memory {
            return self.create_memory_branch(name, o, &set, prepare);
        }
        let root = set.root.clone();
        {
            let t = set.table.lock();
            if t.by_name(name).is_some() {
                return Err(branch::conflict(
                    "branch-exists",
                    format!("branch {name} exists"),
                ));
            }
            if 1 + t.branches.len() >= self.opts.max_branches {
                return Err(branch::conflict(
                    "branch-limit",
                    format!(
                        "the dataset has {} branches, the most allowed",
                        1 + t.branches.len()
                    ),
                ));
            }
            if t.next_ordinal > u16::MAX as u32 {
                return Err(branch::conflict(
                    "branch-limit",
                    "the dataset has used all 65,535 branch ordinals",
                ));
            }
        }
        let up = self.branch(&o.from)?;
        let source_id = up.dataset_id();
        let id = uuid::Uuid::new_v4();
        // under the upstream's writer lock: the starting commit, where it ends in the
        // log, the delta vocabulary's length, and the holds (in memory first)
        let preparation = super::managed_history::administrative_preparation()?;
        let pair = self.select_branch_configuration(&up, &o.at, &preparation)?;
        let captured_at = pair
            .as_ref()
            .map_or_else(|| o.at.clone(), |pair| At::Commit(pair.commit.seq));
        let configuration_origin = pair.as_ref().map(|pair| pair.branch_origin()).transpose()?;
        let start = up.capture_start(&captured_at)?;
        let (start, up_store): (Start, BranchStore<'_>) = match start {
            Captured::Here(s) => (s, up),
            Captured::Inherited(c) => {
                // the commit is one of an upstream's: start from that branch
                let owner = self.branch_by_id(c.branch_id)?;
                match owner.capture_start(&At::Commit(c.seq))? {
                    Captured::Here(s) => (s, owner),
                    Captured::Inherited(_) => {
                        return Err(Error::Corrupt(
                            "a branch's starting commit resolves to itself".into(),
                        ));
                    }
                }
            }
        };
        let build = start.segments.len() > self.opts.max_branch_depth;
        self.failpoint("branch-create-before-table-insert");
        // Serialize with `open_store`: the entry enters the table before its directory is
        // renamed into place so `refresh_holds` protects upstream generations immediately,
        // and a concurrent reader must not open (or create) `branches/<id>` in that window.
        let opening = set.opening.write();
        let entry = {
            let mut t = set.table.lock();
            if t.by_name(name).is_some() {
                return Err(branch::conflict(
                    "branch-exists",
                    format!("branch {name} exists"),
                ));
            }
            // Coordinate with concurrent deletion: if the source branch or any segment
            // owner captured above was deleted before this fork registered its dependency,
            // refuse before publishing a dangling `from` or `holds` reference.
            if o.from != MAIN {
                match t.by_name(&o.from) {
                    Some(b) if b.id == source_id => {}
                    None => return Err(branch::no_such_branch(&o.from)),
                    Some(_) => {
                        return Err(branch::conflict(
                            "branch-changed",
                            format!("branch {} changed during fork; retry", o.from),
                        ));
                    }
                }
            }
            if up_store.dataset_id() != self.dataset_id()
                && t.any_by_id(up_store.dataset_id()).is_none()
            {
                return Err(branch::conflict(
                    "branch-changed",
                    format!("upstream of {} was deleted during fork; retry", o.from),
                ));
            }
            if !build
                && start
                    .segments
                    .iter()
                    .any(|s| s.branch_id != self.dataset_id() && t.any_by_id(s.branch_id).is_none())
            {
                return Err(branch::conflict(
                    "branch-changed",
                    format!(
                        "an ancestor segment of {} was deleted during fork; retry",
                        o.from
                    ),
                ));
            }
            if 1 + t.branches.len() >= self.opts.max_branches {
                return Err(branch::conflict(
                    "branch-limit",
                    format!(
                        "the dataset has reached its limit of {} branches",
                        self.opts.max_branches
                    ),
                ));
            }
            if t.next_ordinal > u16::MAX as u32 {
                return Err(branch::conflict(
                    "branch-limit",
                    "the dataset has used all 65,535 branch ordinals",
                ));
            }
            let ordinal = t.next_ordinal as u16;
            let e = Entry {
                name: name.to_string(),
                id,
                ordinal,
                from: FromRef {
                    branch_id: up_store.dataset_id(),
                    seq: start.commit.seq,
                },
                created: commit::rfc3339_ms(self.now_ms()),
                protected: o.protected,
                note: o.note.clone(),
                holds: if build {
                    Vec::new()
                } else {
                    start
                        .segments
                        .iter()
                        .map(|s| GenHold {
                            branch_id: s.branch_id,
                            generation: s.generation.clone(),
                        })
                        .collect()
                },
                base_hold: Some(FromRef {
                    branch_id: up_store.dataset_id(),
                    seq: start.commit.seq,
                }),
                scratch: None,
                required_suites: Vec::new(),
                change_requests: false,
            };
            t.next_ordinal += 1;
            t.branches.push(e.clone());
            e
        };
        set.refresh_holds(self);
        let undo = |set: &BranchSet| {
            let mut t = set.table.lock();
            t.branches.retain(|e| e.id != id);
            set.rename_epochs.write().remove(&id);
            drop(t);
            set.refresh_holds(self);
        };
        let r = self.write_branch_dir(
            &root,
            &set,
            &entry,
            &start,
            &up_store,
            build,
            configuration_origin.as_ref(),
        );
        if let Err(e) = r {
            undo(&set);
            return Err(e);
        }
        self.failpoint("branch-create-before-table-write");
        // the commit point: hold `set.table` across the write so a concurrent metadata
        // save (such as a handoff or revocation) cannot be overwritten by a stale snapshot
        let next_ordinal = {
            let t = set.table.lock();
            if let Err(e) = write_table(&root, &t) {
                drop(t);
                undo(&set);
                let _ = std::fs::remove_dir_all(set.branch_root(id));
                return Err(e);
            }
            t.next_ordinal
        };
        drop(opening);
        self.failpoint("branch-create-committed");
        self.branching
            .next_ordinal
            .fetch_max(next_ordinal as u64, Ordering::Relaxed);
        for s in set.open_stores() {
            s.branching
                .next_ordinal
                .fetch_max(next_ordinal as u64, Ordering::Relaxed);
        }
        drop(up_store);
        tracing::info!(target: "sparkles::store::branching",
            branch = name,
            id = %id,
            from = o.from,
            seq = start.commit.seq,
            linked = !build,
            "created a branch"
        );
        self.branch_info(name)
    }

    fn create_memory_branch<F: FnOnce()>(
        &self,
        name: &str,
        o: &BranchOptions,
        set: &Arc<BranchSet>,
        prepare: impl FnOnce(&Store, Arc<Store>) -> Result<F>,
    ) -> Result<BranchInfo> {
        let source = self.branch(&o.from)?;
        let source_id = source.dataset_id();
        let preparation = super::managed_history::administrative_preparation()?;
        let pair = self.select_branch_configuration(&source, &o.at, &preparation)?;
        let captured_at = pair
            .as_ref()
            .map_or_else(|| o.at.clone(), |pair| At::Commit(pair.commit.seq));
        let configuration_origin = pair.as_ref().map(|pair| pair.branch_origin()).transpose()?;
        let (snap, resolved) =
            self.branch_snapshot_at(&o.from, &captured_at, &Default::default())?;
        let (_, owner_id) = self.branch_resolve(&o.from, &At::Commit(resolved.commit.seq))?;
        let up = self.branch_by_id(owner_id)?;
        // The captured commit keeps its original binding on the upstream until the
        // branch base that replaces this hold is installed below, even when the pin or
        // window that kept it goes while the branch initializes.
        let _base_hold = up.hold_fork_base(&resolved.commit)?;
        let admit = |t: &TableFile, ordinal: bool| {
            if t.by_name(name).is_some() {
                return Err(branch::conflict(
                    "branch-exists",
                    format!("branch {name} exists"),
                ));
            }
            if 1 + t.branches.len() >= self.opts.max_branches
                || (ordinal && t.next_ordinal > u16::MAX as u32)
            {
                return Err(branch::conflict(
                    "branch-limit",
                    "the dataset has used its branch limit",
                ));
            }
            Ok(())
        };
        // Reserve the ordinal even if index configuration fails. The table lock is not
        // held while the store and its indexes are built, so readers of the table do
        // not wait for text, spatial or vector builds. No branch is published until
        // all fallible initialization has completed.
        let (ordinal, next, facade_source) = {
            let mut t = set.table.lock();
            admit(&t, true)?;
            // Match BranchInfo::upstream even when a retired store owns the snapshot.
            let facade_source = set
                .nearest_listed_in(&t, owner_id)
                .unwrap_or(self.dataset_id());
            let ordinal = t.next_ordinal as u16;
            t.next_ordinal += 1;
            (ordinal, t.next_ordinal, facade_source)
        };
        self.failpoint("memory-ordinal-reserved");
        self.branching
            .next_ordinal
            .fetch_max(next as u64, Ordering::Relaxed);
        for s in set.open_stores() {
            s.branching
                .next_ordinal
                .fetch_max(next as u64, Ordering::Relaxed);
        }
        let id = uuid::Uuid::new_v4();
        let from = FromRef {
            branch_id: owner_id,
            seq: resolved.commit.seq,
        };
        let root = CommitInfo {
            generation: 0,
            ..resolved.commit
        };
        let gen_ = Arc::new(Generation::memory_branch(&snap.generation, snap.dvocab_len));
        let mut store = Store::in_memory_in_family(
            self.opts.clone(),
            gen_,
            branch::bnode_range_start(ordinal),
            up.prefixes(),
            root,
            id,
            None,
            set.family.clone(),
        );
        store.cache = set.cache.clone();
        store.quota = set.quota.clone();
        store.branching.ident = Some(Ident {
            name: name.into(),
            ordinal,
            dataset_id: self.dataset_id(),
            from: from.into(),
            configuration_origin,
        });
        *store.branching.name.write() = name.into();
        store.branching.set = SetRef::Member(set.me.clone());
        store
            .branching
            .protected
            .store(o.protected, Ordering::Relaxed);
        store
            .guard_required
            .store(up.guard_required.load(Ordering::Relaxed), Ordering::Relaxed);
        let mut state = (*store.snapshot()).clone();
        state.dataset_id = self.owner_dataset_id();
        state.branch_id = store.branch_id();
        state.delta = snap.delta.clone();
        state.version = snap.version;
        state.commit = root.seq;
        state.cache = set.cache.clone();
        store.history_origin = Arc::new(evidence_view::HistoryOrigin::new_memory(
            self.owner_dataset_id(),
            store.branch_id(),
            store.mem_history.clone(),
            store.family.managed.clone(),
            Arc::downgrade(&store.current),
        ));
        state.history_origin = Some(evidence_view::HistoryOriginHandle::Resident(
            Arc::downgrade(&store.history_origin),
        ));
        store.current.store(Arc::new(state));
        self.failpoint("memory-branch-indexes");
        up.configure_indexes(&store)?;
        *store.describe.write() = up.describe.read().clone();
        *store.aggregate_errors.write() = *up.aggregate_errors.read();
        *store.compaction.settings.lock() = up.compaction.settings.lock().clone();
        if let (Some(src), Some(dst)) = (&up.mem_history, &store.mem_history) {
            dst.lock().retention = src.lock().retention;
        }
        let store = Arc::new(store);
        let facade_upstream = if facade_source == owner_id {
            up
        } else {
            self.branch_by_id(facade_source)?
        };
        let publish = prepare(&facade_upstream, store.clone())?;
        let mut t = set.table.lock();
        // another creation may have taken the name or the last slot meanwhile, or a
        // concurrent deletion may have removed the source or snapshot owner
        admit(&t, false)?;
        if o.from != MAIN {
            match t.by_name(&o.from) {
                Some(b) if b.id == source_id => {}
                None => return Err(branch::no_such_branch(&o.from)),
                Some(_) => {
                    return Err(branch::conflict(
                        "branch-changed",
                        format!("branch {} changed during fork; retry", o.from),
                    ));
                }
            }
        }
        if owner_id != self.dataset_id() && t.any_by_id(owner_id).is_none() {
            return Err(branch::conflict(
                "branch-changed",
                format!("upstream of {} was deleted during fork; retry", o.from),
            ));
        }
        let next = next.max(t.next_ordinal);
        t.branches.push(Entry {
            name: name.into(),
            id,
            ordinal,
            from,
            created: commit::rfc3339_ms(self.now_ms()),
            protected: o.protected,
            note: o.note.clone(),
            holds: Vec::new(),
            base_hold: Some(from),
            scratch: None,
            required_suites: Vec::new(),
            change_requests: false,
        });
        let mut bases = set.memory_bases.lock();
        bases.insert((owner_id, root.seq), (resolved.commit, snap));
        bases.insert((id, root.seq), (root, store.snapshot()));
        drop(bases);
        set.register_opening(&store);
        set.stores.lock().insert(id, store.clone());
        drop(t);
        publish();
        self.branching
            .next_ordinal
            .fetch_max(next as u64, Ordering::Relaxed);
        for s in set.open_stores() {
            s.branching
                .next_ordinal
                .fetch_max(next as u64, Ordering::Relaxed);
        }
        set.refresh_holds(self);
        self.branch_info(name)
    }

    /// Write a new branch's directory under `branches/.create-<id>/`, then rename it
    /// into place.
    #[allow(clippy::too_many_arguments)]
    fn write_branch_dir(
        &self,
        root: &Path,
        set: &BranchSet,
        e: &Entry,
        start: &Start,
        up: &Store,
        build: bool,
        configuration_origin: Option<&crate::history::BranchConfigurationOrigin>,
    ) -> Result<()> {
        let dir = root.join(BRANCHES_DIR);
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(".create-{}", e.id));
        if tmp.exists() {
            std::fs::remove_dir_all(&tmp)?;
        }
        std::fs::create_dir_all(&tmp)?;
        let r = (|| -> Result<()> {
            let bf = BranchFile {
                format: if configuration_origin.is_some() { 2 } else { 1 },
                dataset_id: self.dataset_id(),
                name: e.name.clone(),
                id: e.id,
                ordinal: e.ordinal,
                from: e.from,
                created: e.created.clone(),
                configuration_origin: configuration_origin.cloned(),
                extra: Default::default(),
            };
            write_synced(
                &tmp.join(BRANCH_FILE),
                &serde_json::to_vec_pretty(&bf).expect("serializes"),
            )?;
            // A branch of an activated family writes version 2 files from its first
            // generation, so it records the configuration-history reader first.
            let dataset = commit::dataset_file_bytes(e.id, "branch", self.now_ms());
            let dataset = if self.configuration_activated() {
                commit::with_reader(&dataset, super::managed_history::READER)?
            } else {
                dataset
            };
            // the first generation is gen-0001, linked or built (0 names in-memory ones)
            let gen_no: u32 = 1;
            let gen_name = format!("gen-{gen_no:04}");
            let gdir = tmp.join(&gen_name);
            std::fs::create_dir_all(&gdir)?;
            let base = CommitInfo {
                generation: gen_no,
                ..start.commit
            };
            let (meta, stats_dir) = if build {
                let snap = start.snapshot.clone().expect("a build has the state");
                let meta = up.build_from_snapshot(
                    &gdir,
                    &snap,
                    None,
                    branch::bnode_range_start(e.ordinal),
                    self.opts.min_free_disk_bytes,
                    up.prefixes(),
                    |_| Ok(true),
                    || {},
                    None,
                )?;
                (meta, gdir.clone())
            } else {
                let link = LinkFile {
                    format: 1,
                    base_seq: start.commit.seq,
                    segments: start.segments.clone(),
                    overlay: None,
                };
                write_synced(
                    &gdir.join(LINK_FILE),
                    &serde_json::to_vec_pretty(&link).expect("serializes"),
                )?;
                write_synced(&gdir.join("delta.vocab"), &[])?;
                let base = start
                    .segments
                    .first()
                    .expect("linked branch base")
                    .dir(root);
                (crate::builder::read_index_meta(&base, None)?, base)
            };
            // A linked child must refuse readers that cannot open its base.
            let mut reader = meta.required_reader(stats_dir.join("stats.bin").try_exists()?);
            if !build && meta.directory.is_some() && self.tier_binding.is_some() {
                reader = reader.max(super::tier::READER);
            }
            commit::require_reader(root, reader)?;
            let dataset = commit::with_reader(&dataset, reader)?;
            write_synced(&tmp.join("dataset.json"), &dataset)?;
            super::wal::create(
                &gdir.join("wal.log"),
                super::wal::version_for(self.configuration_activated()),
            )?;
            let commit_bytes = match configuration_origin {
                Some(origin) => {
                    commit::gen_commit_bytes_with_binding(e.id, "branch", &base, origin.binding)
                }
                None => commit::gen_commit_bytes(e.id, "branch", &base),
            };
            write_synced(&gdir.join("commit.json"), &commit_bytes)?;
            sync_dir(&gdir)?;
            write_synced(&tmp.join("CURRENT"), gen_name.as_bytes())?;
            Catalog::create(&tmp.join("commits.bin"), e.id, base)?;
            let (retention, horizon) = match &up.history {
                Some(h) => {
                    let h = h.lock();
                    (h.retention, h.catalog)
                }
                None => Default::default(),
            };
            crate::history::write_file(&tmp, e.id, &Default::default(), retention, &[], horizon)?;
            write_synced(
                &tmp.join("prefixes.json"),
                &serde_json::to_vec_pretty(&up.prefixes()).expect("serializes"),
            )?;
            if let Some(up_root) = up.root() {
                for f in COPIED_FILES {
                    let src = up_root.join(f);
                    let Ok(mut bytes) = std::fs::read(&src) else {
                        continue;
                    };
                    // the branch has the record of the commits it shares
                    if crate::guard::quality::is_record(f) {
                        bytes = match crate::guard::quality::forked(f, bytes, start.commit.seq) {
                            Ok(b) => b,
                            Err(err) => {
                                tracing::warn!(target: "sparkles::store::branching", "a branch starts without {f}: {err}");
                                continue;
                            }
                        };
                    }
                    // files that name their dataset name the branch
                    if f.ends_with(".json")
                        && let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&bytes)
                        && let Some(obj) = v.as_object_mut()
                        && obj.contains_key("datasetId")
                    {
                        obj.insert("datasetId".into(), e.id.to_string().into());
                        bytes = serde_json::to_vec_pretty(&v).expect("serializes");
                    }
                    write_synced(&tmp.join(f), &bytes)?;
                }
            }
            sync_dir(&tmp)?;
            Ok(())
        })();
        if let Err(err) = r {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(err);
        }
        self.failpoint("branch-create-built");
        let _ = set;
        std::fs::rename(&tmp, dir.join(e.id.to_string()))?;
        sync_dir(&dir)?;
        self.failpoint("branch-create-renamed");
        Ok(())
    }

    /// Capture where a new branch starts on this store: the commit `at` names, the log
    /// segments that lead to it, and the delta vocabulary's length. A generation
    /// lease is installed under the writer lock and held until the caller has
    /// published the branch's durable holds.
    fn capture_start(&self, at: &At) -> Result<Captured> {
        let (Some(root), Some(hist)) = (&self.root, &self.history) else {
            return Err(BranchError::error(
                BranchErrorKind::Unsupported,
                "branches-unsupported",
                "branches need a persistent dataset",
            ));
        };
        let w = self.admitted_writer()?;
        let head = w.head;
        let r = match self.resolve_with(at, head) {
            Err(e) => match branch::inherited_commit(&e) {
                Some(c) => return Ok(Captured::Inherited(c)),
                None => return Err(e),
            },
            Ok(r) => r,
        };
        let seq = r.commit.seq;
        if let Some(i) = &self.branching.ident
            && seq < i.from.seq
        {
            return Ok(Captured::Inherited(CommitRef {
                branch_id: i.from.branch_id,
                seq,
            }));
        }
        let live = self.snapshot();
        let current = commit::generation_number(&live.generation.name);
        let mut h = hist.lock();
        let Some(owner) = h.owner(seq, current, head.seq) else {
            return Err(self.history_gone(&h, seq, head.seq, None, Some(r.commit)));
        };
        let entry = h.gens[&owner].clone();
        let generation = self.history_generation(&mut h, owner, current, &live, &entry, seq)?;
        if owner == current {
            generation.dvocab.sync()?;
        }
        let point = wal_point(&generation, &entry, seq)?;
        let ds_root = match &self.branching.ident {
            Some(_) => link::dataset_root_of(root)?,
            None => root.clone(),
        };
        let rel = entry
            .dir
            .strip_prefix(&ds_root)
            .map_err(|_| Error::Corrupt(format!("{} is outside the dataset", entry.dir.display())))?
            .to_string_lossy()
            .into_owned();
        let seg = Segment {
            branch_id: self.dataset_id(),
            generation: entry.name.clone(),
            path: rel,
            base_seq: entry.base.seq,
            end_seq: seq,
            wal_end: point.offset,
            dvocab_len: generation.dvocab.len(),
        };
        let mut segments = generation
            .linked()
            .map(|l| l.file.segments.clone())
            .unwrap_or_default();
        segments.push(seg);
        let label = "branch-create";
        let lease_id = h.lease(owner, label);
        let collector = self.collector();
        let lease = LeaseGuard {
            generation: owner,
            label: label.into(),
            release: Some(Box::new(move || {
                if let Some(collector) = collector {
                    collector.release(lease_id);
                }
            })),
        };
        let snapshot = if segments.len() > self.opts.max_branch_depth {
            drop(h);
            drop(w);
            Some(
                self.snapshot_at(&At::Commit(seq), &Default::default())?
                    .0
                    .asserted(),
            )
        } else {
            None
        };
        Ok(Captured::Here(Start {
            commit: r.commit,
            segments,
            snapshot,
            _lease: lease,
        }))
    }

    /// Delete branch `name`: its name, commits, snapshots and storage. Refused while
    /// other branches start from it, and, unless `force`, while it has commits its
    /// upstream does not descend from.
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        self.delete_branch_with(
            name,
            &branch::DeleteOptions {
                force,
                ..Default::default()
            },
        )
    }

    /// Delete branch `name`. With `o.reparent`, a branch that other branches were
    /// created from is deleted too: its name goes, and the branches created from it
    /// take its upstream as theirs. Its storage stays, *retired*, as long as their
    /// history and linked generations need it. Without `o.force`, the deletion is
    /// refused while the branch has commits that neither its upstream descends from nor
    /// a re-parented branch keeps in its history.
    ///
    /// A branch that a source hold names is not deleted (`branch-held`) unless
    /// `o.release_holds`, which releases those holds durably first (see
    /// [`crate::holds`]).
    pub fn delete_branch_with(&self, name: &str, o: &branch::DeleteOptions) -> Result<()> {
        self.delete_branch_with_checked_id(name, None, o, false)
    }

    /// Delete branch `name` only while it still resolves to `expected_id`, refusing with
    /// `branch-changed` if another branch took the name in the meantime.
    pub fn delete_branch_with_id(
        &self,
        name: &str,
        expected_id: uuid::Uuid,
        o: &branch::DeleteOptions,
    ) -> Result<()> {
        self.delete_branch_with_checked_id(name, Some(expected_id), o, false)
    }

    /// Delete branch `name` atomically only while it still resolves to `expected_id`, has
    /// no children or holds, and has not advanced past its initial `from.seq` under its
    /// own writer lock. Used to clean up freshly created branches after a failed first
    /// write without racing with a concurrent second write that commits on the branch.
    pub fn delete_empty_branch_with_id(&self, name: &str, expected_id: uuid::Uuid) -> Result<()> {
        self.delete_branch_with_checked_id(
            name,
            Some(expected_id),
            &branch::DeleteOptions {
                force: false,
                reparent: false,
                release_holds: false,
            },
            true,
        )
    }

    fn delete_branch_with_checked_id(
        &self,
        name: &str,
        expected_id: Option<uuid::Uuid>,
        o: &branch::DeleteOptions,
        only_if_unadvanced: bool,
    ) -> Result<()> {
        // Cleanup may revisit unrelated open branches after publication.
        // Refuse that dependency before changing holds or the branch table.
        self.check_transaction_caller(None)?;
        let _family = self.shared_family(&Default::default())?;
        if name == MAIN {
            return Err(branch::invalid_branch("branch main cannot be deleted"));
        }
        let set = self.owned_set()?.clone();
        let root = set.root.clone();
        let e = set.entry(name)?;
        if expected_id.is_some_and(|want| e.id != want) {
            return Err(branch::conflict(
                "branch-changed",
                format!("branch {name} changed before deletion; check it and retry"),
            ));
        }
        // the branches that start from it or read its files
        let (children, kept) = {
            let t = set.table.lock();
            let children: Vec<String> = t
                .all()
                .filter(|c| c.depends_on(e.id))
                .map(|c| c.name.clone())
                .collect();
            // the newest of its commits a child's history keeps
            let kept = t
                .all()
                .filter(|c| c.from.branch_id == e.id)
                .map(|c| c.from.seq)
                .max()
                .unwrap_or(0);
            (children, kept)
        };
        if !children.is_empty() && !o.reparent {
            return Err(branch::conflict(
                "has-children",
                format!(
                    "branch {} was created from {name} or reads its files; delete it first, or re-parent it",
                    children[0]
                ),
            ));
        }
        let check_delete = |id| {
            set.check_member_wait(id)?;
            self.check_branch_writer(&set, id)
        };
        check_delete(e.id)?;
        let checked = if only_if_unadvanced {
            if set.broken.lock().contains(&e.id) {
                return Err(branch::conflict(
                    "unmerged",
                    format!("branch {name} is broken; refusing empty-branch cleanup"),
                ));
            }
            let store = set.open_store(e.id)?;
            let head = store.head_commit().seq;
            if head != e.from.seq {
                return Err(branch::conflict(
                    "unmerged",
                    format!("branch {name} already has commits; refusing empty-branch cleanup"),
                ));
            }
            Some((store, e.from.seq))
        } else if !o.force && !set.broken.lock().contains(&e.id) {
            let store = set.open_store(e.id)?;
            let head = store.head_commit().seq;
            if head > e.from.seq {
                let up = set.upstream_of(e.id).unwrap_or(self.dataset_id());
                self.check_branch_writer(&set, up)?;
                let up_head = self.branch_by_id(up)?.head_commit().seq;
                let f = set.frontiers(&[CommitRef {
                    branch_id: up,
                    seq: up_head,
                }])?;
                let merged = f[0].get(&e.id).copied().unwrap_or(0);
                let safe = merged.max(kept).max(e.from.seq);
                if safe < head {
                    return Err(branch::conflict(
                        "unmerged",
                        format!(
                            "branch {name} has {} its upstream does not have; merge it or delete with force",
                            match head - safe {
                                1 => "1 commit".to_string(),
                                n => format!("{n} commits"),
                            }
                        ),
                    ));
                }
            }
            Some((store, head))
        } else {
            None
        };
        self.failpoint("branch-delete-head-checked");
        // The source holds that name the branch go first, durably, when the caller
        // releases them. A failure after that leaves the branch without its holds. The
        // holds' lock comes before the table, which a collection takes under its
        // history lock while an acquisition holds the holds' lock.
        // Released with the holds' lock, before any cleanup below takes a writer.
        let publishing = self.family.holds.publishing.write();
        // The ancestry check can take the upstream writer. Recheck the source head
        // under its writer here, with no upstream writer held. Never wait for it
        // while excluding hold publications: a writer can itself publish a hold.
        let mut writer = match &checked {
            Some((store, head)) => {
                let writer = store.try_lock_writer_mutex().ok_or(Error::WriterBusy)?;
                if writer.head.seq != *head || store.group.as_ref().is_some_and(|g| !g.idle()) {
                    return Err(branch::conflict(
                        "unmerged",
                        format!("branch {name} advanced during deletion; check its head and retry"),
                    ));
                }
                Some(writer)
            }
            None => None,
        };
        let mut holds = self.family.holds.state.lock();
        let _publish_gate = set.metadata_publish_gate.write();
        // the commit point: the table without the name
        let mut t = set.table.lock();
        if t.by_name(name).is_none_or(|entry| entry.id != e.id) {
            return Err(branch::conflict(
                "branch-changed",
                format!("branch {name} changed during deletion; check it and retry"),
            ));
        }
        // Recheck live child and file-hold dependencies at the commit point under
        // `set.table`, so a child forked after the pre-check cannot be orphaned by
        // tombstoning and removing this branch's directory.
        let live_children: Vec<String> = t
            .all()
            .filter(|c| c.depends_on(e.id))
            .map(|c| c.name.clone())
            .collect();
        if !live_children.is_empty() && !o.reparent {
            return Err(branch::conflict(
                "has-children",
                format!(
                    "branch {} was created from {name} or reads its files; delete it first, or re-parent it",
                    live_children[0]
                ),
            ));
        }
        let kept_now = t
            .all()
            .filter(|c| c.from.branch_id == e.id)
            .map(|c| c.from.seq)
            .max()
            .unwrap_or(0);
        if !o.force
            && !only_if_unadvanced
            && let Some((_, head)) = &checked
            && *head > e.from.seq
            && kept_now < kept
        {
            return Err(branch::conflict(
                "branch-changed",
                format!("branch {name} children changed during deletion; check it and retry"),
            ));
        }
        let retire = !live_children.is_empty();
        // Check every gate the deletion will drain before releasing any durable holds.
        let mut next = t.clone();
        next.branches.retain(|b| b.id != e.id);
        if retire {
            // A retired branch is deleted read-only history for its children; clear its
            // active scratch/handoff/queue mark so stale handoffs are never retained.
            let mut retired_entry = e.clone();
            retired_entry.scratch = None;
            next.retired.push(retired_entry);
        }
        let candidates = next.prune_candidates();
        for id in &candidates {
            check_delete(*id)?;
        }
        let records = match &*holds {
            crate::holds::HoldsState::Ready(r) => r,
            crate::holds::HoldsState::Unavailable(reason) => {
                return Err(crate::holds::unavailable(reason));
            }
        };
        let held: Vec<uuid::Uuid> = records
            .values()
            .filter(|r| r.hold.commits.iter().any(|c| c.branch_id == e.id))
            .map(|r| r.hold.id)
            .collect();
        if !held.is_empty() {
            if !o.release_holds {
                return Err(branch::conflict(
                    "branch-held",
                    format!(
                        "branch {name} is named by {} source {}; release {}, or delete with releaseHolds",
                        held.len(),
                        if held.len() == 1 { "hold" } else { "holds" },
                        if held.len() == 1 { "it" } else { "them" },
                    ),
                ));
            }
            let released: Vec<&crate::holds::Record> =
                held.iter().filter_map(|id| records.get(id)).collect();
            let touched = Store::serving(&released);
            let mut kept = records.clone();
            for id in &held {
                kept.remove(id);
            }
            self.persist_holds(&kept)?;
            self.failpoint("branch-delete-holds-released");
            self.install_holds(&mut holds, kept, &touched);
        }
        // Acquire the per-branch publish fence for the target branch and any pruned
        // retired branches (in deterministic UUID order) so no durable commit or
        // compaction CURRENT switch can interleave with the `branches.json` commit
        // point. No user callback ever runs under `publish_fence`, so acquiring it
        // under `holds.state` cannot invert lock order.
        let mut fence_ids: Vec<uuid::Uuid> = Vec::with_capacity(1 + candidates.len());
        fence_ids.push(e.id);
        fence_ids.extend_from_slice(&candidates);
        fence_ids.sort_unstable();
        fence_ids.dedup();
        let stores_to_fence: Vec<Arc<Store>> = {
            let stores = set.stores.lock();
            fence_ids
                .iter()
                .filter_map(|id| stores.get(id).cloned())
                .collect()
        };
        #[cfg(test)]
        self.failpoint("branch-delete-table-locked");
        let publish_fences: Vec<_> = stores_to_fence
            .iter()
            .map(|s| s.branching.publish_fence.write())
            .collect();
        // Under the same fences as the deletion, preserve second parents
        // before releasing any directories. Only the requested deletion
        // requires successful archival for the table to be published.
        let load = |id| {
            let cached = set.merges.read().get(&id).cloned();
            match cached {
                Some(recs) => Ok(recs),
                None if set.memory => Ok(Vec::new()),
                None => MergeLog::archived(&root, id),
            }
        };
        if !retire {
            next.deleted.push(Tombstone::archive(&e, load(e.id)?)?);
        }
        let pruned = next.prune_retired(candidates, load);
        set.save(&next)?;
        *t = next;
        {
            let mut epochs = set.rename_epochs.write();
            epochs.remove(&e.id);
            for id in &pruned {
                epochs.remove(id);
            }
        }
        // Mark any open handles retired or deleted BEFORE releasing `publish_fence`,
        // `metadata_publish_gate`, and `set.table`, so any concurrent branch commit or
        // compaction switch that acquires `publish_fence` after this commit point
        // refuses publication immediately.
        {
            let stores = set.stores.lock();
            if retire {
                if let Some(s) = stores.get(&e.id) {
                    s.branching.retired.store(true, Ordering::Release);
                    s.branching.protected.store(true, Ordering::Release);
                }
            } else if let Some(s) = stores.get(&e.id) {
                s.branching.deleted.store(true, Ordering::Release);
            }
            for id in &pruned {
                if let Some(s) = stores.get(id) {
                    s.branching.deleted.store(true, Ordering::Release);
                }
            }
        }
        if let Some(writer) = writer.as_mut()
            && !retire
        {
            // A caller may still hold this store or be waiting on its writer.
            // Refuse writes after the branch's storage has been dropped from the table.
            writer.poisoned = true;
            writer.tap = None;
        }
        drop(publish_fences);
        drop(t);
        drop(_publish_gate);
        drop(holds);
        drop(publishing);
        self.failpoint("branch-delete-committed");
        if retire {
            // Its store stays for the branches created from it, read-only. When `checked`
            // already locked this branch's writer, finalize directly without acquiring
            // `set.opening` under `writer` (preserving the `opening -> writer` lock order).
            // Otherwise release any held writer first, wait for any concurrent open to
            // install into `set.stores`, mark retired/protected, close and drain group
            // commits and admitted direct publish tails without blocking on an active
            // writer lock (whose pre-publish callback may wait for forced deletion),
            // fence derived sidecar publication, and hand off writer cleanup.
            if let Some((s, _)) = &checked {
                s.branching.retired.store(true, Ordering::Release);
                s.branching.protected.store(true, Ordering::Release);
                if let Some(group) = &s.group {
                    let _ = group.close_and_drain(s);
                }
                s.branching.publish_tails.drain();
                {
                    let _fence = s.branching.sidecar_fence.write();
                }
                if let Some(w) = writer.as_mut() {
                    s.apply_branch_writer_cleanup(w);
                }
                drop(writer.take());
            } else {
                drop(writer.take());
                let retired_store = {
                    let _opening = set.opening.write();
                    set.stores.lock().get(&e.id).cloned()
                };
                if let Some(s) = retired_store {
                    s.branching.retired.store(true, Ordering::Release);
                    s.branching.protected.store(true, Ordering::Release);
                    if let Some(group) = &s.group {
                        let _ = group.close_and_drain(&s);
                    }
                    s.branching.publish_tails.drain();
                    {
                        let _fence = s.branching.sidecar_fence.write();
                    }
                    s.request_writer_cleanup();
                }
            }
        }
        drop(writer);
        drop(checked);
        let mut gone: Vec<uuid::Uuid> = pruned;
        if !retire {
            gone.insert(0, e.id);
        }
        // An open that read the table before deletion can still be installing the
        // store. Wait for it before taking the entry and withdrawing its quota credit.
        let removed_stores: Vec<_> = {
            let _opening = set.opening.write();
            let mut stores = set.stores.lock();
            gone.iter().filter_map(|id| stores.remove(id)).collect()
        };
        for id in &gone {
            // An unload may have removed the store but still be closing its
            // files. Wait outside `opening` before reclaiming the directory.
            drop(set.member_gate(*id).lock());
            set.merges.write().remove(id);
            set.broken.lock().remove(id);
        }
        for store in &removed_stores {
            // Mark deleted immediately so any waiting writer or active compaction sees
            // it right away, close and drain active group commits and admitted direct
            // publish tails without blocking on an active writer lock (whose pre-publish
            // callback may wait for forced deletion), wait for any in-flight compaction
            // WITHOUT holding `sidecar_fence` (compaction callbacks may enter sidecar
            // fencing), then fence sidecar/build-dir creation and hand off writer cleanup
            // before removing storage.
            store.branching.deleted.store(true, Ordering::Release);
            if let Some(group) = &store.group {
                let _ = group.close_and_drain(store);
            }
            store.branching.publish_tails.drain();
            while store.compaction.running.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            {
                let _fence = store.branching.sidecar_fence.write();
            }
            if let Some(mem) = &store.mem_history {
                mem.lock().set_branch_bases(Default::default());
            }
            store.request_writer_cleanup();
        }
        drop(removed_stores);
        set.refresh_holds(self);
        for id in gone.iter().filter(|_| !set.memory) {
            self.quota.unregister_store(*id);
            let dir = set.branch_root(*id);
            let doomed = dir.with_extension("deleting");
            if dir.exists() {
                crate::index::ranges::pin_before_unlink(&dir)?;
                #[cfg(windows)]
                crate::fsutil::windows::retire_branch(&dir, &doomed)?;
                #[cfg(not(windows))]
                std::fs::rename(&dir, &doomed)?;
                sync_dir(&root.join(BRANCHES_DIR))?;
                self.failpoint("branch-delete-renamed");
                let removed = std::fs::remove_dir_all(&doomed);
                self.quota.invalidate();
                removed?;
            }
        }
        // The deleted branch's directory and holds are gone. Collection of other
        // stores is opportunistic: an unrelated transaction on this thread must
        // not make deletion self-deadlock. Its next normal collection (for example
        // on compaction or reopen) removes any excess generations kept here.
        if !crate::sparql::extensions::owns_writer(self) {
            let head = self.head_commit().seq;
            self.collect_history(
                commit::generation_number(&self.snapshot().generation.name),
                head,
            );
        }
        for s in set.open_stores() {
            if !crate::sparql::extensions::owns_writer(&s) {
                s.collect_history(
                    commit::generation_number(&s.snapshot().generation.name),
                    s.head_commit().seq,
                );
            }
        }
        self.quota.invalidate();
        tracing::info!(target: "sparkles::store::branching",
            branch = name,
            id = %e.id,
            force = o.force,
            retired = retire,
            "deleted a branch"
        );
        Ok(())
    }

    /// Rename branch `name` to `new`. The branch keeps its id, commits, storage and
    /// open store, and the branches created from it keep it as their upstream. Requests
    /// that name the old name answer `404 no-such-branch` afterwards.
    pub fn rename_branch(&self, name: &str, new: &str) -> Result<BranchInfo> {
        self.rename_branch_checked_id(name, None, new)
    }

    /// Rename branch `name` to `new` only while `name` still resolves to `expected_id`.
    pub fn rename_branch_id(
        &self,
        name: &str,
        expected_id: uuid::Uuid,
        new: &str,
    ) -> Result<BranchInfo> {
        self.rename_branch_checked_id(name, Some(expected_id), new)
    }

    fn rename_branch_checked_id(
        &self,
        name: &str,
        expected_id: Option<uuid::Uuid>,
        new: &str,
    ) -> Result<BranchInfo> {
        let _family = self.shared_family(&Default::default())?;
        if name == MAIN {
            return Err(branch::invalid_branch("branch main cannot be renamed"));
        }
        branch::check_name(new, false)?;
        let set = self.owned_set()?.clone();
        let id = {
            let _publish_gate = set.metadata_publish_gate.write();
            let mut t = set.table.lock();
            if t.by_name(new).is_some() {
                return Err(branch::conflict(
                    "branch-exists",
                    format!("branch {new} exists"),
                ));
            }
            let mut next = t.clone();
            let e = next
                .branches
                .iter_mut()
                .find(|e| e.name == name)
                .ok_or_else(|| branch::no_such_branch(name))?;
            if expected_id.is_some_and(|want| e.id != want) {
                return Err(branch::conflict(
                    "branch-changed",
                    format!("branch {name} changed before rename; check it and retry"),
                ));
            }
            // The returned BranchInfo reads these heads after publication. Refuse
            // this thread's writer before changing metadata, without waiting for
            // another thread's writer or releasing the validated table snapshot.
            if !set.broken.lock().contains(&e.id) {
                self.check_branch_writer(&set, e.id)?;
                if let Some(upstream) = set.upstream_in(&t, e.id) {
                    self.check_branch_writer(&set, upstream)?;
                }
            }
            e.name = new.to_string();
            let id = e.id;
            // the commit point
            set.save(&next)?;
            *t = next;
            let mut epochs = set.rename_epochs.write();
            let epoch = epochs.entry(id).or_insert(0);
            *epoch = epoch.wrapping_add(1);
            id
        };
        self.failpoint("branch-rename-committed");
        if let Some(s) = set.stores.lock().get(&id) {
            *s.branching.name.write() = new.to_string();
        }
        // the holds' names, as history listings show them
        set.refresh_holds(self);
        // the identity file follows; an open after a crash here writes it
        if !set.memory
            && let Err(e) = sync_branch_file(&set.branch_root(id), new)
        {
            tracing::warn!(target: "sparkles::store::branching",
                branch = new,
                "could not write the new name to {BRANCH_FILE}: {e}"
            );
        }
        tracing::info!(target: "sparkles::store::branching",
            from = name,
            to = new,
            id = %id,
            "renamed a branch"
        );
        self.branch_info(new)
    }

    /// After a rebuild of a linked branch: once its linked generation is gone from its
    /// history, the branch no longer reads the upstream, and its holds are released.
    pub(crate) fn add_relink_hold(&self, id: uuid::Uuid, segment: &Segment) -> Result<()> {
        let set = self.owned_set()?;
        {
            let mut table = set.table.lock();
            let mut next = table.clone();
            let entry = next
                .branches
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| branch::no_such_branch(&id.to_string()))?;
            let hold = GenHold {
                branch_id: segment.branch_id,
                generation: segment.generation.clone(),
            };
            if !entry.holds.contains(&hold) {
                entry.holds.push(hold);
            }
            set.save(&next)?;
            *table = next;
        }
        set.refresh_holds(self);
        Ok(())
    }

    /// Reconcile holds with every retained linked generation, including a relinked
    /// current generation. Failed publication can leave a conservative extra hold;
    /// opening/rebuilding the branch releases it after recovery has selected CURRENT.
    pub(crate) fn release_link_if_rebuilt(&self) {
        let Some(ident) = &self.branching.ident else {
            return;
        };
        let Some(set) = self.branching.set() else {
            return;
        };
        let mut holds = Vec::new();
        let dirs: Vec<_> = self
            .history
            .as_ref()
            .map(|history| {
                history
                    .lock()
                    .gens
                    .values()
                    .map(|g| g.dir.clone())
                    .collect()
            })
            .unwrap_or_default();
        for dir in dirs {
            let link = match link::read_link(&dir) {
                Ok(Some(link)) => link,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(target: "sparkles::store::branching", "could not reconcile branch link holds: {error}");
                    return; // unreadable metadata must never release a hold
                }
            };
            for segment in link.segments {
                let hold = GenHold {
                    branch_id: segment.branch_id,
                    generation: segment.generation,
                };
                if !holds.contains(&hold) {
                    holds.push(hold);
                }
            }
        }
        {
            let mut t = set.table.lock();
            let Some(i) = t.branches.iter().position(|e| e.id == self.dataset_id()) else {
                return;
            };
            if t.branches[i].holds == holds {
                return;
            }
            let mut next = t.clone();
            next.branches[i].holds = holds;
            if let Err(e) = set.save(&next) {
                tracing::warn!(target: "sparkles::store::branching",
                    branch = self.branch_name(),
                    "could not release the branch's holds: {e}"
                );
                return;
            }
            *t = next;
        }
        tracing::info!(target: "sparkles::store::branching",
            branch = self.branch_name(),
            "reconciled the branch's upstream generation holds"
        );
        let _ = ident;
        // the upstream stores collect at their next collection point
        for s in set.open_stores() {
            s.install_branch_holds(&set);
        }
        set.unlinked.store(true, Ordering::Relaxed);
    }

    /// The merge bases of the heads of branches `a` and `b`.
    pub fn merge_base(&self, a: &str, b: &str) -> Result<Vec<CommitRef>> {
        let set = self.owned_set()?;
        let ca = CommitRef {
            branch_id: self.branch_id_of(a)?,
            seq: self.branch(a)?.head_commit().seq,
        };
        let cb = CommitRef {
            branch_id: self.branch_id_of(b)?,
            seq: self.branch(b)?.head_commit().seq,
        };
        set.merge_bases(ca, cb)
    }

    /// Fixed-width commit metadata for a timeline page. Resolve the pinned
    /// branch by identity and omit annotations and merge descriptions.
    #[doc(hidden)]
    pub fn timeline_page(
        &self,
        branch: &Store,
        first: u64,
        through: u64,
        out: &mut Vec<CommitInfo>,
    ) -> Result<()> {
        out.clear();
        if through.saturating_sub(first) >= 512 {
            return Err(Error::invalid(
                "timeline pages hold at most 512 commit numbers",
            ));
        }
        if self.owner_dataset_id() != branch.owner_dataset_id() {
            return Err(Error::invalid(
                "timeline branch belongs to a different dataset",
            ));
        }
        let chain = self.owned_set()?.chain(CommitRef {
            branch_id: branch.branch_id(),
            seq: through,
        });
        for (id, after, end) in chain {
            let start = first.max(if id == self.branch_id() {
                0
            } else {
                after.saturating_add(1)
            });
            if start > end {
                continue;
            }
            let owner = self.branch_by_id(id)?;
            for seq in start..=end {
                if let Some(c) = owner.commit(seq) {
                    out.push(c);
                }
            }
        }
        Ok(())
    }

    /// The commits of branch `name`: its own, then those of the history it shares with
    /// its upstream, newest first (oldest first for [`CommitRange::After`]). Each with
    /// the branch that made it and, for a merge commit, the commit it merged. Commits
    /// whose metadata is gone are left out.
    pub fn branch_commits(
        &self,
        name: &str,
        range: CommitRange,
        limit: usize,
    ) -> Result<Vec<BranchCommit>> {
        let id = self.branch_id_of(name)?;
        let head = self.branch(name)?.head_commit().seq;
        self.branch_commits_for_id(id, head, range, limit)
    }

    /// [`branch_commits`](Self::branch_commits) for an already-retained branch store in
    /// this dataset family, pinned by UUID rather than resolved again by branch name.
    pub fn branch_commits_pinned(
        &self,
        store: &Store,
        range: CommitRange,
        limit: usize,
    ) -> Result<Vec<BranchCommit>> {
        if self.owner_dataset_id() != store.owner_dataset_id() {
            return Err(Error::invalid(
                "the pinned branch belongs to a different dataset family",
            ));
        }
        self.branch_commits_for_id(store.branch_id(), store.head_commit().seq, range, limit)
    }

    fn branch_commits_for_id(
        &self,
        id: uuid::Uuid,
        head: u64,
        range: CommitRange,
        limit: usize,
    ) -> Result<Vec<BranchCommit>> {
        let set = self.owned_set()?;
        let chain = set.chain(CommitRef {
            branch_id: id,
            seq: head,
        });
        // the seqs to list, with the branch whose commit each is
        let owner_of = |seq: u64| -> uuid::Uuid {
            chain
                .iter()
                .rev()
                .find(|(_, after, through)| seq <= *through && (seq > *after || *after == 0))
                .map_or(chain[0].0, |c| c.0)
        };
        let seqs: Box<dyn Iterator<Item = u64>> = match range {
            CommitRange::Latest => Box::new((0..=head).rev()),
            CommitRange::Before(b) => Box::new((0..b.min(head + 1)).rev()),
            CommitRange::After(a) => Box::new((a.saturating_add(1))..=head),
        };
        let mut stores: HashMap<uuid::Uuid, BranchStore<'_>> = HashMap::new();
        let mut out = Vec::new();
        let mut first_missing = 0usize;
        for seq in seqs {
            if out.len() >= limit {
                break;
            }
            let bid = owner_of(seq);
            if let std::collections::hash_map::Entry::Vacant(e) = stores.entry(bid) {
                e.insert(self.branch_by_id(bid)?);
            }
            let store = &stores[&bid];
            let Some(c) = store.commit(seq) else {
                // older commits than the catalog keeps: stop after a run of them
                first_missing += 1;
                if first_missing > 1024 {
                    break;
                }
                continue;
            };
            out.push(BranchCommit {
                commit: c,
                branch: set.name_of(bid),
                branch_id: bid,
                merged_from: store
                    .merge_record(seq)
                    .filter(|m| m.flags & MERGE_REPLAYED == 0)
                    .map(|m| set.named(m.source)),
                replayed_from: store
                    .merge_record(seq)
                    .filter(|m| m.flags & MERGE_REPLAYED != 0)
                    .map(|m| set.named(m.source)),
                annotation: store.annotation(seq),
            });
        }
        Ok(out)
    }

    /// Read `(author, message)` commit metadata for `seqs` from the change log of branch
    /// `branch_id` (covering `main`, listed branches, and retired ancestor branches).
    pub fn branch_commit_change_metas(
        &self,
        branch_id: uuid::Uuid,
        seqs: &[u64],
    ) -> Result<HashMap<u64, super::changelog::CommitChangeMeta>> {
        if seqs.is_empty() {
            return Ok(HashMap::new());
        }
        let store = self.branch_by_id(branch_id)?;
        store.commit_change_metas(seqs)
    }

    /// The state of branch `name` at `at`, following the branch's history into its
    /// upstream for commits it shares with it.
    pub fn branch_snapshot_at(
        &self,
        name: &str,
        at: &At,
        o: &crate::history::HistoryOptions,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        self.snapshot_following(self.branch(name)?, at, o)
    }

    /// [`branch_snapshot_at`](Self::branch_snapshot_at) from `store`: an inherited
    /// commit is read on the branch that made it, retired branches included.
    fn snapshot_following(
        &self,
        store: BranchStore<'_>,
        at: &At,
        options: &crate::history::HistoryOptions,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        self.snapshot_pinned(&store, at, options)
            .map(|(snapshot, resolved, _)| (snapshot, resolved))
    }

    /// Resolve a view from an already retained branch store in this dataset family,
    /// following inherited history by identity. Call on the family's owning store,
    /// as for branch_snapshot_at. Unopened origins are read directly from retained
    /// files. The UUID names the branch that owns the commit.
    pub fn snapshot_at_with_branch(
        &self,
        store: &Store,
        at: &At,
        options: &crate::history::HistoryOptions,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved, uuid::Uuid)> {
        if self.owner_dataset_id() != store.owner_dataset_id() {
            return Err(Error::invalid(
                "the pinned branch belongs to a different dataset family",
            ));
        }
        self.snapshot_pinned(store, at, options)
    }

    /// Resolve `at` on branch `name`, following its history into the upstream. Returns
    /// the commit and the branch id that made it.
    pub fn branch_resolve(
        &self,
        name: &str,
        at: &At,
    ) -> Result<(crate::history::Resolved, uuid::Uuid)> {
        let store = self.branch(name)?;
        self.resolve_following(&store, at)
    }

    pub(super) fn resolve_following(
        &self,
        store: &Store,
        at: &At,
    ) -> Result<(crate::history::Resolved, uuid::Uuid)> {
        match store.resolve(at) {
            Err(e) => match branch::inherited_commit(&e) {
                Some(c) => {
                    if let At::Time(ms) = at {
                        let options = crate::history::HistoryOptions::default();
                        let limit = crate::history::ReadLimit {
                            options: &options,
                            memory: None,
                            held: 0,
                        };
                        if *ms >= self.origin_timestamp_limited(c, &limit)? {
                            return Err(store.unresolved_time_limited(*ms, &limit)?);
                        }
                    }
                    let owner = self.owned_set()?.normalize(c);
                    let up = self.branch_by_id(owner.branch_id)?;
                    match at {
                        At::Time(_) => self.resolve_following(&up, at),
                        _ => self.resolve_following(&up, &At::Commit(c.seq)),
                    }
                }
                None => Err(e),
            },
            Ok(r) => Ok((r, store.dataset_id())),
        }
    }
}

/// A commit in a branch's history.
#[derive(Clone, Debug)]
pub struct BranchCommit {
    pub commit: CommitInfo,
    /// the branch that made it (`None` when it was deleted)
    pub branch: Option<String>,
    pub branch_id: uuid::Uuid,
    pub merged_from: Option<NamedCommitRef>,
    /// for a commit of a replayed fast-forward, the commit it replays
    pub replayed_from: Option<NamedCommitRef>,
    pub annotation: Option<crate::annotations::Annotation>,
}

/// Where a new branch starts.
pub(crate) struct Start {
    pub commit: CommitInfo,
    pub segments: Vec<Segment>,
    /// the state to build from, when the branch is built rather than linked
    pub snapshot: Option<Arc<Snapshot>>,
    _lease: LeaseGuard,
}

pub(crate) enum Captured {
    Here(Start),
    /// the commit belongs to an upstream branch
    Inherited(CommitRef),
}

#[cfg(test)]
mod branch_file_format_tests {
    use super::*;

    fn body(format: Option<u32>) -> String {
        let id = uuid::Uuid::nil();
        let format = format.map_or(String::new(), |f| format!(r#""format": {f},"#));
        format!(
            r#"{{{format} "datasetId": "{id}", "name": "dev", "id": "{id}", "ordinal": 1,
                "from": {{"branchId": "{id}", "seq": 0}}, "created": "2026-01-01T00:00:00Z"}}"#
        )
    }

    #[test]
    fn a_newer_branch_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let newer = crate::formats::settings_file(BRANCH_FILE).unwrap().writes + 1;
        std::fs::write(dir.path().join(BRANCH_FILE), body(Some(newer))).unwrap();
        assert!(matches!(
            read_branch_file(dir.path()),
            Err(Error::Unsupported(_))
        ));
        std::fs::write(dir.path().join(BRANCH_FILE), body(None)).unwrap();
        assert_eq!(read_branch_file(dir.path()).unwrap().unwrap().name, "dev");
    }
}

/// Bounded test-only pause gate shared across store concurrency regression tests.
#[cfg(test)]
pub(in crate::store) struct BoundedGate {
    state: std::sync::Mutex<(bool, bool)>,
    cv: std::sync::Condvar,
}

#[cfg(test)]
impl BoundedGate {
    pub(in crate::store) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new((false, false)),
            cv: std::sync::Condvar::new(),
        })
    }

    pub(in crate::store) fn enter_and_wait(&self, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.0 = true;
        self.cv.notify_all();
        while !g.1 {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            let (next, res) = self
                .cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
            if res.timed_out() {
                break;
            }
        }
    }

    pub(in crate::store) fn wait_entered(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !g.0 {
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (next, res) = self
                .cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
            if res.timed_out() && !g.0 {
                return false;
            }
        }
        true
    }

    pub(in crate::store) fn release(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.1 = true;
        self.cv.notify_all();
    }

    #[must_use]
    pub(in crate::store) fn release_on_drop(self: &Arc<Self>) -> ReleaseOnDrop {
        ReleaseOnDrop(Arc::clone(self))
    }
}

#[cfg(test)]
pub(in crate::store) struct ReleaseOnDrop(Arc<BoundedGate>);

#[cfg(test)]
impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;
    use crate::guard::WriteOptions;
    use std::time::Instant;

    fn no_wait() -> WriteOptions {
        WriteOptions {
            no_wait: true,
            ..Default::default()
        }
    }

    #[test]
    fn resident_source_lookup_honors_each_lock_and_retired_membership() {
        let main = Store::in_memory(Default::default());
        let info = main.create_branch("member", &Default::default()).unwrap();
        let set = main.branching.set().unwrap();
        let table = set.table.lock();
        assert!(matches!(
            main.try_resident_branch(info.id, &no_wait()),
            Err(Error::WriterBusy)
        ));
        let expired = WriteOptions {
            deadline: Some(Instant::now() + std::time::Duration::from_millis(20)),
            ..Default::default()
        };
        let started = Instant::now();
        assert!(matches!(
            main.try_resident_branch(info.id, &expired),
            Err(Error::Timeout)
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        drop(table);
        let stores = set.stores.lock();
        assert!(matches!(
            main.try_resident_branch(info.id, &no_wait()),
            Err(Error::WriterBusy)
        ));
        drop(stores);
        assert!(
            main.try_resident_branch(main.branch_id(), &no_wait())
                .unwrap()
                .is_none()
        );
        let store = main
            .try_resident_branch(info.id, &no_wait())
            .unwrap()
            .unwrap();
        assert_eq!(store.branch_id(), info.id);
        // Simulate the interval after table publication and before the retired flag.
        let mut table = set.table.lock();
        let entry = table.branches.pop().unwrap();
        table.retired.push(entry);
        drop(table);
        assert!(
            main.try_resident_branch(info.id, &no_wait())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn normalize_with_and_listed_with_match_unlimited_and_honor_uncapped_controls() {
        use crate::history::{HistoryOptions, ReadLimit};
        use std::sync::atomic::AtomicBool;

        let main = Store::in_memory(Default::default());
        let dev = main.create_branch("dev", &Default::default()).unwrap();
        let set = main.owned_set().unwrap();
        let commit = CommitRef {
            branch_id: dev.id,
            seq: dev.from.unwrap().seq,
        };
        let options = HistoryOptions::default();
        let uncapped = ReadLimit {
            options: &options,
            memory: None,
            held: 0,
        };
        assert_eq!(
            set.normalize(commit),
            set.normalize_with(commit, &uncapped).unwrap()
        );
        assert!(
            main.listed_with(dev.id, &crate::budgeted::Unlimited)
                .is_ok()
        );
        assert!(main.listed_with(dev.id, &uncapped).is_ok());
        assert!(main.listed_with(uuid::Uuid::new_v4(), &uncapped).is_err());

        let cancel = Arc::new(AtomicBool::new(true));
        let cancel_opts = HistoryOptions {
            cancel: Some(cancel),
            deadline: None,
        };
        let cancelled = ReadLimit {
            options: &cancel_opts,
            memory: None,
            held: 0,
        };
        assert!(matches!(
            set.normalize_with(commit, &cancelled),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            main.listed_with(dev.id, &cancelled),
            Err(Error::Cancelled)
        ));

        let expired_opts = HistoryOptions {
            cancel: None,
            deadline: Some(Instant::now() - std::time::Duration::from_secs(1)),
        };
        let timed_out = ReadLimit {
            options: &expired_opts,
            memory: None,
            held: 0,
        };
        assert!(matches!(
            set.normalize_with(commit, &timed_out),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            main.listed_with(dev.id, &timed_out),
            Err(Error::Timeout)
        ));
    }

    #[test]
    fn a_branch_incarnation_tells_a_rename_away_and_back() {
        let main = Store::in_memory(Default::default());
        assert_eq!(
            main.branch_incarnation(MAIN).unwrap(),
            (main.dataset_id(), 0)
        );
        let dev = main
            .create_branch("dev", &BranchOptions::default())
            .unwrap();
        assert_eq!(main.branch_incarnation("dev").unwrap(), (dev.id, 0));
        main.rename_branch("dev", "away").unwrap();
        assert!(main.branch_incarnation("dev").is_err());
        main.rename_branch("away", "dev").unwrap();
        assert_eq!(main.branch_incarnation("dev").unwrap(), (dev.id, 2));
    }

    #[test]
    fn rename_epochs_removed_on_branch_delete_and_retire() {
        let main = Store::in_memory(Default::default());
        let b1 = main
            .create_branch("ep-a", &BranchOptions::default())
            .unwrap();
        main.rename_branch("ep-a", "ep-b").unwrap();
        let set = main.owned_set().unwrap();
        assert_eq!(set.rename_epochs.read().get(&b1.id).copied(), Some(1));
        main.delete_branch("ep-b", false).unwrap();
        assert!(
            !set.rename_epochs.read().contains_key(&b1.id),
            "deleted branch UUID must be removed from rename_epochs"
        );

        let parent = main
            .create_branch("ep-parent", &BranchOptions::default())
            .unwrap();
        main.rename_branch("ep-parent", "ep-parent-r").unwrap();
        let child = main
            .create_branch(
                "ep-child",
                &BranchOptions {
                    from: "ep-parent-r".to_string(),
                    ..Default::default()
                },
            )
            .unwrap();
        main.rename_branch("ep-child", "ep-child-r").unwrap();
        assert_eq!(set.rename_epochs.read().get(&parent.id).copied(), Some(1));
        assert_eq!(set.rename_epochs.read().get(&child.id).copied(), Some(1));

        main.delete_branch_with(
            "ep-parent-r",
            &branch::DeleteOptions {
                force: true,
                reparent: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            !set.rename_epochs.read().contains_key(&parent.id),
            "retired branch UUID must be removed from rename_epochs"
        );
        main.delete_branch("ep-child-r", false).unwrap();
        assert!(
            set.rename_epochs.read().is_empty(),
            "rename_epochs must be empty after all renamed branches are deleted and pruned"
        );
    }

    #[test]
    fn branch_existing_requires_and_validates_descriptor_on_cold_and_warm_members() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Store::open(&root, StoreOptions::default()).unwrap();
        let cold = main
            .create_branch("cold", &BranchOptions::default())
            .unwrap();
        let warm = main
            .create_branch("warm", &BranchOptions::default())
            .unwrap();
        // Close and reopen so `cold` starts cold in the open family while `warm` is cached.
        drop(main);

        let main = Store::open_existing(&root, StoreOptions::default(), None).unwrap();
        let _cached = main.branch("warm").unwrap();
        let cold_desc = root
            .join(BRANCHES_DIR)
            .join(cold.id.to_string())
            .join(BRANCH_FILE);
        let warm_desc = root
            .join(BRANCHES_DIR)
            .join(warm.id.to_string())
            .join(BRANCH_FILE);
        let cold_orig = std::fs::read(&cold_desc).unwrap();
        let warm_orig = std::fs::read(&warm_desc).unwrap();

        // Cold member: missing descriptor is refused and does not cache the member.
        std::fs::remove_file(&cold_desc).unwrap();
        assert!(matches!(
            main.branch_existing("cold"),
            Err(Error::Corrupt(_))
        ));
        assert!(
            !main
                .owned_set()
                .unwrap()
                .stores
                .lock()
                .contains_key(&cold.id)
        );

        // Cold member: mismatched immutable descriptor is refused.
        let mut wrong_cold: serde_json::Value = serde_json::from_slice(&cold_orig).unwrap();
        wrong_cold["ordinal"] = serde_json::json!(999);
        std::fs::write(&cold_desc, serde_json::to_vec(&wrong_cold).unwrap()).unwrap();
        assert!(matches!(
            main.branch_existing("cold"),
            Err(Error::Corrupt(_))
        ));
        std::fs::write(&cold_desc, &cold_orig).unwrap();
        assert!(main.branch_existing("cold").is_ok());

        // Warm (cached) member: missing descriptor is refused under the held lock.
        std::fs::remove_file(&warm_desc).unwrap();
        assert!(matches!(
            main.branch_existing("warm"),
            Err(Error::Corrupt(_))
        ));

        // Warm (cached) member: mismatched immutable descriptor is refused.
        let mut wrong_warm: serde_json::Value = serde_json::from_slice(&warm_orig).unwrap();
        wrong_warm["id"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
        std::fs::write(&warm_desc, serde_json::to_vec(&wrong_warm).unwrap()).unwrap();
        assert!(matches!(
            main.branch_existing("warm"),
            Err(Error::Corrupt(_))
        ));

        // Restoring the descriptor with a stale display name after a rename still succeeds.
        std::fs::write(&warm_desc, &warm_orig).unwrap();
        main.rename_branch("warm", "renamed").unwrap();
        std::fs::write(&warm_desc, &warm_orig).unwrap();
        assert!(main.branch_existing("renamed").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn existing_open_confines_symlinks_and_current_to_family() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let outside_sentinel = outside.join("sentinel.txt");
        let sentinel_bytes = b"do-not-touch-external-file\n";
        std::fs::write(&outside_sentinel, sentinel_bytes).unwrap();

        let main = Store::open(&root, StoreOptions::default()).unwrap();
        let branch = main
            .create_branch("review", &BranchOptions::default())
            .unwrap();
        drop(main);

        let member = root.join(BRANCHES_DIR).join(branch.id.to_string());
        let saved_lock = std::fs::read(root.join("sparkles.lock")).unwrap();
        let saved_current = std::fs::read(root.join("CURRENT")).unwrap();

        // 1. Symlinked root lock must be refused without truncating external target.
        std::fs::remove_file(root.join("sparkles.lock")).unwrap();
        symlink(&outside_sentinel, root.join("sparkles.lock")).unwrap();
        assert!(matches!(
            Store::open_existing(&root, StoreOptions::default(), None),
            Err(Error::Corrupt(_))
        ));
        assert_eq!(std::fs::read(&outside_sentinel).unwrap(), sentinel_bytes);
        std::fs::remove_file(root.join("sparkles.lock")).unwrap();
        std::fs::write(root.join("sparkles.lock"), &saved_lock).unwrap();

        // 2. Out-of-namespace CURRENT (../outside) must be refused without modifying outside.
        std::fs::write(root.join("CURRENT"), b"../outside\n").unwrap();
        assert!(matches!(
            Store::open_existing(&root, StoreOptions::default(), None),
            Err(Error::Corrupt(_))
        ));
        assert_eq!(std::fs::read(&outside_sentinel).unwrap(), sentinel_bytes);
        std::fs::write(root.join("CURRENT"), &saved_current).unwrap();

        // 3. Symlinked member lock must be refused without modifying external target.
        let member_lock = member.join("sparkles.lock");
        let saved_member_lock = std::fs::read(&member_lock).ok();
        let _ = std::fs::remove_file(&member_lock);
        symlink(&outside_sentinel, &member_lock).unwrap();
        let open_main = Store::open_existing(&root, StoreOptions::default(), None).unwrap();
        assert!(matches!(
            open_main.branch_existing("review"),
            Err(Error::Corrupt(_))
        ));
        drop(open_main);
        assert_eq!(std::fs::read(&outside_sentinel).unwrap(), sentinel_bytes);
        std::fs::remove_file(&member_lock).unwrap();
        if let Some(bytes) = saved_member_lock {
            std::fs::write(&member_lock, bytes).unwrap();
        }

        // 4. Symlinked `branches` directory must be refused before scratch cleanup.
        let outside_branches = dir.path().join("outside-branches");
        let outside_create = outside_branches.join(".create-scratch");
        let outside_deleting = outside_branches.join("stale.deleting");
        std::fs::create_dir_all(&outside_create).unwrap();
        std::fs::create_dir_all(&outside_deleting).unwrap();
        let create_file = outside_create.join("keep.txt");
        let deleting_file = outside_deleting.join("keep.txt");
        std::fs::write(&create_file, sentinel_bytes).unwrap();
        std::fs::write(&deleting_file, sentinel_bytes).unwrap();
        let saved_branches = dir.path().join("saved-branches");
        std::fs::rename(root.join(BRANCHES_DIR), &saved_branches).unwrap();
        symlink(&outside_branches, root.join(BRANCHES_DIR)).unwrap();
        assert!(matches!(
            Store::open_existing(&root, StoreOptions::default(), None),
            Err(Error::Corrupt(_))
        ));
        assert_eq!(std::fs::read(&create_file).unwrap(), sentinel_bytes);
        assert_eq!(std::fs::read(&deleting_file).unwrap(), sentinel_bytes);
        std::fs::remove_file(root.join(BRANCHES_DIR)).unwrap();
        std::fs::rename(&saved_branches, root.join(BRANCHES_DIR)).unwrap();

        // 5. Symlinked member directory must be refused without touching external dir.
        let outside_member = dir.path().join("outside-member");
        std::fs::create_dir_all(&outside_member).unwrap();
        let outside_member_branch = outside_member.join(BRANCH_FILE);
        let member_desc_bytes = std::fs::read(member.join(BRANCH_FILE)).unwrap();
        std::fs::write(&outside_member_branch, &member_desc_bytes).unwrap();
        let saved_member = dir.path().join("saved-member");
        std::fs::rename(&member, &saved_member).unwrap();
        symlink(&outside_member, &member).unwrap();
        let open_main = Store::open_existing(&root, StoreOptions::default(), None).unwrap();
        assert!(matches!(
            open_main.branch_existing("review"),
            Err(Error::Corrupt(_))
        ));
        drop(open_main);
        assert_eq!(
            std::fs::read(&outside_member_branch).unwrap(),
            member_desc_bytes
        );
        assert!(!outside_member.join("sparkles.lock").exists());
        std::fs::remove_file(&member).unwrap();
        std::fs::rename(&saved_member, &member).unwrap();
    }

    #[test]
    fn branch_existing_validates_descriptor_under_member_lock_before_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Store::open(&root, StoreOptions::default()).unwrap();
        let cold = main
            .create_branch("cold", &BranchOptions::default())
            .unwrap();
        {
            let branch = main.branch("cold").unwrap();
            crate::sparql::update::update(
                &branch,
                "INSERT DATA { <urn:s> <urn:p> \"seeded\" }",
                &Default::default(),
            )
            .unwrap();
        }
        drop(main);

        let member = root.join(BRANCHES_DIR).join(cold.id.to_string());
        let gen_name = std::fs::read_to_string(member.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let wal_path = member.join(&gen_name).join("wal.log");
        let mut torn_wal = std::fs::read(&wal_path).unwrap();
        torn_wal.extend_from_slice(b"torn-tail-bytes");
        std::fs::write(&wal_path, &torn_wal).unwrap();

        let main = Store::open_existing(&root, StoreOptions::default(), None).unwrap();
        let desc_path = member.join(BRANCH_FILE);
        let saved_desc = std::fs::read(&desc_path).unwrap();
        let tamper_path = desc_path.clone();
        // Mutate the descriptor right at the lock-acquisition boundary, after pre-lock
        // checks passed and before startup recovery reads configuration_origin or WAL.
        super::lock_tests::set_after_open(move || {
            let mut wrong: serde_json::Value = serde_json::from_slice(&saved_desc).unwrap();
            wrong["ordinal"] = serde_json::json!(999);
            std::fs::write(&tamper_path, serde_json::to_vec(&wrong).unwrap()).unwrap();
        });

        assert!(matches!(
            main.branch_existing("cold"),
            Err(Error::Corrupt(_))
        ));
        assert!(
            !main
                .owned_set()
                .unwrap()
                .stores
                .lock()
                .contains_key(&cold.id),
            "rejected cold member must not be cached"
        );
        assert_eq!(
            std::fs::read(&wal_path).unwrap(),
            torn_wal,
            "descriptor check under the member lock must run before WAL tail recovery"
        );
    }

    #[cfg(unix)]
    #[test]
    fn startup_recovery_confines_tmp_delta_vocab_and_merges_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let outside = tempfile::tempdir().unwrap();
        let sentinel_bytes = b"external-recovery-sentinel-must-stay-byte-identical\n";

        let main = Store::open(&root, StoreOptions::default()).unwrap();
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"root\" }",
            &Default::default(),
        )
        .unwrap();
        let branch = main
            .create_branch("review", &BranchOptions::default())
            .unwrap();
        drop(main);

        let member = root.join(BRANCHES_DIR).join(branch.id.to_string());
        let stale_desc = std::fs::read(member.join(BRANCH_FILE)).unwrap();

        // 1. Symlinked branch.tmp during stale rename recovery must not overwrite sentinel.
        let main = Store::open(&root, StoreOptions::default()).unwrap();
        main.rename_branch("review", "renamed").unwrap();
        drop(main);
        std::fs::write(member.join(BRANCH_FILE), &stale_desc).unwrap();
        let tmp_sentinel = outside.path().join("tmp-sentinel.txt");
        std::fs::write(&tmp_sentinel, sentinel_bytes).unwrap();
        let branch_tmp = member.join("branch.tmp");
        symlink(&tmp_sentinel, &branch_tmp).unwrap();
        let reopened = Store::open_existing(&root, StoreOptions::default(), None).unwrap();
        drop(reopened);
        assert_eq!(std::fs::read(&tmp_sentinel).unwrap(), sentinel_bytes);
        assert_eq!(std::fs::read(member.join(BRANCH_FILE)).unwrap(), stale_desc);
        // Replacing the symlink with an ordinary stale regular temp file recovers cleanly.
        std::fs::remove_file(&branch_tmp).unwrap();
        std::fs::write(&branch_tmp, b"stale-regular-temp").unwrap();
        let reopened = Store::open_existing(&root, StoreOptions::default(), None).unwrap();
        drop(reopened);
        let recovered: BranchFile =
            serde_json::from_slice(&std::fs::read(member.join(BRANCH_FILE)).unwrap()).unwrap();
        assert_eq!(recovered.name, "renamed");
        assert!(!branch_tmp.exists());

        // 2. Symlinked delta.vocab with trailing bytes must not be truncated by settle().
        let gen_name = std::fs::read_to_string(root.join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let dvocab_path = root.join(&gen_name).join("delta.vocab");
        let saved_dvocab = std::fs::read(&dvocab_path).unwrap();
        let dvocab_sentinel = outside.path().join("dvocab-sentinel.bin");
        let mut dvocab_sentinel_bytes = saved_dvocab.clone();
        dvocab_sentinel_bytes.extend_from_slice(b"trailing-bytes-would-be-truncated");
        std::fs::write(&dvocab_sentinel, &dvocab_sentinel_bytes).unwrap();
        std::fs::remove_file(&dvocab_path).unwrap();
        symlink(&dvocab_sentinel, &dvocab_path).unwrap();
        assert!(matches!(
            Store::open_existing(&root, StoreOptions::default(), None),
            Err(Error::Corrupt(_))
        ));
        assert!(matches!(
            Store::open(&root, StoreOptions::default()),
            Err(Error::Corrupt(_))
        ));
        assert_eq!(
            std::fs::read(&dvocab_sentinel).unwrap(),
            dvocab_sentinel_bytes
        );
        std::fs::remove_file(&dvocab_path).unwrap();
        std::fs::write(&dvocab_path, &saved_dvocab).unwrap();

        // 3. Symlinked merges.bin with torn bytes must not be truncated by MergeLog::open.
        let merges_path = root.join(MERGES_FILE);
        let merges_sentinel = outside.path().join("merges-sentinel.bin");
        let torn_merges = b"torn-merge-record-bytes-for-truncation";
        std::fs::write(&merges_sentinel, torn_merges).unwrap();
        let _ = std::fs::remove_file(&merges_path);
        symlink(&merges_sentinel, &merges_path).unwrap();
        assert!(matches!(
            Store::open_existing(&root, StoreOptions::default(), None),
            Err(Error::Corrupt(_))
        ));
        assert!(matches!(
            Store::open(&root, StoreOptions::default()),
            Err(Error::Corrupt(_))
        ));
        assert_eq!(std::fs::read(&merges_sentinel).unwrap(), torn_merges);
        // Ordinary regular merges.bin with torn bytes inside the family still recovers.
        std::fs::remove_file(&merges_path).unwrap();
        std::fs::write(&merges_path, torn_merges).unwrap();
        let reopened = Store::open_existing(&root, StoreOptions::default(), None).unwrap();
        drop(reopened);
        assert_eq!(std::fs::read(&merges_path).unwrap(), b"");
    }

    #[test]
    fn force_delete_branch_rejects_retained_handle_writes_and_serializes_active_writer() {
        use std::sync::mpsc;
        use std::time::Duration;

        for persistent in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let opts = StoreOptions {
                group_commit: persistent,
                ..StoreOptions::default()
            };
            let main = Arc::new(if persistent {
                Store::open(&dir.path().join("db"), opts).unwrap()
            } else {
                Store::in_memory(opts)
            });
            crate::sparql::update::update(
                &main,
                "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
                &Default::default(),
            )
            .unwrap();

            // (a) Retained handle writes after `delete_branch(..., force: true)` must fail cleanly.
            let info = main
                .create_branch("dev", &BranchOptions::default())
                .unwrap();
            let dev = main.branch("dev").unwrap();
            let existing_quad = {
                let mut tx = dev.write();
                let s = tx
                    .intern(&oxrdf::Term::NamedNode(
                        oxrdf::NamedNode::new("urn:existing-s").unwrap(),
                    ))
                    .unwrap();
                let p = tx
                    .intern(&oxrdf::Term::NamedNode(
                        oxrdf::NamedNode::new("urn:existing-p").unwrap(),
                    ))
                    .unwrap();
                let o = tx
                    .intern(&oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(
                        "existing-o",
                    )))
                    .unwrap();
                tx.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
                tx.commit().unwrap();
                [s, p, o, Id::DEFAULT_GRAPH]
            };
            let head_before = dev.head_commit().seq;

            main.delete_branch("dev", true).unwrap();
            assert!(dev.branching.deleted.load(Ordering::Acquire));
            assert!(dev.writer.lock().poisoned);
            if persistent {
                let branch_dir = dir
                    .path()
                    .join("db")
                    .join(BRANCHES_DIR)
                    .join(info.id.to_string());
                assert!(!branch_dir.exists(), "branch dir must be removed");
                assert!(
                    !branch_dir.with_extension("deleting").exists(),
                    "doomed deleting dir must not linger"
                );
            }

            for kind in [
                CommitKind::Transaction,
                CommitKind::Update,
                CommitKind::Merge,
                CommitKind::Embed,
            ] {
                let err = dev
                    .try_write_with(kind, Default::default())
                    .err()
                    .expect("try_write_with on deleted branch must fail");
                assert_eq!(err.code(), "no-such-branch", "{err:?}");

                let mut tx = dev.write_as(kind);
                let intern_err = tx
                    .intern(&oxrdf::Term::NamedNode(
                        oxrdf::NamedNode::new("urn:new-after-delete").unwrap(),
                    ))
                    .expect_err("intern on deleted branch must fail");
                assert_eq!(intern_err.code(), "no-such-branch", "{intern_err:?}");
                // Mutating with already-interned IDs and calling commit must also fail.
                tx.delete(existing_quad).unwrap();
                let commit_err = tx.commit().expect_err("commit on deleted branch must fail");
                assert_eq!(commit_err.code(), "no-such-branch", "{commit_err:?}");
            }
            let upd_err = crate::sparql::update::update(
                &dev,
                "INSERT DATA { <urn:after> <urn:p> \"nope\" }",
                &Default::default(),
            )
            .expect_err("SPARQL update on deleted branch must fail");
            assert_eq!(upd_err.code(), "no-such-branch", "{upd_err:?}");
            let compact_err = dev
                .compact()
                .expect_err("compact on deleted branch must fail");
            assert_eq!(compact_err.code(), "no-such-branch", "{compact_err:?}");
            assert_eq!(dev.head_commit().seq, head_before);

            // (b) Already-admitted writer held across `delete_branch(..., force: true)`:
            // deletion linearizes first, writer fails cleanly on commit, and directory is gone.
            let info2 = main
                .create_branch("active", &BranchOptions::default())
                .unwrap();
            let active = main.branch("active").unwrap().shared().unwrap();
            let (locked_tx, locked_rx) = mpsc::channel();
            let (commit_tx, commit_rx) = mpsc::channel();
            let active_writer = active.clone();
            let writer_thread = std::thread::spawn(move || {
                let mut txn = active_writer
                    .try_write_with(CommitKind::Update, Default::default())
                    .unwrap();
                let s = txn
                    .intern(&oxrdf::Term::NamedNode(
                        oxrdf::NamedNode::new("urn:raced-s").unwrap(),
                    ))
                    .unwrap();
                let p = txn
                    .intern(&oxrdf::Term::NamedNode(
                        oxrdf::NamedNode::new("urn:raced-p").unwrap(),
                    ))
                    .unwrap();
                let o = txn
                    .intern(&oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(
                        "raced-o",
                    )))
                    .unwrap();
                txn.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
                locked_tx.send(()).unwrap();
                // Wait until delete_branch has committed the table and marked `deleted`.
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !active_writer.branching.deleted.load(Ordering::Acquire) {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "delete_branch should commit table without waiting on an uncommitted writer"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                let res = txn.commit();
                commit_tx.send(res).unwrap();
            });

            locked_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("writer thread should acquire writer lock");
            let main_del = main.clone();
            let del_thread = std::thread::spawn(move || main_del.delete_branch("active", true));

            let commit_res = commit_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("writer commit should complete without deadlock");
            writer_thread.join().unwrap();
            del_thread.join().unwrap().unwrap();

            let err = commit_res.expect_err("admitted writer must fail after forced deletion");
            assert_eq!(err.code(), "no-such-branch", "{err:?}");
            assert!(active.writer.lock().poisoned);
            if persistent {
                let branch_dir = dir
                    .path()
                    .join("db")
                    .join(BRANCHES_DIR)
                    .join(info2.id.to_string());
                assert!(!branch_dir.exists());
            }

            // (c) Persistent group-commit racing with forced deletion:
            // - (c1) An enqueued commit that has not yet reached `write_prefix` when the
            //   tombstone commits must refuse cleanly (`no-such-branch`) without writing
            //   after deletion's commit point.
            // - (c2) A commit that has already synced its WAL (`group-synced`) must drain
            //   and finish publication before dir removal, after which later writes fail.
            if persistent {
                let info3 = main
                    .create_branch("grouped", &BranchOptions::default())
                    .unwrap();
                let grouped = main.branch("grouped").unwrap().shared().unwrap();
                let grouped_durable_before = grouped.snapshot().commit;
                let (enq_tx, enq_rx) = mpsc::channel();
                let (go_tx, go_rx) = mpsc::channel();
                let go_rx = Mutex::new(go_rx);
                grouped.set_failpoint(
                    "group-enqueued-writer-held",
                    Some(Arc::new(move |_| {
                        let _ = enq_tx.send(());
                        let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
                    })),
                );
                let g_writer = grouped.clone();
                let g_thread = std::thread::spawn(move || {
                    crate::sparql::update::update(
                        &g_writer,
                        "INSERT DATA { <urn:grouped> <urn:p> \"ok\" }",
                        &Default::default(),
                    )
                });
                enq_rx
                    .recv_timeout(Duration::from_secs(30))
                    .expect("grouped commit should pause after enqueue");

                let (del_committed_tx, del_committed_rx) = mpsc::channel();
                main.set_failpoint(
                    "branch-delete-committed",
                    Some(Arc::new(move |_| {
                        let _ = del_committed_tx.send(());
                    })),
                );
                let main_del3 = main.clone();
                let del_thread3 =
                    std::thread::spawn(move || main_del3.delete_branch("grouped", true));
                del_committed_rx
                    .recv_timeout(Duration::from_secs(30))
                    .expect("deletion should commit tombstone before unsynced group writes");
                main.set_failpoint("branch-delete-committed", None);
                go_tx.send(()).unwrap();

                let g_res = g_thread.join().unwrap();
                del_thread3.join().unwrap().unwrap();
                grouped.set_failpoint("group-enqueued-writer-held", None);
                let g_err = g_res.expect_err(
                    "unsynced grouped commit resuming after tombstone must not publish",
                );
                assert_eq!(g_err.code(), "no-such-branch", "{g_err:?}");
                // Inspect the retained handle's writer state directly BEFORE any
                // subsequent head read or write can perform cleanup.
                {
                    let w = grouped.writer.lock();
                    assert!(w.poisoned, "deleted retained handle must poison writer");
                    assert!(w.tap.is_none(), "deleted retained handle must clear tap");
                    assert!(
                        w.staged.is_none(),
                        "rejected speculative snapshot must not remain in w.staged"
                    );
                    assert_eq!(
                        w.head.seq, grouped_durable_before,
                        "writer head must reconcile to durable commit after failed drain"
                    );
                }
                let after_err = crate::sparql::update::update(
                    &grouped,
                    "INSERT DATA { <urn:after-group> <urn:p> \"nope\" }",
                    &Default::default(),
                )
                .expect_err("subsequent write after drained forced delete must fail");
                assert_eq!(after_err.code(), "no-such-branch", "{after_err:?}");
                let branch_dir = dir
                    .path()
                    .join("db")
                    .join(BRANCHES_DIR)
                    .join(info3.id.to_string());
                assert!(!branch_dir.exists());

                // (c2) Already-synced grouped commit drains before dir removal.
                let info4 = main
                    .create_branch("grouped-synced", &BranchOptions::default())
                    .unwrap();
                let grouped4 = main.branch("grouped-synced").unwrap().shared().unwrap();
                let (sync_tx, sync_rx) = mpsc::channel();
                let (sgo_tx, sgo_rx) = mpsc::channel();
                let sgo_rx = Mutex::new(sgo_rx);
                grouped4.set_failpoint(
                    "group-synced",
                    Some(Arc::new(move |_| {
                        let _ = sync_tx.send(());
                        let _ = sgo_rx.lock().recv_timeout(Duration::from_secs(30));
                    })),
                );
                let g4_writer = grouped4.clone();
                let g4_thread = std::thread::spawn(move || {
                    crate::sparql::update::update(
                        &g4_writer,
                        "INSERT DATA { <urn:grouped-synced> <urn:p> \"ok\" }",
                        &Default::default(),
                    )
                });
                sync_rx
                    .recv_timeout(Duration::from_secs(30))
                    .expect("grouped commit should pause right after WAL sync");

                let main_del4 = main.clone();
                let del_thread4 =
                    std::thread::spawn(move || main_del4.delete_branch("grouped-synced", true));
                std::thread::sleep(Duration::from_millis(30));
                sgo_tx.send(()).unwrap();

                let g4_res = g4_thread.join().unwrap();
                del_thread4.join().unwrap().unwrap();
                grouped4.set_failpoint("group-synced", None);
                g4_res.expect("already-synced grouped commit must finish before dir removal");
                let branch_dir4 = dir
                    .path()
                    .join("db")
                    .join(BRANCHES_DIR)
                    .join(info4.id.to_string());
                assert!(!branch_dir4.exists());
            }
        }
    }

    #[test]
    fn retired_branch_refuses_all_commit_kinds_including_merge_and_embed() {
        let dir = tempfile::tempdir().unwrap();
        let main = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"root\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("parent", &BranchOptions::default())
            .unwrap();
        let parent = main.branch("parent").unwrap();
        let existing_quad = {
            let mut tx = parent.write();
            let s = tx
                .intern(&oxrdf::Term::NamedNode(
                    oxrdf::NamedNode::new("urn:parent-s").unwrap(),
                ))
                .unwrap();
            let p = tx
                .intern(&oxrdf::Term::NamedNode(
                    oxrdf::NamedNode::new("urn:parent-p").unwrap(),
                ))
                .unwrap();
            let o = tx
                .intern(&oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(
                    "parent-o",
                )))
                .unwrap();
            tx.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
            tx.commit().unwrap();
            [s, p, o, Id::DEFAULT_GRAPH]
        };
        main.create_branch(
            "child",
            &BranchOptions {
                from: "parent".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let head_before = parent.head_commit().seq;

        main.delete_branch_with(
            "parent",
            &branch::DeleteOptions {
                force: true,
                reparent: true,
                release_holds: false,
            },
        )
        .unwrap();
        assert!(parent.branching.retired.load(Ordering::Acquire));

        for kind in [
            CommitKind::Transaction,
            CommitKind::Update,
            CommitKind::Merge,
            CommitKind::Embed,
        ] {
            let cp_err = parent
                .check_protected(kind)
                .expect_err("check_protected must refuse every CommitKind on a retired branch");
            assert_eq!(cp_err.code(), "no-such-branch", "{kind:?}: {cp_err:?}");

            let tw_err = parent
                .try_write_with(kind, Default::default())
                .err()
                .expect("try_write_with must refuse every CommitKind on a retired branch");
            assert_eq!(tw_err.code(), "no-such-branch", "{kind:?}: {tw_err:?}");

            let mut tx = parent.write_as(kind);
            let tx_cp_err = tx
                .check_protected()
                .expect_err("WriteTxn::check_protected must refuse retired branch");
            assert_eq!(
                tx_cp_err.code(),
                "no-such-branch",
                "{kind:?}: {tx_cp_err:?}"
            );
            tx.delete(existing_quad).unwrap();
            let commit_err = tx
                .commit()
                .expect_err("commit must refuse every CommitKind on a retired branch");
            assert_eq!(
                commit_err.code(),
                "no-such-branch",
                "{kind:?}: {commit_err:?}"
            );
        }

        let compact_err = parent
            .compact()
            .expect_err("compact must refuse a retired branch");
        assert_eq!(compact_err.code(), "no-such-branch", "{compact_err:?}");
        assert_eq!(parent.head_commit().seq, head_before);

        // Child branch remains readable and writable through the retired parent's storage.
        let child = main.branch("child").unwrap();
        crate::sparql::update::update(
            &child,
            "INSERT DATA { <urn:child-s> <urn:p> \"ok\" }",
            &Default::default(),
        )
        .unwrap();
        let mut nq = Vec::new();
        child.dump_nquads(&mut nq).unwrap();
        let dumped = String::from_utf8(nq).unwrap();
        assert!(dumped.contains("parent-o") && dumped.contains("child-s"));
    }

    #[test]
    fn unload_member_keeps_only_the_member_gate_during_close() {
        struct OpenSibling {
            main: Weak<Store>,
            closing: uuid::Uuid,
            sibling: uuid::Uuid,
        }

        impl crate::guard::CommitGuard for OpenSibling {
            fn check(
                &self,
                _: &crate::guard::Candidate<'_>,
            ) -> Result<crate::guard::ValidationSummary> {
                unreachable!("no writes during unload")
            }

            fn describe(&self) -> String {
                "open a cold sibling on close".into()
            }

            fn close(&self, _: &CommitInfo, _: &Snapshot) {
                let main = self.main.upgrade().unwrap();
                let set = main.branch_set().unwrap();
                assert!(set.member_gate(self.closing).try_lock().is_none());
                let limit = crate::history::ReadLimit {
                    options: &crate::history::HistoryOptions {
                        deadline: Some(Instant::now() + std::time::Duration::from_secs(5)),
                        cancel: None,
                    },
                    memory: None,
                    held: 0,
                };
                assert!(matches!(
                    main.readonly_branch_snapshot_limited(self.closing, &At::Commit(0), &limit),
                    Err(Error::Conflict(_))
                ));
                // A queued writer must be able to run before the sibling takes a read lock.
                assert!(set.opening.try_write().is_some());
                set.open_store(self.sibling).unwrap();
                assert!(!set.unload_member(self.sibling));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let main = Store::open(dir.path(), Default::default()).unwrap();
        let closing = main.create_branch("left", &Default::default()).unwrap().id;
        let sibling = main.create_branch("right", &Default::default()).unwrap().id;
        drop(main);
        let main = Arc::new(Store::open(dir.path(), Default::default()).unwrap());
        let set = main.branch_set().unwrap();
        assert!(!set.stores.lock().contains_key(&sibling));
        set.open_store(closing)
            .unwrap()
            .set_guard(Some(Arc::new(OpenSibling {
                main: Arc::downgrade(&main),
                closing,
                sibling,
            })));
        assert!(set.unload_member(closing));
        assert!(set.stores.lock().contains_key(&sibling));
    }

    #[test]
    fn blocked_cold_member_does_not_hold_up_another_branch() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        {
            let main = Store::open(dir.path(), Default::default()).unwrap();
            for name in ["left", "right"] {
                main.create_branch(name, &Default::default()).unwrap();
            }
        }
        let main = Arc::new(Store::open(dir.path(), Default::default()).unwrap());
        let left = main.branch_id_of("left").unwrap();
        let right = main.branch_id_of("right").unwrap();
        let (paused, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        *main.owned_set().unwrap().open_after_table.lock() = Some(Arc::new(move |id| {
            if id == left {
                paused.send(()).unwrap();
                wait.lock().recv_timeout(Duration::from_secs(15)).unwrap();
            }
        }));
        let owner = main.clone();
        let first = std::thread::spawn(move || {
            owner.branch_existing_with_id("left", left).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(15)).unwrap();
        main.branch_existing_with_id("right", right).unwrap();
        release.send(()).unwrap();
        first.join().unwrap();
    }

    #[test]
    fn cold_branch_open_racing_with_force_delete_and_retire_cannot_publish() {
        use std::sync::mpsc;
        use std::time::Duration;

        for retire in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            {
                let main = Store::open(&root, StoreOptions::default()).unwrap();
                crate::sparql::update::update(
                    &main,
                    "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
                    &Default::default(),
                )
                .unwrap();
                main.create_branch("dev", &BranchOptions::default())
                    .unwrap();
                if retire {
                    main.create_branch(
                        "child",
                        &BranchOptions {
                            from: "dev".into(),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                }
            }

            // Reopen so `dev` is cold (absent from `set.stores`).
            let main = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
            let set = main.owned_set().unwrap().clone();
            let dev_id = set.entry("dev").unwrap().id;
            assert!(!set.stores.lock().contains_key(&dev_id));

            let (open_paused_tx, open_paused_rx) = mpsc::channel();
            let (open_go_tx, open_go_rx) = mpsc::channel();
            let open_go_rx = Mutex::new(open_go_rx);
            *set.open_after_table.lock() = Some(Arc::new(move |id| {
                if id == dev_id {
                    let _ = open_paused_tx.send(());
                    let _ = open_go_rx.lock().recv_timeout(Duration::from_secs(30));
                }
            }));

            let (del_paused_tx, del_paused_rx) = mpsc::channel();
            let (del_go_tx, del_go_rx) = mpsc::channel();
            let del_go_rx = Mutex::new(del_go_rx);
            main.set_failpoint(
                "branch-delete-committed",
                Some(Arc::new(move |_| {
                    let _ = del_paused_tx.send(());
                    let _ = del_go_rx.lock().recv_timeout(Duration::from_secs(30));
                })),
            );

            // 1. Start cold open of `dev`; pause right after reading the live table entry.
            let set_open = set.clone();
            let opener = std::thread::spawn(move || set_open.open_store(dev_id));
            open_paused_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("cold open should pause after table lookup");

            // 2. Start forced deletion / retirement; pause right after table commit.
            let main_del = main.clone();
            let deleter = std::thread::spawn(move || {
                main_del.delete_branch_with(
                    "dev",
                    &branch::DeleteOptions {
                        force: true,
                        reparent: retire,
                        release_holds: false,
                    },
                )
            });
            del_paused_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("deletion should commit table and pause at branch-delete-committed");

            // 3. Resume opener BEFORE deletion finishes cleanup.
            open_go_tx.send(()).unwrap();
            *set.open_after_table.lock() = None;
            let open_res = opener.join().unwrap();
            if retire {
                let handle = open_res.expect("retired branch remains openable for child reads");
                assert!(
                    handle.branching.retired.load(Ordering::Acquire),
                    "cold-opened handle must observe retirement before returning"
                );
                let err = crate::sparql::update::update(
                    &handle,
                    "INSERT DATA { <urn:late> <urn:p> \"nope\" }",
                    &Default::default(),
                )
                .expect_err("cold-opened retired handle must refuse writes");
                assert_eq!(err.code(), "no-such-branch", "{err:?}");
            } else {
                let err = open_res
                    .err()
                    .expect("cold open must fail once forced deletion commits table");
                assert_eq!(err.code(), "no-such-branch", "{err:?}");
                assert!(!set.stores.lock().contains_key(&dev_id));
            }

            // 4. Resume deletion and verify clean completion.
            del_go_tx.send(()).unwrap();
            deleter.join().unwrap().unwrap();
            main.set_failpoint("branch-delete-committed", None);
        }
    }

    #[test]
    fn compaction_paused_before_current_abandons_cleanly_on_force_retire() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        let parent_info = main
            .create_branch("parent", &BranchOptions::default())
            .unwrap();
        let parent = main.branch("parent").unwrap().shared().unwrap();
        crate::sparql::update::update(
            &parent,
            "INSERT DATA { <urn:p1> <urn:p> \"v1\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch(
            "child",
            &BranchOptions {
                from: "parent".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let gen_before = parent.snapshot().generation.name.clone();

        let (cmp_paused_tx, cmp_paused_rx) = mpsc::channel();
        let (cmp_go_tx, cmp_go_rx) = mpsc::channel();
        let cmp_go_rx = Mutex::new(cmp_go_rx);
        parent.set_failpoint(
            "compact-before-current",
            Some(Arc::new(move |_| {
                let _ = cmp_paused_tx.send(());
                let _ = cmp_go_rx.lock().recv_timeout(Duration::from_secs(30));
            })),
        );

        let parent_cmp = parent.clone();
        let compactor = std::thread::spawn(move || parent_cmp.compact_with(&Default::default()));
        cmp_paused_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("compaction should pause at compact-before-current");

        // Force-retire `parent` on another thread; wait until table commit marks `retired`.
        let main_del = main.clone();
        let deleter = std::thread::spawn(move || {
            main_del.delete_branch_with(
                "parent",
                &branch::DeleteOptions {
                    force: true,
                    reparent: true,
                    release_holds: false,
                },
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !parent.branching.retired.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "force-retire should commit table while compaction is paused before switch"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Resume compaction: it must abandon cleanly without switching CURRENT or poisoning.
        cmp_go_tx.send(()).unwrap();
        let report = compactor
            .join()
            .unwrap()
            .expect("compaction must abandon cleanly instead of failing mid-switch");
        deleter.join().unwrap().unwrap();
        parent.set_failpoint("compact-before-current", None);

        assert!(
            report.abandoned.is_some(),
            "expected compaction to be abandoned on retirement: {report:?}"
        );
        let on_disk_current = std::fs::read_to_string(
            root.join(BRANCHES_DIR)
                .join(parent_info.id.to_string())
                .join("CURRENT"),
        )
        .unwrap()
        .trim()
        .to_string();
        assert_eq!(
            on_disk_current,
            parent.snapshot().generation.name,
            "CURRENT on disk and live snapshot generation must remain in sync"
        );
        assert_eq!(on_disk_current, gen_before);
    }

    #[test]
    fn branch_commit_guard_reading_source_holds_does_not_deadlock_with_sibling_delete() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct HoldReadingGuard {
            main: Arc<Store>,
            entered: Mutex<Option<mpsc::Sender<()>>>,
            resume: Mutex<mpsc::Receiver<()>>,
        }

        impl crate::guard::CommitGuard for HoldReadingGuard {
            fn check(
                &self,
                _c: &crate::guard::Candidate<'_>,
            ) -> Result<crate::guard::ValidationSummary> {
                Ok(crate::guard::ValidationSummary::empty(
                    crate::guard::GuardStatus::Passed,
                    crate::guard::GuardMode::Reject,
                    crate::guard::Severity::Violation,
                ))
            }

            fn committed(&self, _seq: u64) {
                if let Some(tx) = self.entered.lock().take() {
                    let _ = tx.send(());
                    let _ = self.resume.lock().recv_timeout(Duration::from_secs(5));
                }
                let _ = self.main.source_holds().unwrap();
            }

            fn describe(&self) -> String {
                "hold-reading-guard".into()
            }
        }

        let main = Arc::new(Store::in_memory(StoreOptions::default()));
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("b1", &BranchOptions::default()).unwrap();
        main.create_branch("b2", &BranchOptions::default()).unwrap();
        main.create_branch("b3", &BranchOptions::default()).unwrap();

        let b1 = main.branch("b1").unwrap().shared().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        b1.set_guard(Some(Arc::new(HoldReadingGuard {
            main: main.clone(),
            entered: Mutex::new(Some(entered_tx)),
            resume: Mutex::new(resume_rx),
        })));

        let b1_commit = b1.clone();
        let commit_thread = std::thread::spawn(move || {
            crate::sparql::update::update(
                &b1_commit,
                "INSERT DATA { <urn:b1> <urn:p> \"ok\" }",
                &Default::default(),
            )
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("CommitGuard::committed should run");

        let main_del = main.clone();
        let del_thread = std::thread::spawn(move || main_del.delete_branch("b2", true));
        std::thread::sleep(Duration::from_millis(30));
        resume_tx.send(()).unwrap();

        let (c_tx, c_rx) = mpsc::channel();
        let (d_tx, d_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = c_tx.send(commit_thread.join());
        });
        std::thread::spawn(move || {
            let _ = d_tx.send(del_thread.join());
        });
        c_rx.recv_timeout(Duration::from_secs(5))
            .expect("commit with HoldReadingGuard must not deadlock")
            .unwrap()
            .unwrap();
        d_rx.recv_timeout(Duration::from_secs(5))
            .expect("sibling delete must not deadlock with HoldReadingGuard")
            .unwrap()
            .unwrap();

        // Merge preview progress callback deleting a third branch on the same thread must not deadlock.
        let main_cb = main.clone();
        let deleted = Arc::new(AtomicBool::new(false));
        let deleted_cb = deleted.clone();
        let mo = crate::branch::MergeOptions {
            progress: crate::task::Progress::new(move |_, msg| {
                if msg == "previewed" && !deleted_cb.swap(true, Ordering::SeqCst) {
                    main_cb.delete_branch("b3", true).unwrap();
                }
            }),
            ..Default::default()
        };
        main.preview_merge("b1", "main", &mo).unwrap();
        assert!(deleted.load(Ordering::SeqCst));
        assert!(main.branch("b3").is_err());
    }

    #[test]
    fn relink_progress_callback_force_delete_refuses_without_deadlock() {
        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.compact().unwrap();
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap();
        crate::sparql::update::update(
            &dev,
            "INSERT DATA { <urn:dev> <urn:p> \"v1\" }",
            &Default::default(),
        )
        .unwrap();
        drop(dev);
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:m2> <urn:p> \"v2\" }",
            &Default::default(),
        )
        .unwrap();
        main.compact().unwrap();

        let main_cb = main.clone();
        let delete_result: Arc<Mutex<Option<Result<()>>>> = Arc::new(Mutex::new(None));
        let delete_result_cb = delete_result.clone();
        let opts = super::compaction::CompactOptions {
            progress: Some(Arc::new(move |_| {
                let mut slot = delete_result_cb.lock();
                if slot.is_none() {
                    *slot = Some(main_cb.delete_branch("dev", true));
                }
            })),
            ..Default::default()
        };
        main.relink_branch("dev", &opts).unwrap();
        let err = delete_result
            .lock()
            .take()
            .expect("progress callback should have invoked delete_branch")
            .expect_err("same-thread forced delete inside compaction progress must refuse");
        assert!(matches!(err, Error::Conflict(_)), "{err:?}");
        assert!(main.branch("dev").is_ok());
    }

    #[test]
    fn retired_and_deleted_branch_refuse_prefix_and_metadata_writes_including_filter_race() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();

        let p_info = main
            .create_branch("parent", &BranchOptions::default())
            .unwrap();
        let parent = main.branch("parent").unwrap().shared().unwrap();
        parent.set_prefix("ex", "http://example.org/").unwrap();
        main.create_branch(
            "child",
            &BranchOptions {
                from: "parent".into(),
                ..Default::default()
            },
        )
        .unwrap();

        let prefixes_path = root
            .join(BRANCHES_DIR)
            .join(p_info.id.to_string())
            .join("prefixes.json");
        let prefixes_before = std::fs::read(&prefixes_path).unwrap();

        main.delete_branch_with(
            "parent",
            &branch::DeleteOptions {
                force: true,
                reparent: true,
                release_holds: false,
            },
        )
        .unwrap();

        assert_eq!(
            parent.set_prefix("late", "urn:late:").unwrap_err().code(),
            "no-such-branch"
        );
        assert_eq!(
            parent.remove_prefix("ex").unwrap_err().code(),
            "no-such-branch"
        );
        assert_eq!(
            parent
                .set_prefix_layer(BTreeMap::new(), BTreeSet::new())
                .unwrap_err()
                .code(),
            "no-such-branch"
        );
        assert_eq!(
            parent
                .add_prefixes(BTreeMap::from([("late2".into(), "urn:late2:".into())]))
                .unwrap_err()
                .code(),
            "no-such-branch"
        );
        assert_eq!(
            parent.set_compaction_settings(None).unwrap_err().code(),
            "no-such-branch"
        );
        assert_eq!(
            parent
                .set_role(crate::replication::Role::Demoted)
                .unwrap_err()
                .code(),
            "no-such-branch"
        );
        assert_eq!(std::fs::read(&prefixes_path).unwrap(), prefixes_before);

        // Filter-pause race: pause `add_prefixes` inside its prefix filter, retire the branch
        // to completion, then let the filter return `true` -> must refuse with zero file write.
        let p2_info = main
            .create_branch("parent2", &BranchOptions::default())
            .unwrap();
        let parent2 = main.branch("parent2").unwrap().shared().unwrap();
        parent2.set_prefix("ex", "http://example.org/").unwrap();
        main.create_branch(
            "child2",
            &BranchOptions {
                from: "parent2".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let prefixes2_path = root
            .join(BRANCHES_DIR)
            .join(p2_info.id.to_string())
            .join("prefixes.json");
        let prefixes2_before = std::fs::read(&prefixes2_path).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let go_rx = Mutex::new(go_rx);
        parent2.set_prefix_filter(Some(Arc::new(move |_| {
            let _ = entered_tx.send(());
            let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
            true
        })));

        let parent2_add = parent2.clone();
        let adder = std::thread::spawn(move || {
            parent2_add.add_prefixes(BTreeMap::from([("raced".into(), "urn:raced:".into())]))
        });
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("prefix filter should pause");

        main.delete_branch_with(
            "parent2",
            &branch::DeleteOptions {
                force: true,
                reparent: true,
                release_holds: false,
            },
        )
        .unwrap();
        go_tx.send(()).unwrap();
        let err = adder
            .join()
            .unwrap()
            .expect_err("add_prefixes resuming after retirement must fail");
        assert_eq!(err.code(), "no-such-branch", "{err:?}");
        assert_eq!(std::fs::read(&prefixes2_path).unwrap(), prefixes2_before);
    }

    #[test]
    fn txn_with_staged_prefix_filter_racing_with_force_delete_and_retire_never_publishes_after_commit_point()
     {
        use std::collections::BTreeMap;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();

        // Case 1: forced deletion without children while WriteTxn with INSERT + staged prefix
        // is blocked inside `prefix_filter`.
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        let (filter_entered_tx, filter_entered_rx) = mpsc::channel();
        let (filter_go_tx, filter_go_rx) = mpsc::channel();
        let filter_go_rx = Mutex::new(filter_go_rx);
        dev.set_prefix_filter(Some(Arc::new(move |_| {
            let _ = filter_entered_tx.send(());
            let _ = filter_go_rx.lock().recv_timeout(Duration::from_secs(30));
            true
        })));

        let dev_tx = dev.clone();
        let writer_handle = std::thread::spawn(move || {
            let mut txn = dev_tx
                .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
                .unwrap();
            let q = oxttl::NQuadsParser::new()
                .for_slice(b"<urn:late> <urn:p> \"should-not-commit\" .")
                .next()
                .unwrap()
                .unwrap();
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            txn.insert(ids).unwrap();
            txn.stage_prefixes(BTreeMap::from([("late".into(), "urn:late:".into())]));
            txn.commit()
        });
        filter_entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("staged-prefix filter should pause before publish");

        let (del_committed_tx, del_committed_rx) = mpsc::channel();
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                let _ = del_committed_tx.send(());
            })),
        );
        let main_del = main.clone();
        let deleter = std::thread::spawn(move || main_del.delete_branch("dev", true));
        del_committed_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("force-delete should commit tombstone while filter is paused");
        main.set_failpoint("branch-delete-committed", None);

        filter_go_tx.send(()).unwrap();
        let tx_err = writer_handle
            .join()
            .unwrap()
            .expect_err("transaction resuming after branch-delete-committed must not publish");
        assert_eq!(tx_err.code(), "no-such-branch", "{tx_err:?}");
        deleter.join().unwrap().unwrap();
        assert!(main.branch("dev").is_err());

        // Case 2: forced retirement with child (`reparent: true`) while WriteTxn is paused
        // inside `prefix_filter`.
        main.create_branch("parent", &BranchOptions::default())
            .unwrap();
        let parent = main.branch("parent").unwrap().shared().unwrap();
        main.create_branch(
            "child",
            &BranchOptions {
                from: "parent".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let head_before_retire = parent.head_commit().seq;

        let (p_entered_tx, p_entered_rx) = mpsc::channel();
        let (p_go_tx, p_go_rx) = mpsc::channel();
        let p_go_rx = Mutex::new(p_go_rx);
        parent.set_prefix_filter(Some(Arc::new(move |_| {
            let _ = p_entered_tx.send(());
            let _ = p_go_rx.lock().recv_timeout(Duration::from_secs(30));
            true
        })));

        let parent_tx = parent.clone();
        let parent_writer = std::thread::spawn(move || {
            let mut txn = parent_tx
                .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
                .unwrap();
            let q = oxttl::NQuadsParser::new()
                .for_slice(b"<urn:retired-late> <urn:p> \"nope\" .")
                .next()
                .unwrap()
                .unwrap();
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            txn.insert(ids).unwrap();
            txn.stage_prefixes(BTreeMap::from([("rlate".into(), "urn:rlate:".into())]));
            txn.commit()
        });
        p_entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("parent staged-prefix filter should pause before publish");

        let (ret_committed_tx, ret_committed_rx) = mpsc::channel();
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                let _ = ret_committed_tx.send(());
            })),
        );
        let main_ret = main.clone();
        let retirer = std::thread::spawn(move || {
            main_ret.delete_branch_with(
                "parent",
                &branch::DeleteOptions {
                    force: true,
                    reparent: true,
                    release_holds: false,
                },
            )
        });
        ret_committed_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("force-retire should commit table while filter is paused");
        main.set_failpoint("branch-delete-committed", None);

        p_go_tx.send(()).unwrap();
        let ret_tx_err = parent_writer
            .join()
            .unwrap()
            .expect_err("transaction resuming after forced retirement must not publish");
        assert_eq!(ret_tx_err.code(), "no-such-branch", "{ret_tx_err:?}");
        retirer.join().unwrap().unwrap();
        assert_eq!(
            parent.head_commit().seq,
            head_before_retire,
            "retired parent history must not advance after table transition"
        );

        // Case 3: `preview_merge` with an explicit `PublishHook::branch_metadata` hook
        // must release `metadata_publish_gate` before invoking `progress`.
        main.create_branch("src", &BranchOptions::default())
            .unwrap();
        main.create_branch("sib", &BranchOptions::default())
            .unwrap();
        let src = main.branch("src").unwrap().shared().unwrap();
        crate::sparql::update::update(
            &src,
            "INSERT DATA { <urn:src> <urn:p> \"v\" }",
            &Default::default(),
        )
        .unwrap();
        let main_cb = main.clone();
        let deleted = Arc::new(AtomicBool::new(false));
        let deleted_cb = deleted.clone();
        let mo = crate::branch::MergeOptions {
            write: crate::guard::WriteOptions {
                before_publish: Some(crate::guard::PublishHook::branch_metadata(|| Ok(()))),
                ..Default::default()
            },
            progress: crate::task::Progress::new(move |_, msg| {
                if msg == "previewed" && !deleted_cb.swap(true, Ordering::SeqCst) {
                    main_cb.delete_branch("sib", true).unwrap();
                }
            }),
            ..Default::default()
        };
        main.preview_merge("src", "main", &mo).unwrap();
        assert!(deleted.load(Ordering::SeqCst));
        assert!(main.branch("sib").is_err());
    }

    #[test]
    fn compaction_rekey_callback_reading_source_holds_does_not_deadlock_with_sibling_delete() {
        use crate::guard::{
            Candidate, CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary,
        };
        use std::sync::mpsc;
        use std::time::Duration;

        struct RekeyHoldsGuard {
            main: Arc<Store>,
            entered_tx: Mutex<Option<mpsc::Sender<()>>>,
            go_rx: Mutex<mpsc::Receiver<()>>,
        }
        impl CommitGuard for RekeyHoldsGuard {
            fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }
            fn rekey(&self, _: &Snapshot, _: &Snapshot) {
                if let Some(tx) = self.entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                let _ = self.go_rx.lock().recv_timeout(Duration::from_secs(30));
                let _ = self.main.source_holds().unwrap();
            }
            fn describe(&self) -> String {
                "rekey-holds-guard".into()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        main.create_branch("sib", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        crate::sparql::update::update(
            &dev,
            "INSERT DATA { <urn:dev> <urn:p> \"v1\" }",
            &Default::default(),
        )
        .unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        dev.set_guard(Some(Arc::new(RekeyHoldsGuard {
            main: main.clone(),
            entered_tx: Mutex::new(Some(entered_tx)),
            go_rx: Mutex::new(go_rx),
        })));

        let dev_compact = dev.clone();
        let compactor = std::thread::spawn(move || dev_compact.compact());
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("compaction should reach CommitGuard::rekey");

        // Hold `metadata_publish_gate` briefly so we can prove `delete_branch("sib", true)`
        // owns `holds.state` and is queued on `metadata_publish_gate.write()`, then release
        // only our helper read guard while `rekey` calls `main.source_holds()`.
        let set = main.owned_set().unwrap();
        let helper_gate = set.metadata_publish_gate.read_arc();
        let main_del = main.clone();
        let deleter = std::thread::spawn(move || main_del.delete_branch("sib", true));

        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while main.family.holds.state.try_lock().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "deleter should acquire holds.state and queue on metadata_publish_gate"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Let `rekey` call `main.source_holds()` while `deleter` holds `holds.state` and
        // is queued on `metadata_publish_gate.write()`, then drop our helper read guard.
        // If `rekey` still held `metadata_publish_gate` or `sib`'s fence, both threads
        // would deadlock here.
        go_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        drop(helper_gate);

        let (c_tx, c_rx) = mpsc::channel();
        let (d_tx, d_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = c_tx.send(compactor.join());
        });
        std::thread::spawn(move || {
            let _ = d_tx.send(deleter.join());
        });

        d_rx.recv_timeout(Duration::from_secs(30))
            .expect("sibling deletion must not deadlock with compaction rekey")
            .unwrap()
            .unwrap();
        c_rx.recv_timeout(Duration::from_secs(30))
            .expect("compaction rekey must not deadlock with sibling deletion")
            .unwrap()
            .unwrap();
        assert!(main.branch("sib").is_err());
        assert!(main.branch("dev").is_ok());

        // Part 2 (R3-5): Force-delete the compacting branch itself (`dev2`) while its
        // `rekey` callback is paused and then acquires `holds.state`. This directly tests
        // that `dev2`'s per-branch `publish_fence` was dropped before `rekey`.
        main.create_branch("dev2", &BranchOptions::default())
            .unwrap();
        let dev2 = main.branch("dev2").unwrap().shared().unwrap();
        crate::sparql::update::update(
            &dev2,
            "INSERT DATA { <urn:dev2> <urn:p> \"v2\" }",
            &Default::default(),
        )
        .unwrap();
        let (entered2_tx, entered2_rx) = mpsc::channel();
        let (go2_tx, go2_rx) = mpsc::channel();
        dev2.set_guard(Some(Arc::new(RekeyHoldsGuard {
            main: main.clone(),
            entered_tx: Mutex::new(Some(entered2_tx)),
            go_rx: Mutex::new(go2_rx),
        })));
        let dev2_compact = dev2.clone();
        let compactor2 = std::thread::spawn(move || dev2_compact.compact());
        entered2_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("dev2 compaction should reach CommitGuard::rekey");

        let helper_gate2 = set.metadata_publish_gate.read_arc();
        let main_del2 = main.clone();
        let deleter2 = std::thread::spawn(move || main_del2.delete_branch("dev2", true));

        let deadline2 = std::time::Instant::now() + Duration::from_secs(30);
        while main.family.holds.state.try_lock().is_some() {
            assert!(
                std::time::Instant::now() < deadline2,
                "self-deleter should acquire holds.state and queue on metadata_publish_gate"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        go2_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        drop(helper_gate2);

        let (c2_tx, c2_rx) = mpsc::channel();
        let (d2_tx, d2_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = c2_tx.send(compactor2.join());
        });
        std::thread::spawn(move || {
            let _ = d2_tx.send(deleter2.join());
        });

        d2_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("self-branch deletion must not deadlock with compaction rekey")
            .unwrap()
            .unwrap();
        c2_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("compaction rekey must not deadlock with self-branch deletion")
            .unwrap()
            .unwrap();
        assert!(main.branch("dev2").is_err());
    }

    #[test]
    fn compaction_rayon_worker_progress_callback_force_delete_refuses_without_deadlock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        crate::sparql::update::update(
            &dev,
            "INSERT DATA { <urn:dev1> <urn:p> \"v1\" . <urn:dev2> <urn:p> \"v2\" . }",
            &Default::default(),
        )
        .unwrap();

        let main_cb = main.clone();
        let delete_result: Arc<Mutex<Option<Result<()>>>> = Arc::new(Mutex::new(None));
        let delete_result_cb = delete_result.clone();
        let opts = super::compaction::CompactOptions {
            threads: Some(1),
            progress: Some(Arc::new(move |_| {
                let mut slot = delete_result_cb.lock();
                if slot.is_none() {
                    *slot = Some(main_cb.delete_branch("dev", true));
                }
            })),
            ..Default::default()
        };

        let dev_compact = dev.clone();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(dev_compact.compact_with(&opts));
        });
        done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("compaction with Rayon worker progress callback must not deadlock")
            .unwrap();

        let err = delete_result
            .lock()
            .take()
            .expect("Rayon worker progress callback should have invoked delete_branch")
            .expect_err("forced delete from compaction Rayon worker must return Conflict");
        assert!(matches!(err, Error::Conflict(_)), "{err:?}");
        assert!(main.branch("dev").is_ok());
    }

    /// The build threads count the merged rows, so their callback is as able to delete the
    /// branch that is compacted as the message callback is.
    #[test]
    fn compaction_merged_rows_callback_force_delete_refuses_without_deadlock() {
        use std::sync::mpsc;
        use std::time::Duration;

        for controlled in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            // only the streaming build of a flat index counts merged rows
            let main = Arc::new(
                Store::open(&dir.path().join("db"), crate::store::flat_options()).unwrap(),
            );
            crate::sparql::update::update(
                &main,
                "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
                &Default::default(),
            )
            .unwrap();
            // the rows that the merge counts are those of the old generation
            main.compact().unwrap();
            main.create_branch("dev", &BranchOptions::default())
                .unwrap();
            let dev = main.branch("dev").unwrap().shared().unwrap();
            crate::sparql::update::update(
                &dev,
                "INSERT DATA { <urn:dev1> <urn:p> \"v1\" . <urn:dev2> <urn:p> \"v2\" . }",
                &Default::default(),
            )
            .unwrap();

            let deleted: Arc<Mutex<Option<Result<()>>>> = Arc::new(Mutex::new(None));
            let delete = {
                let (main, deleted) = (main.clone(), deleted.clone());
                move || {
                    let mut slot = deleted.lock();
                    if slot.is_none() {
                        *slot = Some(main.delete_branch("dev", true));
                    }
                }
            };
            let mut opts = super::compaction::CompactOptions {
                threads: Some(1),
                partial: Some(super::PartialMode::Off),
                ..Default::default()
            };
            let mut ctl = crate::task::Control::none();
            if controlled {
                ctl.progress = crate::task::Progress::new(move |_, message: &str| {
                    if message.ends_with(" rows") {
                        delete();
                    }
                });
            } else {
                opts.merged_rows = Some(Arc::new(move |_, _| delete()));
            }

            let dev_compact = dev.clone();
            let (done_tx, done_rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = done_tx.send(dev_compact.compact_controlled(&opts, &ctl));
            });
            done_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("compaction with a merged-rows callback must not deadlock")
                .unwrap();

            let err = deleted
                .lock()
                .take()
                .expect("the merge should have counted its rows")
                .expect_err("forced delete from a build thread must return Conflict");
            assert!(matches!(err, Error::Conflict(_)), "{err:?}");
            assert!(main.branch("dev").is_ok());
        }
    }

    #[test]
    fn retired_branch_refuses_all_durable_replication_writes_and_generation_adoption() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();

        let p_info = main
            .create_branch("parent", &BranchOptions::default())
            .unwrap();
        let parent = main.branch("parent").unwrap().shared().unwrap();
        crate::sparql::update::update(
            &parent,
            "INSERT DATA { <urn:p1> <urn:p> \"v1\" }",
            &Default::default(),
        )
        .unwrap();
        // Compact so `parent` owns its own standalone generation for `replication_capture`.
        parent.compact().unwrap();
        parent
            .set_role(crate::replication::Role::Replica {
                primary: crate::replication::PrimaryRef {
                    url: "http://127.0.0.1:3030".into(),
                    dataset: "ds".into(),
                },
            })
            .unwrap();
        main.create_branch(
            "child",
            &BranchOptions {
                from: "parent".into(),
                ..Default::default()
            },
        )
        .unwrap();

        // Build a valid staged capture copy for `parent`'s UUID before retirement.
        let staged = tempfile::tempdir().unwrap();
        let cap = parent.replication_capture("retire-cap").unwrap();
        for f in &cap.files {
            let out = staged.path().join(&f.path);
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p).unwrap();
            }
            let mut buf = vec![0u8; f.len as usize];
            if !buf.is_empty() {
                let mut off = 0usize;
                while off < buf.len() {
                    let n = f.read_at(off as u64, &mut buf[off..]).unwrap();
                    assert!(n > 0);
                    off += n;
                }
            }
            std::fs::write(&out, &buf).unwrap();
        }
        drop(cap);

        let branch_dir = root.join(BRANCHES_DIR).join(p_info.id.to_string());
        let rep_path = branch_dir.join("replication.json");
        let current_path = branch_dir.join("CURRENT");

        main.delete_branch_with(
            "parent",
            &branch::DeleteOptions {
                force: true,
                reparent: true,
                release_holds: false,
            },
        )
        .unwrap();

        let rep_before = std::fs::read(&rep_path).unwrap();
        let current_before = std::fs::read(&current_path).unwrap();

        assert_eq!(
            parent
                .set_replication_settings_tag(Some("late".into()))
                .unwrap_err()
                .code(),
            "no-such-branch"
        );
        assert_eq!(
            parent
                .note_canonical_record_hash(1, [7u8; 32], true)
                .unwrap_err()
                .code(),
            "no-such-branch"
        );
        assert_eq!(
            parent
                .note_canonical_record_hash_for_epoch(1, [8u8; 32], true, parent.history_epoch())
                .unwrap_err()
                .code(),
            "no-such-branch"
        );
        assert_eq!(
            parent
                .record_follower("f1", 1, 1, None, None, 60_000)
                .unwrap_err()
                .code(),
            "no-such-branch"
        );
        assert_eq!(
            parent.adopt_generation(staged.path()).unwrap_err().code(),
            "no-such-branch"
        );

        assert_eq!(std::fs::read(&rep_path).unwrap(), rep_before);
        assert_eq!(std::fs::read(&current_path).unwrap(), current_before);
    }

    #[test]
    fn tracked_commit_intent_callbacks_do_not_deadlock_with_force_delete_and_retire_on_refusal() {
        use crate::guard::CommitIntent;
        use std::sync::atomic::AtomicU64;
        use std::sync::mpsc;
        use std::time::Duration;

        struct HoldCheckingIntent {
            main: Arc<Store>,
            entered_tx: Mutex<Option<mpsc::Sender<()>>>,
            go_rx: Mutex<mpsc::Receiver<()>>,
            persisted: AtomicU64,
            retired: AtomicU64,
        }
        impl CommitIntent for HoldCheckingIntent {
            fn persist(&self, seq: u64) -> Result<()> {
                self.persisted.store(seq, Ordering::SeqCst);
                if let Some(tx) = self.entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                let _ = self.go_rx.lock().recv_timeout(Duration::from_secs(30));
                let _ = self.main.source_holds()?;
                Ok(())
            }
            fn retire(&self, seq: u64) -> Result<()> {
                let _ = self.main.source_holds()?;
                self.retired.store(seq, Ordering::SeqCst);
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let intent = Arc::new(HoldCheckingIntent {
            main: main.clone(),
            entered_tx: Mutex::new(Some(entered_tx)),
            go_rx: Mutex::new(go_rx),
            persisted: AtomicU64::new(0),
            retired: AtomicU64::new(0),
        });

        let dev_u = dev.clone();
        let intent_u = intent.clone();
        let updater = std::thread::spawn(move || {
            crate::sparql::update::update_with_commit_hook(
                &dev_u,
                "INSERT DATA { <urn:tracked> <urn:p> \"v1\" }",
                &Default::default(),
                intent_u.as_ref(),
            )
        });
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("tracked update should pause inside CommitIntent::persist");

        let (del_committed_tx, del_committed_rx) = mpsc::channel();
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                let _ = del_committed_tx.send(());
            })),
        );
        let main_del = main.clone();
        let deleter = std::thread::spawn(move || main_del.delete_branch("dev", true));

        // Deletion must be able to acquire `holds.state`, `metadata_publish_gate`,
        // `table`, and `dev`'s `publish_fence` while `persist` is paused!
        del_committed_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("force-delete must commit tombstone while CommitIntent::persist is paused");
        main.set_failpoint("branch-delete-committed", None);

        go_tx.send(()).unwrap();
        let (u_tx, u_rx) = mpsc::channel();
        let (d_tx, d_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = u_tx.send(updater.join());
        });
        std::thread::spawn(move || {
            let _ = d_tx.send(deleter.join());
        });

        let u_err = u_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("tracked update must not deadlock with force-delete")
            .unwrap()
            .expect_err("tracked update resuming after deletion must refuse");
        assert_eq!(u_err.code(), "no-such-branch", "{u_err:?}");
        d_rx.recv_timeout(Duration::from_secs(30))
            .expect("force-delete must complete cleanly")
            .unwrap()
            .unwrap();
        let persisted_seq = intent.persisted.load(Ordering::SeqCst);
        assert!(persisted_seq > 0);
        assert_eq!(
            intent.retired.load(Ordering::SeqCst),
            persisted_seq,
            "refused tracked write must retire its persisted intent outside all gates"
        );
        assert!(main.branch("dev").is_err());
    }

    #[test]
    fn branch_metadata_hook_releases_gate_before_committed_and_runs_prefix_filter_first() {
        use crate::guard::{
            Candidate, CommitGuard, GuardMode, GuardStatus, PublishHook, Severity,
            ValidationSummary, WriteOptions,
        };
        use std::collections::BTreeMap;
        use std::sync::mpsc;
        use std::time::Duration;

        struct CommittedHoldsGuard {
            main: Arc<Store>,
            entered_tx: Mutex<Option<mpsc::Sender<()>>>,
            go_rx: Mutex<mpsc::Receiver<()>>,
        }
        impl CommitGuard for CommittedHoldsGuard {
            fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }
            fn committed(&self, _: u64) {
                if let Some(tx) = self.entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                let _ = self.go_rx.lock().recv_timeout(Duration::from_secs(30));
                let _ = self.main.source_holds().unwrap();
            }
            fn describe(&self) -> String {
                "committed-holds-guard".into()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        main.create_branch("sib1", &BranchOptions::default())
            .unwrap();
        main.create_branch("sib2", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        let set = main.owned_set().unwrap();

        // Part A: `CommitGuard::committed` calling `source_holds()` on a commit with an
        // explicit `PublishHook::branch_metadata` must not deadlock with sibling delete.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        dev.set_guard(Some(Arc::new(CommittedHoldsGuard {
            main: main.clone(),
            entered_tx: Mutex::new(Some(entered_tx)),
            go_rx: Mutex::new(go_rx),
        })));
        let dev_c = dev.clone();
        let committer = std::thread::spawn(move || {
            let mut txn = dev_c
                .try_write_with(
                    crate::commit::CommitKind::Transaction,
                    WriteOptions {
                        before_publish: Some(PublishHook::branch_metadata(|| Ok(()))),
                        ..Default::default()
                    },
                )
                .unwrap();
            let q = oxttl::NQuadsParser::new()
                .for_slice(b"<urn:m> <urn:p> \"v\" .")
                .next()
                .unwrap()
                .unwrap();
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            txn.insert(ids).unwrap();
            txn.commit()
        });
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("commit with branch_metadata hook should reach committed()");

        let helper_gate = set.metadata_publish_gate.read_arc();
        let main_del1 = main.clone();
        let deleter1 = std::thread::spawn(move || main_del1.delete_branch("sib1", true));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while main.family.holds.state.try_lock().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "deleter1 should hold holds.state and queue on metadata_publish_gate"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        go_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        drop(helper_gate);

        let (c_tx, c_rx) = mpsc::channel();
        let (d_tx, d_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = c_tx.send(committer.join());
        });
        std::thread::spawn(move || {
            let _ = d_tx.send(deleter1.join());
        });
        d_rx.recv_timeout(Duration::from_secs(30))
            .expect("sibling deletion must not deadlock with branch_metadata committed()")
            .unwrap()
            .unwrap();
        c_rx.recv_timeout(Duration::from_secs(30))
            .expect("branch_metadata commit must not deadlock with sibling deletion")
            .unwrap()
            .unwrap();
        dev.set_guard(None);

        // Part B: Prefix-only transaction with `PublishHook::branch_metadata` must run
        // `prefix_filter` BEFORE acquiring `metadata_publish_gate`.
        let (f_entered_tx, f_entered_rx) = mpsc::channel();
        let (f_go_tx, f_go_rx) = mpsc::channel();
        let f_go_rx = Mutex::new(f_go_rx);
        let main_f = main.clone();
        dev.set_prefix_filter(Some(Arc::new(move |_| {
            let _ = f_entered_tx.send(());
            let _ = f_go_rx.lock().recv_timeout(Duration::from_secs(30));
            let _ = main_f.source_holds().unwrap();
            true
        })));
        let dev_p = dev.clone();
        let prefix_tx = std::thread::spawn(move || {
            let mut txn = dev_p
                .try_write_with(
                    crate::commit::CommitKind::Transaction,
                    WriteOptions {
                        before_publish: Some(PublishHook::branch_metadata(|| Ok(()))),
                        ..Default::default()
                    },
                )
                .unwrap();
            txn.stage_prefixes(BTreeMap::from([("px".into(), "urn:px:".into())]));
            txn.commit()
        });
        f_entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("prefix-only txn should pause in prefix_filter");

        let helper_gate2 = set.metadata_publish_gate.read_arc();
        let main_del2 = main.clone();
        let deleter2 = std::thread::spawn(move || main_del2.delete_branch("sib2", true));
        let deadline2 = std::time::Instant::now() + Duration::from_secs(30);
        while main.family.holds.state.try_lock().is_some() {
            assert!(
                std::time::Instant::now() < deadline2,
                "deleter2 should hold holds.state and queue on metadata_publish_gate"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        f_go_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        drop(helper_gate2);

        let (p_tx, p_rx) = mpsc::channel();
        let (d2_tx, d2_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = p_tx.send(prefix_tx.join());
        });
        std::thread::spawn(move || {
            let _ = d2_tx.send(deleter2.join());
        });
        d2_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("sibling deletion must not deadlock with prefix-only branch_metadata txn")
            .unwrap()
            .unwrap();
        p_rx.recv_timeout(Duration::from_secs(30))
            .expect("prefix-only branch_metadata txn must not deadlock")
            .unwrap()
            .unwrap();
        assert_eq!(
            dev.prefixes().get("px").map(String::as_str),
            Some("urn:px:")
        );
    }

    #[test]
    fn compaction_skips_bound_prefixes_and_runs_filter_outside_writer_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        dev.set_prefix("ex", "http://example.org/").unwrap();
        crate::sparql::update::update(
            &dev,
            "INSERT DATA { <urn:d1> <urn:p> \"v1\" }",
            &Default::default(),
        )
        .unwrap();

        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = seen.clone();
        let dev_cb = dev.clone();
        dev.set_prefix_filter(Some(Arc::new(move |name| {
            // Calling `head_commit()` acquires `dev.writer`; if compaction called this
            // filter while holding `writer`, it would self-deadlock immediately.
            let _ = dev_cb.head_commit();
            seen_cb.lock().push(name.to_string());
            true
        })));

        let dev_c = dev.clone();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(dev_c.compact());
        });
        done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("compaction with prefix_filter reading head_commit must not deadlock")
            .unwrap();
        assert!(
            seen.lock().is_empty(),
            "compaction must skip already-bound prefixes before invoking prefix_filter, got {:?}",
            *seen.lock()
        );
    }

    #[test]
    fn in_flight_record_follower_paused_in_clock_cannot_write_after_forced_retirement() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();

        let p_info = main
            .create_branch("parent", &BranchOptions::default())
            .unwrap();
        let parent = main.branch("parent").unwrap().shared().unwrap();
        main.create_branch(
            "child",
            &BranchOptions {
                from: "parent".into(),
                ..Default::default()
            },
        )
        .unwrap();

        let (clk_entered_tx, clk_entered_rx) = mpsc::channel();
        let (clk_go_tx, clk_go_rx) = mpsc::channel();
        let clk_entered_tx = Mutex::new(Some(clk_entered_tx));
        let clk_go_rx = Mutex::new(clk_go_rx);
        parent.set_clock(Arc::new(move || {
            if let Some(tx) = clk_entered_tx.lock().take() {
                let _ = tx.send(());
                let _ = clk_go_rx.lock().recv_timeout(Duration::from_secs(30));
            }
            1_700_000_000_000
        }));

        let parent_f = parent.clone();
        let follower_thread =
            std::thread::spawn(move || parent_f.record_follower("f1", 1, 1, None, None, 60_000));
        clk_entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("record_follower should pause inside test clock");

        let (ret_committed_tx, ret_committed_rx) = mpsc::channel();
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                let _ = ret_committed_tx.send(());
            })),
        );
        let main_ret = main.clone();
        let retirer = std::thread::spawn(move || {
            main_ret.delete_branch_with(
                "parent",
                &branch::DeleteOptions {
                    force: true,
                    reparent: true,
                    release_holds: false,
                },
            )
        });
        ret_committed_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("force-retire should commit table while record_follower is paused in clock");
        main.set_failpoint("branch-delete-committed", None);

        clk_go_tx.send(()).unwrap();
        let err = follower_thread.join().unwrap().expect_err(
            "record_follower resuming after retirement must not write replication.json",
        );
        assert_eq!(err.code(), "no-such-branch", "{err:?}");
        retirer.join().unwrap().unwrap();

        let rep_path = root
            .join(BRANCHES_DIR)
            .join(p_info.id.to_string())
            .join("replication.json");
        if rep_path.exists() {
            let contents = std::fs::read_to_string(&rep_path).unwrap();
            assert!(
                !contents.contains("\"f1\""),
                "retired replication.json must not contain follower written after retirement: {contents}"
            );
        }
    }

    #[test]
    fn staged_prefix_commit_releases_prefix_locks_before_committed_and_retire() {
        use crate::guard::{
            Candidate, CommitGuard, CommitIntent, GuardMode, GuardStatus, Severity,
            ValidationSummary,
        };
        use std::collections::BTreeMap;
        use std::sync::atomic::AtomicU64;
        use std::sync::mpsc;
        use std::time::Duration;

        struct StagedCommittedGuard {
            main: Arc<Store>,
            entered_tx: Mutex<Option<mpsc::Sender<()>>>,
            go_rx: Mutex<mpsc::Receiver<()>>,
        }
        impl CommitGuard for StagedCommittedGuard {
            fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }
            fn committed(&self, _: u64) {
                if let Some(tx) = self.entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                let _ = self.go_rx.lock().recv_timeout(Duration::from_secs(30));
                let _ = self.main.source_holds().unwrap();
            }
            fn describe(&self) -> String {
                "staged-committed-guard".into()
            }
        }

        // Part A: Solo WAL transaction with a staged prefix pauses in `CommitGuard::committed`
        // while a second thread calls `dev.set_prefix(...)` and a third thread calls
        // `main.delete_branch("dev", true)`. Neither prefix locks nor publish fences may be
        // held during `committed()`, so all three threads complete without deadlocking.
        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        dev.set_guard(Some(Arc::new(StagedCommittedGuard {
            main: main.clone(),
            entered_tx: Mutex::new(Some(entered_tx)),
            go_rx: Mutex::new(go_rx),
        })));

        let dev_tx = dev.clone();
        let committer = std::thread::spawn(move || {
            let mut txn = dev_tx
                .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
                .unwrap();
            let q = oxttl::NQuadsParser::new()
                .for_slice(b"<urn:staged> <urn:p> \"v\" .")
                .next()
                .unwrap()
                .unwrap();
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            txn.insert(ids).unwrap();
            txn.stage_prefixes(BTreeMap::from([("st".into(), "urn:st:".into())]));
            txn.commit()
        });
        entered_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("staged-prefix commit should reach CommitGuard::committed");

        let dev_pref = dev.clone();
        let prefix_writer =
            std::thread::spawn(move || dev_pref.set_prefix("concurrent", "urn:concurrent:"));
        let main_del = main.clone();
        let deleter = std::thread::spawn(move || main_del.delete_branch("dev", true));

        // Give `set_prefix` and `delete_branch` time to contend on `publish_fence` /
        // `holds.state` before letting `committed()` acquire `holds.state`.
        std::thread::sleep(Duration::from_millis(30));
        go_tx.send(()).unwrap();

        let (c_tx, c_rx) = mpsc::channel();
        let (p_tx, p_rx) = mpsc::channel();
        let (d_tx, d_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = c_tx.send(committer.join());
        });
        std::thread::spawn(move || {
            let _ = p_tx.send(prefix_writer.join());
        });
        std::thread::spawn(move || {
            let _ = d_tx.send(deleter.join());
        });

        c_rx.recv_timeout(Duration::from_secs(30))
            .expect("staged-prefix commit must not deadlock with set_prefix + force-delete")
            .unwrap()
            .unwrap();
        let _ = p_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("concurrent set_prefix must not deadlock")
            .unwrap();
        d_rx.recv_timeout(Duration::from_secs(30))
            .expect("force-delete must not deadlock")
            .unwrap()
            .unwrap();

        // Part B: Early pre-write error in `publish_grouped` on a tracked transaction with a
        // staged prefix must drop `PreparedPrefixes` and fences before calling
        // `CommitIntent::retire`, so `retire` can read `prefixes()` and `source_holds()`.
        struct PrefixReadingIntent {
            main: Arc<Store>,
            branch: Arc<Store>,
            retired: AtomicU64,
        }
        impl CommitIntent for PrefixReadingIntent {
            fn persist(&self, _: u64) -> Result<()> {
                Ok(())
            }
            fn retire(&self, seq: u64) -> Result<()> {
                let _ = self.branch.prefixes();
                let _ = self.main.source_holds()?;
                self.retired.store(seq, Ordering::SeqCst);
                Ok(())
            }
        }

        let dir2 = tempfile::tempdir().unwrap();
        let main2 = Arc::new(
            Store::open(
                &dir2.path().join("db"),
                StoreOptions {
                    max_disk_bytes: Some(1),
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        main2
            .create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev2 = main2.branch("dev").unwrap().shared().unwrap();
        let intent = Arc::new(PrefixReadingIntent {
            main: main2.clone(),
            branch: dev2.clone(),
            retired: AtomicU64::new(0),
        });
        let dev2_tx = dev2.clone();
        let intent_tx = intent.clone();
        let (r_tx, r_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut txn = dev2_tx
                .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
                .unwrap();
            let q = oxttl::NQuadsParser::new()
                .for_slice(b"<urn:quota> <urn:p> \"exceeds\" .")
                .next()
                .unwrap()
                .unwrap();
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            txn.insert(ids).unwrap();
            txn.stage_prefixes(BTreeMap::from([("q".into(), "urn:q:".into())]));
            let _ = r_tx.send(txn.commit_with_hook(Some(intent_tx.as_ref())));
        });
        let err = r_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("retire reading branch.prefixes() must not self-deadlock on PreparedPrefixes")
            .expect_err("quota-exceeded write must fail before WAL write");
        assert!(matches!(err, Error::BudgetExceeded(_)), "{err:?}");
        assert_eq!(intent.retired.load(Ordering::SeqCst), 1);
        assert!(!dev2.prefixes().contains_key("q"));
    }

    #[test]
    fn add_prefixes_never_installs_binding_removed_between_filter_and_admission() {
        use std::collections::BTreeMap;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        dev.set_prefix("blocked", "urn:old:").unwrap();

        let (paused_tx, paused_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let paused_tx = Mutex::new(Some(paused_tx));
        let go_rx = Mutex::new(go_rx);
        dev.set_prefix_filter(Some(Arc::new(move |name| {
            if name == "blocked" {
                return false;
            }
            if name == "fresh"
                && let Some(tx) = paused_tx.lock().take()
            {
                let _ = tx.send(());
                let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
            }
            true
        })));

        let dev_add = dev.clone();
        let adder = std::thread::spawn(move || {
            dev_add.add_prefixes(BTreeMap::from([
                ("blocked".into(), "urn:new:".into()),
                ("fresh".into(), "urn:fresh:".into()),
            ]))
        });
        paused_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("prefix filter should pause on fresh");

        // Remove `blocked` while `add_prefixes` is paused between filtering and admission.
        assert!(dev.remove_prefix("blocked").unwrap());
        go_tx.send(()).unwrap();
        adder.join().unwrap().unwrap();

        let prefixes = dev.prefixes();
        assert_eq!(
            prefixes.get("fresh").map(String::as_str),
            Some("urn:fresh:")
        );
        assert!(
            !prefixes.contains_key("blocked"),
            "prefix removed between filter and admission must not bypass prefix_filter: {prefixes:?}"
        );
    }

    #[test]
    fn prefix_filter_replacement_mid_evaluation_cannot_be_bypassed() {
        use std::collections::BTreeMap;
        use std::sync::mpsc;
        use std::time::Duration;

        // Part A: `add_prefixes` retries outside locks when an installed filter `f1` is
        // replaced with a stricter filter `f2` while `f1` is paused, so `f1`'s `true`
        // decision is never admitted past `f2`.
        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap());
        main.create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();

        let (paused_tx, paused_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let paused_tx = Mutex::new(Some(paused_tx));
        let go_rx = Mutex::new(go_rx);
        dev.set_prefix_filter(Some(Arc::new(move |name| {
            if name == "fresh"
                && let Some(tx) = paused_tx.lock().take()
            {
                let _ = tx.send(());
                let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
            }
            true
        })));

        let dev_add = dev.clone();
        let adder = std::thread::spawn(move || {
            dev_add.add_prefixes(BTreeMap::from([
                ("fresh".into(), "urn:fresh:".into()),
                ("kept".into(), "urn:kept:".into()),
            ]))
        });
        paused_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("first prefix filter should pause on fresh");

        // Replace `f1` with `f2` rejecting `"fresh"` and allowing `"kept"` before `f1` resumes.
        dev.set_prefix_filter(Some(Arc::new(|name| name == "kept")));
        go_tx.send(()).unwrap();
        adder.join().unwrap().unwrap();

        let prefixes = dev.prefixes();
        assert_eq!(prefixes.get("kept").map(String::as_str), Some("urn:kept:"));
        assert!(
            !prefixes.contains_key("fresh"),
            "replaced prefix_filter f2 must not be bypassed by paused f1: {prefixes:?}"
        );

        // Part B: Already-fenced commit path (`retry_on_unchecked = false`) treats a stale
        // evaluation as unchecked when `f1` is replaced by `f2` mid-evaluation.
        let (paused2_tx, paused2_rx) = mpsc::channel();
        let (go2_tx, go2_rx) = mpsc::channel();
        let paused2_tx = Mutex::new(Some(paused2_tx));
        let go2_rx = Mutex::new(go2_rx);
        dev.set_prefix_filter(Some(Arc::new(move |name| {
            if name == "staged"
                && let Some(tx) = paused2_tx.lock().take()
            {
                let _ = tx.send(());
                let _ = go2_rx.lock().recv_timeout(Duration::from_secs(30));
            }
            true
        })));

        let dev_tx = dev.clone();
        let committer = std::thread::spawn(move || {
            let mut txn = dev_tx
                .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
                .unwrap();
            let q = oxttl::NQuadsParser::new()
                .for_slice(b"<urn:filter-rep> <urn:p> \"v\" .")
                .next()
                .unwrap()
                .unwrap();
            let ids = txn.encode_quad(&q, &mut Default::default()).unwrap();
            txn.insert(ids).unwrap();
            txn.stage_prefixes(BTreeMap::from([("staged".into(), "urn:staged:".into())]));
            txn.commit()
        });
        paused2_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("staged prefix filter should pause on staged");

        dev.set_prefix_filter(Some(Arc::new(|_| false)));
        go2_tx.send(()).unwrap();
        committer.join().unwrap().unwrap();

        assert!(
            !dev.prefixes().contains_key("staged"),
            "staged prefix evaluated under replaced filter f1 must not bypass f2"
        );

        // Part C: Replacing a prefix filter whose dropped closure commits on the same store
        // (both without staged prefixes and with staged prefixes) must not deadlock on
        // `prefix_filter`.
        struct CommitOnDrop {
            store: Arc<Store>,
            ran: Arc<std::sync::atomic::AtomicBool>,
        }
        impl Drop for CommitOnDrop {
            fn drop(&mut self) {
                let mut tx1 = self
                    .store
                    .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
                    .unwrap();
                let q1 = oxttl::NQuadsParser::new()
                    .for_slice(b"<urn:drop-plain> <urn:p> \"v\" .")
                    .next()
                    .unwrap()
                    .unwrap();
                let id1 = tx1.encode_quad(&q1, &mut Default::default()).unwrap();
                tx1.insert(id1).unwrap();
                tx1.commit().unwrap();

                let mut tx2 = self
                    .store
                    .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
                    .unwrap();
                let q2 = oxttl::NQuadsParser::new()
                    .for_slice(b"<urn:drop-staged> <urn:p> \"v\" .")
                    .next()
                    .unwrap()
                    .unwrap();
                let id2 = tx2.encode_quad(&q2, &mut Default::default()).unwrap();
                tx2.insert(id2).unwrap();
                tx2.stage_prefixes(BTreeMap::from([("dropok".into(), "urn:dropok:".into())]));
                tx2.commit().unwrap();
                self.ran.store(true, Ordering::SeqCst);
            }
        }
        let drop_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = CommitOnDrop {
            store: dev.clone(),
            ran: drop_ran.clone(),
        };
        dev.set_prefix_filter(Some(Arc::new(move |_| {
            let _ = &guard;
            true
        })));
        let dev_rep = dev.clone();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            dev_rep.set_prefix_filter(Some(Arc::new(|name| name == "dropok")));
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("replacing prefix_filter whose closure commits on drop must not deadlock");
        assert!(drop_ran.load(Ordering::SeqCst));
        assert_eq!(
            dev.prefixes().get("dropok").map(String::as_str),
            Some("urn:dropok:")
        );
    }

    #[test]
    fn force_delete_does_not_deadlock_with_pre_publish_callback_and_waiting_compaction() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        let info = main
            .create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        crate::sparql::update::update(
            &dev,
            "INSERT DATA { <urn:dev> <urn:p> \"v1\" }",
            &Default::default(),
        )
        .unwrap();

        let (writer_paused_tx, writer_paused_rx) = mpsc::channel();
        let (cmp_waiting_tx, cmp_waiting_rx) = mpsc::channel();
        let (trigger_del_tx, trigger_del_rx) = mpsc::channel();
        let trigger_del_rx = Mutex::new(trigger_del_rx);
        let del_outcome = Arc::new(Mutex::new(None));
        let del_outcome_hook = del_outcome.clone();
        let main_for_hook = main.clone();
        dev.set_failpoint(
            "before-publish-gate",
            Some(Arc::new(move |_| {
                let _ = writer_paused_tx.send(());
                trigger_del_rx
                    .lock()
                    .recv_timeout(Duration::from_secs(30))
                    .expect("test should trigger deletion after compaction starts waiting");
                let (del_tx, del_rx) = mpsc::channel();
                let main_del = main_for_hook.clone();
                std::thread::spawn(move || {
                    let _ = del_tx.send(main_del.delete_branch("dev", true));
                });
                // Bounded wait releases the writer on regression instead of hanging the test runner.
                *del_outcome_hook.lock() = Some(del_rx.recv_timeout(Duration::from_secs(10)));
            })),
        );

        let dev_writer = dev.clone();
        let writer_thread = std::thread::spawn(move || {
            crate::sparql::update::update(
                &dev_writer,
                "INSERT DATA { <urn:dev> <urn:p> \"blocked\" }",
                &Default::default(),
            )
        });
        writer_paused_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("writer should reach before-publish-gate");

        // Now start a compaction that sets `compaction.running` and reaches writer acquisition.
        dev.set_failpoint(
            "writer-acquiring",
            Some(Arc::new(move |_| {
                let _ = cmp_waiting_tx.send(());
            })),
        );
        let dev_cmp = dev.clone();
        let cmp_thread = std::thread::spawn(move || dev_cmp.compact());
        cmp_waiting_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("compaction should reach writer acquisition");
        assert!(
            dev.compaction.running.load(Ordering::Acquire),
            "compaction must be marked running before deletion triggers"
        );

        // Unblock the writer's pre-publish callback so it runs and awaits `delete_branch`.
        trigger_del_tx.send(()).unwrap();

        let writer_res = writer_thread.join().unwrap();
        let cmp_res = cmp_thread.join().unwrap();
        dev.set_failpoint("before-publish-gate", None);
        dev.set_failpoint("writer-acquiring", None);

        del_outcome
            .lock()
            .take()
            .expect("before-publish-gate hook should have recorded deletion outcome")
            .expect("forced deletion must not deadlock while writer waits and compaction contends")
            .expect("forced deletion must succeed");
        let w_err = writer_res.expect_err("writer resuming after forced deletion must fail");
        assert_eq!(w_err.code(), "no-such-branch", "{w_err:?}");
        let c_err = cmp_res.expect_err("compaction waiting on writer must abort on forced delete");
        assert_eq!(c_err.code(), "no-such-branch", "{c_err:?}");
        assert!(!dev.compaction.running.load(Ordering::Acquire));
        let branch_dir = root.join(BRANCHES_DIR).join(info.id.to_string());
        assert!(!branch_dir.exists(), "branch dir must be removed");
    }

    #[test]
    fn bulk_build_paused_before_dir_creation_cannot_recreate_deleted_branch_dir() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(
            Store::open(
                &root,
                StoreOptions {
                    bulk_threshold: 0,
                    ..StoreOptions::default()
                },
            )
            .unwrap(),
        );
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        let info = main
            .create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("dev").unwrap().shared().unwrap();
        let branch_dir = root.join(BRANCHES_DIR).join(info.id.to_string());
        assert!(branch_dir.is_dir());

        let (paused_tx, paused_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let go_rx = Mutex::new(go_rx);
        dev.set_failpoint(
            "bulk-before-build-dir",
            Some(Arc::new(move |_| {
                let _ = paused_tx.send(());
                let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
            })),
        );

        let dev_load = dev.clone();
        let loader = std::thread::spawn(move || {
            dev_load.load(&[crate::io::Source::from_bytes(
                concat!(
                    "<urn:bulk:1> <urn:p> \"new-1\" .\n",
                    "<urn:bulk:2> <urn:p> \"new-2\" .\n",
                    "<urn:bulk:3> <urn:p> \"new-3\" .\n",
                    "<urn:bulk:4> <urn:p> \"new-4\" .\n",
                )
                .as_bytes()
                .to_vec(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
        });
        paused_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("bulk load should pause right before build dir creation");

        main.delete_branch("dev", true).unwrap();
        assert!(
            !branch_dir.exists(),
            "forced deletion must remove branch dir"
        );

        go_tx.send(()).unwrap();
        let res = loader.join().unwrap();
        dev.set_failpoint("bulk-before-build-dir", None);

        let err = res.expect_err("bulk build resuming after forced deletion must fail");
        assert_eq!(err.code(), "no-such-branch", "{err:?}");
        assert!(
            !branch_dir.exists(),
            "resumed bulk build must never recreate the deleted branch directory"
        );
    }

    #[test]
    fn force_delete_and_retire_wait_for_direct_in_memory_and_bulk_publish_tails() {
        use crate::guard::{
            Candidate, CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary,
        };
        use std::sync::mpsc;
        use std::time::Duration;

        struct PauseCommitted {
            entered: mpsc::Sender<u64>,
            go: Mutex<mpsc::Receiver<()>>,
        }
        impl CommitGuard for PauseCommitted {
            fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }
            fn committed(&self, seq: u64) {
                let _ = self.entered.send(seq);
                let _ = self.go.lock().recv_timeout(Duration::from_secs(30));
            }
            fn describe(&self) -> String {
                "pause in CommitGuard::committed".into()
            }
        }

        for (persistent, retire) in [(false, false), (false, true), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            let main = Arc::new(if persistent {
                Store::open(
                    &root,
                    StoreOptions {
                        bulk_threshold: 0,
                        ..StoreOptions::default()
                    },
                )
                .unwrap()
            } else {
                Store::in_memory(StoreOptions::default())
            });
            crate::sparql::update::update(
                &main,
                "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
                &Default::default(),
            )
            .unwrap();
            let info = main
                .create_branch("target", &BranchOptions::default())
                .unwrap();
            if retire {
                main.create_branch(
                    "child",
                    &BranchOptions {
                        from: "target".into(),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            let target = main.branch("target").unwrap().shared().unwrap();
            let seq_before = target.snapshot().commit;
            let (entered_tx, entered_rx) = mpsc::channel();
            let (go_tx, go_rx) = mpsc::channel();
            target.set_guard(Some(Arc::new(PauseCommitted {
                entered: entered_tx,
                go: Mutex::new(go_rx),
            })));

            let target_writer = target.clone();
            let writer = std::thread::spawn(move || {
                if persistent {
                    // Persistent bulk load (>80 B with bulk_threshold=0) exercises direct
                    // `rebuild_locked_classified` publication.
                    target_writer
                        .load(&[crate::io::Source::from_bytes(
                            concat!(
                                "<urn:direct:1> <urn:p> \"bulk-1\" .\n",
                                "<urn:direct:2> <urn:p> \"bulk-2\" .\n",
                                "<urn:direct:3> <urn:p> \"bulk-3\" .\n",
                                "<urn:direct:4> <urn:p> \"bulk-4\" .\n",
                            )
                            .as_bytes()
                            .to_vec(),
                            oxrdfio::RdfFormat::NTriples,
                            None,
                        )])
                        .map(|_| ())
                } else {
                    // In-memory update exercises direct `publish_memory` publish.
                    crate::sparql::update::update(
                        &target_writer,
                        "INSERT DATA { <urn:direct> <urn:p> \"mem\" }",
                        &Default::default(),
                    )
                    .map(|_| ())
                }
            });

            let committed_seq = entered_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("direct publish should pause inside CommitGuard::committed");
            assert_eq!(committed_seq, seq_before + 1);
            assert_eq!(
                target.snapshot().commit,
                seq_before,
                "snapshot must not yet reflect the commit while paused in CommitGuard::committed"
            );

            let (tombstone_tx, tombstone_rx) = mpsc::channel();
            main.set_failpoint(
                "branch-delete-committed",
                Some(Arc::new(move |_| {
                    let _ = tombstone_tx.send(());
                })),
            );
            let (del_done_tx, del_done_rx) = mpsc::channel();
            let main_del = main.clone();
            let target_at_del = target.clone();
            let del_thread = std::thread::spawn(move || {
                let res = main_del.delete_branch_with(
                    "target",
                    &branch::DeleteOptions {
                        force: true,
                        reparent: retire,
                        release_holds: false,
                    },
                );
                let snap_at_return = target_at_del.snapshot().commit;
                let _ = del_done_tx.send((res, snap_at_return));
            });

            // Wait until deletion has actually committed the tombstone and reached the
            // post-tombstone drain phase, then prove it stays blocked on the publish tail.
            tombstone_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("deletion should reach post-tombstone drain phase while callback pauses");
            main.set_failpoint("branch-delete-committed", None);
            assert!(
                del_done_rx
                    .recv_timeout(Duration::from_millis(250))
                    .is_err(),
                "persistent={persistent} retire={retire}: deletion returned while direct CommitGuard::committed was still running"
            );

            go_tx.send(()).unwrap();
            let (del_res, snap_at_del_return) = del_done_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("deletion should complete once CommitGuard::committed finishes");
            del_thread.join().unwrap();
            writer.join().unwrap().unwrap();
            del_res.unwrap();
            target.set_guard(None);

            assert_eq!(
                snap_at_del_return, committed_seq,
                "persistent={persistent} retire={retire}: snapshot must already be installed when deletion returns"
            );
            if persistent && !retire {
                let branch_dir = root.join(BRANCHES_DIR).join(info.id.to_string());
                assert!(!branch_dir.exists(), "deleted branch dir must be removed");
            }
        }
    }

    #[test]
    fn bulk_committed_callback_self_delete_returns_conflict_before_tombstone() {
        use crate::guard::{
            Candidate, CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary,
        };

        struct SelfDeleteGuard {
            main: Arc<Store>,
            reparent: bool,
            outcome: Mutex<Option<Result<()>>>,
        }
        impl CommitGuard for SelfDeleteGuard {
            fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }
            fn committed(&self, _: u64) {
                let res = self.main.delete_branch_with(
                    "target",
                    &branch::DeleteOptions {
                        force: true,
                        reparent: self.reparent,
                        release_holds: false,
                    },
                );
                *self.outcome.lock() = Some(res);
            }
            fn describe(&self) -> String {
                "self-delete inside bulk CommitGuard::committed".into()
            }
        }

        for reparent in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            let main = Arc::new(
                Store::open(
                    &root,
                    StoreOptions {
                        bulk_threshold: 0,
                        ..StoreOptions::default()
                    },
                )
                .unwrap(),
            );
            crate::sparql::update::update(
                &main,
                "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
                &Default::default(),
            )
            .unwrap();
            let info = main
                .create_branch("target", &BranchOptions::default())
                .unwrap();
            if reparent {
                main.create_branch(
                    "child",
                    &BranchOptions {
                        from: "target".into(),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            let target = main.branch("target").unwrap().shared().unwrap();
            let seq_before = target.snapshot().commit;
            let guard = Arc::new(SelfDeleteGuard {
                main: main.clone(),
                reparent,
                outcome: Mutex::new(None),
            });
            target.set_guard(Some(guard.clone()));

            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let target_load = target.clone();
            let worker = std::thread::spawn(move || {
                let res = target_load.load(&[crate::io::Source::from_bytes(
                    concat!(
                        "<urn:reentrant:1> <urn:p> \"bulk-1\" .\n",
                        "<urn:reentrant:2> <urn:p> \"bulk-2\" .\n",
                        "<urn:reentrant:3> <urn:p> \"bulk-3\" .\n",
                        "<urn:reentrant:4> <urn:p> \"bulk-4\" .\n",
                    )
                    .as_bytes()
                    .to_vec(),
                    oxrdfio::RdfFormat::NTriples,
                    None,
                )]);
                let _ = done_tx.send(res);
            });
            let loaded = done_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|e| {
                    panic!(
                        "reparent={reparent}: bulk load with same-thread self-delete callback must not hang: {e}"
                    )
                })
                .expect("admitted bulk commit must complete cleanly");
            worker.join().unwrap();
            assert_eq!(loaded, 4);
            assert_eq!(target.snapshot().commit, seq_before + 1);

            let del_err = guard
                .outcome
                .lock()
                .take()
                .expect("CommitGuard::committed must have executed")
                .expect_err("reentrant self-delete inside bulk CommitGuard::committed must refuse");
            assert!(
                matches!(del_err, Error::Conflict(_)),
                "reparent={reparent}: expected Conflict, got {del_err:?}"
            );
            // Branch table must not have been tombstoned or retired.
            let still_listed = main
                .branch_info("target")
                .expect("target branch must remain listed after reentrant conflict");
            assert_eq!(still_listed.id, info.id);
            target.set_guard(None);
        }
    }

    #[test]
    fn bulk_committed_callback_allows_deleting_same_uuid_branch_in_copied_opening() {
        use crate::guard::{
            Candidate, CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary,
        };
        use std::sync::mpsc;
        use std::time::Duration;

        struct DeleteCopiedOpeningGuard {
            copy_main: Arc<Store>,
            outcome: Mutex<Option<Result<()>>>,
        }
        impl CommitGuard for DeleteCopiedOpeningGuard {
            fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }
            fn committed(&self, _: u64) {
                let res = self
                    .copy_main
                    .set_branch_note("target", Some("independent".into()))
                    .and_then(|_| self.copy_main.delete_branch("target", true));
                *self.outcome.lock() = Some(res);
            }
            fn describe(&self) -> String {
                "delete same-UUID branch in copied opening inside CommitGuard::committed".into()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let orig_root = dir.path().join("orig");
        let copy_root = dir.path().join("copy");
        let opts = StoreOptions {
            bulk_threshold: 0,
            ..StoreOptions::default()
        };
        let main_a = Arc::new(Store::open(&orig_root, opts.clone()).unwrap());
        crate::sparql::update::update(
            &main_a,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        let info_a = main_a
            .create_branch("target", &BranchOptions::default())
            .unwrap();
        super::super::compaction_tests::copy_dir(&orig_root, &copy_root);
        let main_b = Arc::new(Store::open(&copy_root, opts).unwrap());
        let info_b = main_b.branch_info("target").unwrap();
        assert_eq!(main_a.dataset_id(), main_b.dataset_id());
        assert_eq!(info_a.id, info_b.id);

        // Open both branches so opening B's `set.stores` contains the matching branch UUID.
        let target_a = main_a.branch("target").unwrap().shared().unwrap();
        let _target_b = main_b.branch("target").unwrap().shared().unwrap();
        let guard = Arc::new(DeleteCopiedOpeningGuard {
            copy_main: main_b.clone(),
            outcome: Mutex::new(None),
        });
        target_a.set_guard(Some(guard.clone()));

        let (done_tx, done_rx) = mpsc::channel();
        let target_load = target_a.clone();
        let worker = std::thread::spawn(move || {
            let res = target_load.load(&[crate::io::Source::from_bytes(
                concat!(
                    "<urn:copied:1> <urn:p> \"bulk-1\" .\n",
                    "<urn:copied:2> <urn:p> \"bulk-2\" .\n",
                    "<urn:copied:3> <urn:p> \"bulk-3\" .\n",
                    "<urn:copied:4> <urn:p> \"bulk-4\" .\n",
                )
                .as_bytes()
                .to_vec(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )]);
            let _ = done_tx.send(res);
        });
        let loaded = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("bulk load deleting independent copied opening must not hang")
            .expect("bulk load in opening A must succeed");
        worker.join().unwrap();
        assert_eq!(loaded, 4);

        guard
            .outcome
            .lock()
            .take()
            .expect("CommitGuard::committed must have executed")
            .expect("forced deletion in independent copied opening B must not false-conflict");
        assert!(
            main_b.branch_info("target").is_err(),
            "branch must be deleted in copied opening B"
        );
        assert_eq!(
            main_a.branch_info("target").unwrap().id,
            info_a.id,
            "branch must remain intact in opening A"
        );
        target_a.set_guard(None);
    }

    #[test]
    fn direct_bulk_publish_tail_works_during_tls_teardown() {
        use crate::guard::{
            Candidate, CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary,
        };
        use std::sync::mpsc;
        use std::time::Duration;

        struct TeardownSelfDeleteGuard {
            main: Arc<Store>,
            outcome: Mutex<Option<Result<()>>>,
        }
        impl CommitGuard for TeardownSelfDeleteGuard {
            fn check(&self, _: &Candidate<'_>) -> Result<ValidationSummary> {
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }
            fn committed(&self, _: u64) {
                let res = self.main.delete_branch("target", true);
                *self.outcome.lock() = Some(res);
            }
            fn describe(&self) -> String {
                "self-delete during TLS teardown bulk CommitGuard::committed".into()
            }
        }

        type TeardownOutcome = (Result<u64>, Option<Result<()>>);

        struct BulkOnTlsDrop {
            main: Option<Arc<Store>>,
            store: Option<Arc<Store>>,
            tx: Option<mpsc::Sender<TeardownOutcome>>,
        }
        impl Drop for BulkOnTlsDrop {
            fn drop(&mut self) {
                if let (Some(main), Some(store), Some(tx)) =
                    (self.main.take(), self.store.take(), self.tx.take())
                {
                    let guard = Arc::new(TeardownSelfDeleteGuard {
                        main,
                        outcome: Mutex::new(None),
                    });
                    store.set_guard(Some(guard.clone()));
                    let res = store.load(&[crate::io::Source::from_bytes(
                        concat!(
                            "<urn:tls:1> <urn:p> \"teardown-1\" .\n",
                            "<urn:tls:2> <urn:p> \"teardown-2\" .\n",
                            "<urn:tls:3> <urn:p> \"teardown-3\" .\n",
                            "<urn:tls:4> <urn:p> \"teardown-4\" .\n",
                        )
                        .as_bytes()
                        .to_vec(),
                        oxrdfio::RdfFormat::NTriples,
                        None,
                    )]);
                    store.set_guard(None);
                    let del_outcome = guard.outcome.lock().take();
                    let _ = tx.send((res, del_outcome));
                }
            }
        }
        thread_local! {
            static TEARDOWN_LOAD: std::cell::RefCell<BulkOnTlsDrop> =
                const { std::cell::RefCell::new(BulkOnTlsDrop { main: None, store: None, tx: None }) };
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let main = Arc::new(
            Store::open(
                &root,
                StoreOptions {
                    bulk_threshold: 0,
                    change_log: false,
                    ..StoreOptions::default()
                },
            )
            .unwrap(),
        );
        crate::sparql::update::update(
            &main,
            "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
            &Default::default(),
        )
        .unwrap();
        main.create_branch("target", &BranchOptions::default())
            .unwrap();
        let target = main.branch("target").unwrap().shared().unwrap();
        let seq_before = target.snapshot().commit;

        let (teardown_tx, teardown_rx) = mpsc::channel();
        let main_worker = main.clone();
        let target_worker = target.clone();
        let worker = std::thread::spawn(move || {
            TEARDOWN_LOAD.with(|cell| {
                let mut slot = cell.borrow_mut();
                slot.main = Some(main_worker);
                slot.store = Some(target_worker.clone());
                slot.tx = Some(teardown_tx);
            });
            let loaded = target_worker
                .load(&[crate::io::Source::from_bytes(
                    concat!(
                        "<urn:first:1> <urn:p> \"v1\" .\n",
                        "<urn:first:2> <urn:p> \"v2\" .\n",
                        "<urn:first:3> <urn:p> \"v3\" .\n",
                        "<urn:first:4> <urn:p> \"v4\" .\n",
                    )
                    .as_bytes()
                    .to_vec(),
                    oxrdfio::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            assert_eq!(loaded, 4);
        });

        let (teardown_res, teardown_del) = teardown_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("TLS destructor should have run bulk load without deadlocking");
        worker
            .join()
            .expect("worker thread must exit cleanly without TLS teardown panic");
        assert_eq!(
            teardown_res.expect("bulk load during TLS teardown must succeed"),
            4
        );
        let del_err = teardown_del
            .expect("CommitGuard::committed must run during TLS teardown")
            .expect_err("reentrant self-delete during TLS teardown must still refuse");
        assert!(
            matches!(del_err, Error::Conflict(_)),
            "expected Conflict during TLS teardown, got {del_err:?}"
        );
        assert_eq!(
            target.snapshot().commit,
            seq_before + 2,
            "snapshot must reflect both bulk commits including the TLS-teardown commit"
        );

        // Forced deletion must drain immediately with no leaked tail count.
        let (del_tx, del_rx) = mpsc::channel();
        let main_del = main.clone();
        let del_thread = std::thread::spawn(move || {
            let _ = del_tx.send(main_del.delete_branch("target", true));
        });
        del_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("forced deletion must not hang on a leaked publish_tails count")
            .expect("forced deletion must succeed");
        del_thread.join().unwrap();
    }

    #[test]
    fn controlled_head_read_and_rejected_pin_reconcile_writer_cleanup() {
        use std::sync::mpsc;
        use std::time::Duration;

        // 1. Controlled `head_commit_until` holds the writer mutex while forced deletion
        //    commits and calls `request_writer_cleanup()`. When `head_commit_until`
        //    unlocks, its `WriterLockGuard::drop` must drain full cleanup immediately.
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            let main = Arc::new(
                Store::open(
                    &root,
                    StoreOptions {
                        group_commit: true,
                        ..StoreOptions::default()
                    },
                )
                .unwrap(),
            );
            crate::sparql::update::update(
                &main,
                "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
                &Default::default(),
            )
            .unwrap();
            main.create_branch("raw", &BranchOptions::default())
                .unwrap();
            let raw = main.branch("raw").unwrap().shared().unwrap();
            let durable_before = raw.snapshot().commit;

            let (enq_tx, enq_rx) = mpsc::channel();
            let (enq_go_tx, enq_go_rx) = mpsc::channel();
            let enq_go_rx = Mutex::new(enq_go_rx);
            raw.set_failpoint(
                "group-appended",
                Some(Arc::new(move |_| {
                    let _ = enq_tx.send(());
                    let _ = enq_go_rx.lock().recv_timeout(Duration::from_secs(30));
                })),
            );
            let raw_w = raw.clone();
            let writer_thread = std::thread::spawn(move || {
                crate::sparql::update::update(
                    &raw_w,
                    "INSERT DATA { <urn:raw> <urn:p> \"pending\" }",
                    &Default::default(),
                )
            });
            enq_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("grouped commit should pause at group-appended after releasing writer");

            // Now `head_commit_until` takes the controlled writer lock and pauses at
            // `group-settling` while STILL holding `WriterLockGuard`.
            let (settling_tx, settling_rx) = mpsc::channel();
            let (settling_go_tx, settling_go_rx) = mpsc::channel();
            let settling_go_rx = Mutex::new(settling_go_rx);
            raw.set_failpoint(
                "group-settling",
                Some(Arc::new(move |_| {
                    let _ = settling_tx.send(());
                    let _ = settling_go_rx.lock().recv_timeout(Duration::from_secs(30));
                })),
            );
            let raw_reader = raw.clone();
            let head_thread = std::thread::spawn(move || {
                raw_reader.head_commit_until(&crate::guard::WriteOptions {
                    deadline: Some(std::time::Instant::now() + Duration::from_secs(30)),
                    ..Default::default()
                })
            });
            settling_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("head_commit_until should hold writer at group-settling");

            // Forced deletion drains and fails the queued commit, calls
            // `request_writer_cleanup()` (which misses `try_lock` while
            // `head_commit_until` holds the mutex), and completes.
            main.delete_branch("raw", true).unwrap();
            assert!(
                raw.branching.writer_cleanup.pending.load(Ordering::SeqCst),
                "cleanup must remain pending while head_commit_until holds the writer mutex"
            );

            settling_go_tx.send(()).unwrap();
            enq_go_tx.send(()).unwrap();
            let _ = head_thread.join().unwrap();
            let w_err = writer_thread
                .join()
                .unwrap()
                .expect_err("unsynced grouped commit must fail after forced deletion");
            assert_eq!(w_err.code(), "no-such-branch", "{w_err:?}");
            raw.set_failpoint("group-appended", None);
            raw.set_failpoint("group-settling", None);

            // Inspect raw writer state directly BEFORE any other operation can repair it.
            assert!(
                !raw.branching.writer_cleanup.pending.load(Ordering::SeqCst),
                "head_commit_until release must have drained pending cleanup"
            );
            let w = raw.writer.lock();
            assert!(w.poisoned, "deleted branch writer must be poisoned");
            assert!(w.tap.is_none(), "deleted branch tap must be cleared");
            assert!(
                w.staged.is_none(),
                "rejected speculative snapshot must be cleared from w.staged"
            );
            assert_eq!(
                w.head.seq, durable_before,
                "writer head must reconcile to durable commit"
            );
        }

        // 2. Rejected `try_pin_published_writer` consuming `pending` must still perform
        //    full reconciliation (`w.poisoned`, `w.tap`, `w.staged`, `w.head`).
        {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            let main = Arc::new(
                Store::open(
                    &root,
                    StoreOptions {
                        group_commit: true,
                        ..StoreOptions::default()
                    },
                )
                .unwrap(),
            );
            crate::sparql::update::update(
                &main,
                "INSERT DATA { <urn:s> <urn:p> \"seed\" }",
                &Default::default(),
            )
            .unwrap();
            main.create_branch("pin", &BranchOptions::default())
                .unwrap();
            let pin = main.branch("pin").unwrap().shared().unwrap();
            let durable_before = pin.snapshot().commit;

            let (enq_tx, enq_rx) = mpsc::channel();
            let (go_tx, go_rx) = mpsc::channel();
            let go_rx = Mutex::new(go_rx);
            pin.set_failpoint(
                "group-enqueued-writer-held",
                Some(Arc::new(move |_| {
                    let _ = enq_tx.send(());
                    let _ = go_rx.lock().recv_timeout(Duration::from_secs(30));
                })),
            );
            let pin_w = pin.clone();
            let writer_thread = std::thread::spawn(move || {
                crate::sparql::update::update(
                    &pin_w,
                    "INSERT DATA { <urn:pin> <urn:p> \"speculative\" }",
                    &Default::default(),
                )
            });
            enq_rx
                .recv_timeout(Duration::from_secs(30))
                .expect("grouped writer should pause after setting w.staged and w.head");

            // Fail the coordinator via branch closure BEFORE setting `writer_cleanup.pending`,
            // then let the grouped writer unlock with `w.staged` and speculative `w.head`
            // still present on `w` (the exact window before deleter calls `request_writer_cleanup`).
            pin.branching.deleted.store(true, Ordering::Release);
            let _ = pin.group.as_ref().unwrap().close_and_drain(&pin);
            go_tx.send(()).unwrap();
            let err = writer_thread
                .join()
                .unwrap()
                .expect_err("unsynced grouped write must fail");
            assert_eq!(err.code(), "no-such-branch", "{err:?}");
            pin.set_failpoint("group-enqueued-writer-held", None);

            // Confirm speculative state is still on `w` before the rejected pin runs.
            {
                let w = pin.writer.lock();
                assert!(w.staged.is_some());
                assert_eq!(w.head.seq, durable_before + 1);
            }

            // Simulate deleter arming `writer_cleanup` right as a rejected pin drops.
            pin.branching
                .writer_cleanup
                .deleted
                .store(true, Ordering::Release);
            pin.branching
                .writer_cleanup
                .pending
                .store(true, Ordering::SeqCst);
            assert!(
                pin.try_pin_published_writer().is_none(),
                "pin on deleted/speculative branch must be rejected"
            );

            // Inspect writer state directly BEFORE any other operation can repair it.
            assert!(
                !pin.branching.writer_cleanup.pending.load(Ordering::SeqCst),
                "rejected PublishedWriter::drop must have drained pending cleanup"
            );
            let w = pin.writer.lock();
            assert!(w.poisoned, "rejected pin must poison deleted branch writer");
            assert!(w.tap.is_none(), "rejected pin must clear tap");
            assert!(
                w.staged.is_none(),
                "rejected pin must clear rejected w.staged instead of leaving it behind"
            );
            assert_eq!(
                w.head.seq, durable_before,
                "rejected pin must reconcile speculative w.head to durable commit"
            );
        }
    }

    /// Direct white-box lock-ordering regression for retirement in
    /// `delete_branch_with_checked_id`.
    ///
    /// 1. Checked non-force retirement (`force: false, reparent: true`) holds `dev.writer` across
    ///    `branch-delete-committed` and MUST finalize and drop `dev.writer` BEFORE waiting on
    ///    `set.opening` — distinguishing the reverted `writer -> opening` acquisition which keeps
    ///    `dev.writer` locked while blocked on `set.opening`.
    /// 2. Forced retirement (`force: true, reparent: true`) MUST NOT hold `dev.writer` while
    ///    waiting on `set.opening`.
    #[test]
    fn checked_and_forced_branch_retirement_do_not_acquire_opening_under_writer() {
        use crate::branch::DeleteOptions;
        use oxrdf::{GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let make_quad = |s: &str, p: &str, o: &str| {
            Quad::new(
                NamedOrBlankNode::NamedNode(NamedNode::new_unchecked(format!(
                    "http://example.org/{s}"
                ))),
                NamedNode::new_unchecked(format!("http://example.org/{p}")),
                Term::Literal(Literal::new_simple_literal(o)),
                GraphName::DefaultGraph,
            )
        };

        let dir = tempfile::tempdir().unwrap();
        let main = Arc::new(Store::open(dir.path(), StoreOptions::default()).unwrap());
        {
            let mut w = main.write();
            let q = w
                .encode_quad(&make_quad("root", "p", "0"), &mut Default::default())
                .unwrap();
            w.insert(q).unwrap();
            w.commit().unwrap();
        }
        let set = main.owned_set().unwrap().clone();

        // --- Part A: Checked non-force retirement (`force: false, reparent: true`) ---
        main.create_branch("retire-checked-order", &BranchOptions::default())
            .unwrap();
        let dev = main.branch("retire-checked-order").unwrap();
        {
            let mut w = dev.write();
            let q = w
                .encode_quad(&make_quad("rc", "p", "1"), &mut Default::default())
                .unwrap();
            w.insert(q).unwrap();
            w.commit().unwrap();
        }
        main.create_branch(
            "retire-checked-child",
            &BranchOptions {
                from: "retire-checked-order".into(),
                ..BranchOptions::default()
            },
        )
        .unwrap();

        let gate_a = BoundedGate::new();
        let gate_a_fp = Arc::clone(&gate_a);
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                gate_a_fp.enter_and_wait(Duration::from_secs(10));
            })),
        );

        std::thread::scope(|s| {
            let _release = gate_a.release_on_drop();
            let m = Arc::clone(&main);
            let (tx, rx) = mpsc::channel();
            let td = s.spawn(move || {
                let res = m.delete_branch_with(
                    "retire-checked-order",
                    &DeleteOptions {
                        force: false,
                        reparent: true,
                        release_holds: false,
                    },
                );
                let _ = tx.send(res);
            });

            assert!(
                gate_a.wait_entered(Duration::from_secs(5)),
                "checked retirement did not reach branch-delete-committed"
            );
            assert!(
                dev.writer.try_lock().is_none(),
                "checked retirement must hold dev.writer at branch-delete-committed"
            );

            // Hold `set.opening` while releasing `branch-delete-committed`: checked retirement
            // must finalize its retired state and DROP `dev.writer` BEFORE reaching the cleanup
            // `set.opening.write()` in `delete_branch_with_checked_id`. Under the reverted
            // `writer -> opening` order, it blocks on `set.opening` while still holding
            // `dev.writer` so `try_lock()` stays `None`.
            let opening_guard = set.opening.write();
            gate_a.release();
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut writer_released_before_opening = false;
            while Instant::now() < deadline {
                if dev.writer.try_lock().is_some() {
                    writer_released_before_opening = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            drop(opening_guard);
            assert!(
                writer_released_before_opening,
                "checked retirement kept holding dev.writer while waiting on set.opening"
            );
            rx.recv_timeout(Duration::from_secs(5))
                .expect("checked retirement did not finish after releasing set.opening")
                .expect("checked retirement should succeed");
            td.join().unwrap();
        });
        main.set_failpoint("branch-delete-committed", None);

        // --- Part B: Forced retirement (`force: true, reparent: true`) ---
        main.create_branch("retire-forced-order", &BranchOptions::default())
            .unwrap();
        let dev2 = main.branch("retire-forced-order").unwrap();
        {
            let mut w = dev2.write();
            let q = w
                .encode_quad(&make_quad("rf", "p", "1"), &mut Default::default())
                .unwrap();
            w.insert(q).unwrap();
            w.commit().unwrap();
        }
        main.create_branch(
            "retire-forced-child",
            &BranchOptions {
                from: "retire-forced-order".into(),
                ..BranchOptions::default()
            },
        )
        .unwrap();

        let gate_b = BoundedGate::new();
        let gate_b_fp = Arc::clone(&gate_b);
        main.set_failpoint(
            "branch-delete-committed",
            Some(Arc::new(move |_| {
                gate_b_fp.enter_and_wait(Duration::from_secs(10));
            })),
        );

        std::thread::scope(|s| {
            let _release = gate_b.release_on_drop();
            let m = Arc::clone(&main);
            let (tx, rx) = mpsc::channel();
            let td = s.spawn(move || {
                let res = m.delete_branch_with(
                    "retire-forced-order",
                    &DeleteOptions {
                        force: true,
                        reparent: true,
                        release_holds: false,
                    },
                );
                let _ = tx.send(res);
            });

            assert!(
                gate_b.wait_entered(Duration::from_secs(5)),
                "forced retirement did not reach branch-delete-committed"
            );

            // Hold `set.opening` and release `branch-delete-committed`: forced retirement waits
            // on `set.opening`, and `dev2.writer` MUST remain unlocked while it waits!
            let opening_guard = set.opening.write();
            gate_b.release();
            assert!(
                rx.recv_timeout(Duration::from_millis(50)).is_err(),
                "forced retirement must serialize with set.opening before draining"
            );
            assert!(
                dev2.writer.try_lock().is_some(),
                "forced retirement must not hold dev2.writer while waiting on set.opening"
            );
            drop(opening_guard);
            rx.recv_timeout(Duration::from_secs(5))
                .expect("forced retirement did not finish after releasing set.opening")
                .expect("forced retirement should succeed");
            td.join().unwrap();
        });
        main.set_failpoint("branch-delete-committed", None);
    }
}

/// Take `mutex` under the cancellation, deadline and no-wait choice of `options`.
pub(super) fn controlled_lock<'a, T>(
    mutex: &'a parking_lot::Mutex<T>,
    options: &crate::guard::WriteOptions,
) -> Result<parking_lot::MutexGuard<'a, T>> {
    loop {
        options.check()?;
        let guard = if options.no_wait {
            mutex.try_lock()
        } else {
            mutex.try_lock_for(std::time::Duration::from_millis(10))
        };
        if let Some(guard) = guard {
            options.check()?;
            return Ok(guard);
        }
        if options.no_wait {
            return Err(Error::WriterBusy);
        }
    }
}
