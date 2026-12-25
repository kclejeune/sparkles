//! Engine-level replication operations on [`Store`] (spec F10 Phase 2a).
//!
//! Implements durable dataset roles (`Primary`, `Replica`, `Demoted`), write fencing,
//! batched `apply_replicated` / `apply_replicated_envelopes` with strict divergence and
//! `recordHash` verification, online `adopt_generation`, crash-safe `promote` and
//! `adopt_lineage`, follower hold tracking, and startup recovery.

use super::*;
use crate::annotations::{Annotation, Annotations, change_digest};
use crate::commit::{CommitInfo, ForkedFrom};
use crate::error::{Error, Result};
use crate::history::{ConfigurationBinding, LeaseKind, ReplicaHold};
use crate::replication::{
    ADOPT_ROLLBACK_ANNOTATIONS_FILE, ADOPT_ROLLBACK_COMMITS_FILE, EnvelopeVariant, FollowerRecord,
    LineageCheck, LineageEntry, PendingBatch, PendingBatchEntry, PendingCommitMeta,
    PendingGenerationAdoption, PendingLineageAdoption, PendingPromotion, PendingSettingsEntry,
    PrimaryRef, REPLICATION_RECORD_FORMAT, ReplicatedCommit, ReplicationEnvelope, ReplicationFile,
    Role, SEED_DIR_PREFIX, check_lineage, hex_decode_32, hex_encode, read_replication_file,
    replace_replication_file, required_replication_format, write_replication_file,
};
use crate::sparql::cdt;
use oxrdf::{BlankNode, GraphName, NamedOrBlankNode, Quad, Term};
use std::collections::BTreeSet;
use std::path::Path;

/// Maximum commits applied per WAL fsync in a single replicated batch (spec F10 §2.8, §4.2).
pub const DEFAULT_APPLY_BATCH: usize = 256;

/// Maximum approximate delta bytes applied per WAL fsync in a single replicated batch (64 MiB).
pub const MAX_APPLY_BATCH_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of follower records persisted per dataset in `replication.json`.
pub const MAX_FOLLOWER_RECORDS: usize = 128;

/// Idle expiry window (in ms) for follower registry records when holds are disabled (`hold_ttl == 0`).
const FOLLOWER_IDLE_EXPIRE_MS: i64 = 3_600_000;

/// Monotonic fencing token identifying a store's live history generation lineage.
/// Changes whenever a same-head adoption starts or finishes (or a role/identity
/// transition alters dataset lineage), preventing stale cascade workers from
/// caching hashes computed against superseded history or returning stale envelopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEpoch {
    epoch: u64,
    min_history_generation: u32,
    dataset_id: uuid::Uuid,
    in_progress: bool,
}

impl HistoryEpoch {
    /// Whether no same-head replacement was mutating metadata when sampled.
    pub fn is_stable(self) -> bool {
        !self.in_progress
    }
}

/// In-memory replication state synchronized with `<root>/replication.json`.
#[derive(Default)]
pub(super) struct ReplicationRuntime {
    pub file: ReplicationFile,
    /// Active hold TTL per follower (in milliseconds; 0 disables holds).
    pub hold_ttls: BTreeMap<String, i64>,
    /// Per-commit `next_bnode` history for in-memory stores (persistent stores read WAL / gen meta).
    pub mem_commit_bnodes: BTreeMap<u64, u64>,
    /// Monotonic counter bumped on same-head replacement start/end and identity changes.
    pub history_epoch: u64,
    /// True while a same-head replacement is mutating catalog, annotations, or `CURRENT`.
    pub same_head_in_progress: bool,
    /// True once an incomplete cutover or failed rollback poisoned this store instance,
    /// keeping cascade readers fenced against mixed snapshot/metadata state until reopen.
    pub history_poisoned: bool,
    /// True while `replication.json` may hold a role whose change failed and poisoned the
    /// writer, until [`Store::restore_role`] writes the role in memory back.
    pub refused_role_on_disk: bool,
}

/// RAII guard marking a same-head adoption window in `ReplicationRuntime` so concurrent
/// cascade workers cannot cache hashes or return envelopes built across the cutover.
///
/// Fails closed on drop: only an explicit [`SameHeadEpochGuard::finish_locked`] call after
/// a completed cutover or verified clean rollback re-enables cascade readers. Any early
/// exit (uncertain `CURRENT` switch, failed rollback, crash point, or unwind) leaves
/// `history_poisoned = true` until the store is reopened and recovered.
struct SameHeadEpochGuard<'a> {
    replication: &'a Mutex<ReplicationRuntime>,
    active: bool,
}

impl<'a> SameHeadEpochGuard<'a> {
    fn enter_locked(
        replication: &'a Mutex<ReplicationRuntime>,
        rep: &mut ReplicationRuntime,
    ) -> Self {
        rep.same_head_in_progress = true;
        rep.history_epoch = rep.history_epoch.wrapping_add(1);
        Self {
            replication,
            active: true,
        }
    }

    /// Complete the window cleanly while the caller already holds `self.replication.lock()`.
    fn finish_locked(&mut self, rep: &mut ReplicationRuntime) {
        if self.active {
            rep.same_head_in_progress = false;
            rep.history_epoch = rep.history_epoch.wrapping_add(1);
            self.active = false;
        }
    }
}

impl Drop for SameHeadEpochGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut rep = self.replication.lock();
            rep.same_head_in_progress = false;
            rep.history_poisoned = true;
            rep.history_epoch = rep.history_epoch.wrapping_add(1);
            self.active = false;
        }
    }
}

/// Remove incomplete `.seed-*` staging directories left behind by a crash during download
/// (spec F10 §5.3, §6).
pub(super) fn cleanup_seed_dirs(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(SEED_DIR_PREFIX)
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && let Err(e) = std::fs::remove_dir_all(entry.path())
        {
            tracing::warn!(
                target: "sparkles::replication",
                dir = %entry.path().display(),
                error = %e,
                "failed to remove incomplete replication staging directory"
            );
        }
    }
}

/// Validate `<root>/replication.json` (refusing unknown versions before any disk mutation)
/// and complete any interrupted promotion or lineage adoption idempotently before opening
/// the store (spec F10 §6).
pub(super) fn load_and_recover_replication(root: &Path) -> Result<ReplicationFile> {
    let Some(mut rep) = read_replication_file(root)? else {
        return Ok(ReplicationFile::primary());
    };
    if let Some(pending) = rep.promoting {
        let entry = LineageEntry {
            id: pending.old_id,
            end: pending.fork_seq,
            promoted_ms: pending.promoted_ms,
        };
        commit::reidentify_with_origin(
            root,
            pending.new_id,
            ForkedFrom {
                id: pending.old_id,
                seq: pending.fork_seq,
            },
            "promote",
            Some(entry),
        )?;
        rep.set_role(&Role::Primary);
        rep.last_transition = Some("promote".into());
        rep.promoting = None;
        write_replication_file(root, &rep)?;
        sync_dir(root)?;
    }
    if let Some(pending) = rep.adopting_lineage.clone() {
        commit::reidentify_with_lineage(
            root,
            pending.new_id,
            ForkedFrom {
                id: pending.old_id,
                seq: pending.head_seq,
            },
            "promote",
            &pending.lineage,
            true,
        )?;
        rep.adopting_lineage = None;
        write_replication_file(root, &rep)?;
        sync_dir(root)?;
    }
    Ok(rep)
}

/// Overlay canonical catalog metadata from an in-flight `pending_batch` onto WAL-replayed
/// commits BEFORE `Catalog::open` persists missing entries, so a crash between WAL fsync and
/// catalog publication preserves streamed bulk flags and exact counts identically.
pub(super) fn apply_pending_batch_metadata(rep: &ReplicationFile, replayed: &mut [CommitInfo]) {
    let Some(pb) = &rep.pending_batch else {
        return;
    };
    for commit in replayed.iter_mut() {
        if let Some(entry) = pb.entries.iter().find(|e| e.seq == commit.seq)
            && let Some(meta) = entry.commit_meta
        {
            commit.bulk = meta.bulk;
            commit.exact = meta.exact;
            commit.inserted = meta.inserted;
            commit.deleted = meta.deleted;
            commit.quads = meta.quads;
            commit.default_graph = meta.default_graph;
            commit.unvalidated = meta.unvalidated;
        }
    }
}

#[cfg(any(test, feature = "failpoints"))]
thread_local! {
    static ADOPT_CRASH_POINT: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
#[cfg(any(test, feature = "failpoints"))]
pub fn set_adopt_crash_point(point: Option<&'static str>) {
    ADOPT_CRASH_POINT.with(|p| *p.borrow_mut() = point);
}

#[cfg(any(test, feature = "failpoints"))]
fn take_adopt_crash_point(expected: &'static str) -> bool {
    ADOPT_CRASH_POINT.with(|p| {
        if *p.borrow() == Some(expected) {
            *p.borrow_mut() = None;
            true
        } else {
            false
        }
    })
}

#[doc(hidden)]
#[cfg(any(test, feature = "failpoints"))]
pub type ReplicationApplyHook = Arc<dyn Fn(&str, u64, u64) + Send + Sync>;

#[cfg(any(test, feature = "failpoints"))]
static REPLICATION_APPLY_HOOK: Mutex<Option<ReplicationApplyHook>> = Mutex::new(None);

/// Install a process-wide test/failpoint hook invoked inside `apply_replicated_envelopes`
/// at durable mid-apply boundaries (`"after-pending-batch"` and `"after-wal-sync"`).
#[doc(hidden)]
#[cfg(any(test, feature = "failpoints"))]
pub fn set_replication_apply_hook(hook: Option<ReplicationApplyHook>) {
    *REPLICATION_APPLY_HOOK.lock() = hook;
}

#[cfg(any(test, feature = "failpoints"))]
fn run_replication_apply_hook(stage: &str, base_seq: u64, end_seq: u64) {
    let hook = REPLICATION_APPLY_HOOK.lock().clone();
    if let Some(h) = hook {
        h(stage, base_seq, end_seq);
    }
}

/// Read-only inspection of the highest durably committed WAL sequence number in `CURRENT`'s
/// `wal.log` (falling back to the current generation's `commit.json` base seq), without
/// opening or mutating the store. Used by crash-recovery tests to verify on-disk WAL state
/// before restarting after `SIGKILL`.
#[doc(hidden)]
#[cfg(any(test, feature = "failpoints"))]
pub fn inspect_wal_committed_head(root: &Path) -> Result<u64> {
    let gen_name = std::fs::read_to_string(root.join("CURRENT"))?
        .trim()
        .to_string();
    let gen_dir = root.join(&gen_name);
    let base_seq = commit::read_gen_commit(&gen_dir)?.map_or(0, |(_, c, _)| c.seq);
    let wal_path = gen_dir.join("wal.log");
    let bytes = match std::fs::read(&wal_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(base_seq),
        Err(e) => return Err(e.into()),
    };
    if (bytes.len() as u64) < wal::HEADER_BYTES {
        return Ok(base_seq);
    }
    let mut head = base_seq;
    let mut pos = wal::HEADER_BYTES as usize;
    let mut txn_start = pos;
    while pos + WAL_REC <= bytes.len() {
        let rec: &[u8; WAL_REC] = bytes[pos..pos + WAL_REC].try_into().unwrap();
        let rec_start = pos;
        pos += WAL_REC;
        match rec[0] {
            WAL_INSERT | WAL_DELETE | WAL_CONFIGURATION | WAL_CONTROL => {}
            WAL_COMMIT => {
                let data_slice = &bytes[txn_start..rec_start];
                let Some(Ok((seq, _, _, _))) = commit::open_wal_commit(rec, data_slice) else {
                    break;
                };
                head = seq;
                txn_start = pos;
            }
            _ => break,
        }
    }
    Ok(head)
}

fn cleanup_adopt_rollback_files(root: &Path, commits_file: Option<&str>, anns_file: Option<&str>) {
    let mut removed = false;
    for name in [
        Some(ADOPT_ROLLBACK_COMMITS_FILE),
        Some(ADOPT_ROLLBACK_ANNOTATIONS_FILE),
        commits_file,
        anns_file,
    ]
    .into_iter()
    .flatten()
    {
        let p = root.join(name);
        if std::fs::remove_file(&p).is_ok() {
            removed = true;
        }
    }
    if removed {
        let _ = sync_dir(root);
    }
}

/// Reconcile pre-`Catalog::open` / pre-`Annotations::open` state for an interrupted
/// generation adoption, deciding commit vs rollback strictly from whether `CURRENT`
/// switched to `pa.target_generation` (P1-1).
///
/// Must run after `validate_current_generation` and BEFORE `Catalog::open`, `open_history`,
/// and `Annotations::open`. Recovery is idempotent across repeated crashes: rollback backup
/// files stay intact until `pending_adoption` is durably cleared from `replication.json`.
pub(super) fn recover_pending_adoption_files(
    root: &Path,
    rep: &mut ReplicationFile,
    current_gen_name: &str,
) -> Result<()> {
    let Some(pa) = rep.pending_adoption.as_ref() else {
        cleanup_adopt_rollback_files(root, None, None);
        return Ok(());
    };
    if current_gen_name == pa.target_generation {
        // `CURRENT` switched to the adopted generation: live `commits.bin` and
        // `annotations.bin` already hold the adopted metadata. `reconcile_open_replication`
        // will finalize `cut_record_hash`, `min_history_generation`, clear `pending_adoption`,
        // and clean up rollback files once `Catalog` and `Annotations` have opened.
        return Ok(());
    }

    // `CURRENT` did NOT switch to `pa.target_generation`: roll back any same-head metadata
    // replacements from their durable backups before opening `Catalog` or `Annotations`.
    let pa = rep.pending_adoption.take().expect("checked above");
    if pa.same_head {
        if let Some(rc) = pa.rollback_commits.as_deref() {
            let backup = root.join(rc);
            if backup.is_file() {
                let bytes = std::fs::read(&backup)?;
                write_atomic(&root.join("commits.bin"), &bytes)?;
            }
        }
        if let Some(ra) = pa.rollback_annotations.as_deref() {
            let backup = root.join(ra);
            if backup.is_file() {
                let bytes = std::fs::read(&backup)?;
                write_atomic(&root.join("annotations.bin"), &bytes)?;
            }
        } else {
            let ann_path = root.join("annotations.bin");
            match std::fs::remove_file(&ann_path) {
                Ok(()) => sync_dir(root)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    write_replication_file(root, rep)?;
    sync_dir(root)?;
    cleanup_adopt_rollback_files(
        root,
        pa.rollback_commits.as_deref(),
        pa.rollback_annotations.as_deref(),
    );
    Ok(())
}

/// Reconcile any in-flight replicated batch or generation adoption recorded in
/// `replication.json` against the actual replayed WAL head and active generation so WAL,
/// catalog, annotations, and the replication cursor always recover to the exact same
/// applied prefix.
pub(super) fn reconcile_open_replication(
    root: &Path,
    rep: &mut ReplicationFile,
    current_gen_name: &str,
    head_seq: u64,
    dataset_id: uuid::Uuid,
    catalog: &mut Catalog,
    annotations: &mut Annotations,
) -> Result<()> {
    let mut dirty = false;
    let mut cleanup_rollback: Option<(Option<String>, Option<String>)> = None;

    if let Some(pb) = rep.pending_batch.take() {
        // Ensure `commits.bin` is durable on disk BEFORE clearing `pending_batch`, even when
        // `Catalog::open` found all records already present in the OS page cache (P1-3).
        catalog.sync_all()?;
        // Collect all recovered `(stream_pos, record_hash)` entries across both durable data
        // commits (`entry.seq <= head_seq`) and preceding settings records whose dependent
        // data commit survived (`required_seq <= head_seq`). Trailing settings updates
        // (`required_seq == None`) or settings updates ahead of unrecovered data commits are
        // intentionally omitted so recovery never advances past missing data.
        let mut recovered_hashes: Vec<(u64, [u8; 32])> =
            Vec::with_capacity(pb.entries.len() + pb.settings_entries.len());
        for entry in pb.entries {
            if entry.seq > head_seq {
                continue;
            }
            let hash = hex_decode_32(&entry.record_hash)?;
            if entry.message.is_some() || entry.digest.is_some() {
                let existing = annotations.get(entry.seq);
                if existing.is_none() {
                    let digest = entry.digest.as_deref().map(hex_decode_32).transpose()?;
                    let ann = Annotation {
                        message: entry.message.map(Arc::<str>::from),
                        digest,
                    };
                    if !ann.is_empty() {
                        annotations.append(entry.seq, ann, dataset_id, || 0)?;
                    }
                }
            }
            recovered_hashes.push((entry.stream_pos, hash));
        }
        for s_entry in pb.settings_entries {
            if s_entry.required_seq.is_some_and(|req| req <= head_seq) {
                let hash = hex_decode_32(&s_entry.record_hash)?;
                recovered_hashes.push((s_entry.stream_pos, hash));
            }
        }
        recovered_hashes.sort_unstable_by_key(|(pos, _)| *pos);
        for (pos, hash) in recovered_hashes {
            rep.note_record_hash(pos, hash);
        }
        dirty = true;
    }

    if let Some(pa) = rep.pending_adoption.take() {
        // Decide adoption acceptance strictly from the active generation (never `head_seq >= pa.head_seq`,
        // which is already true on the old generation for every same-head adoption; P1-1).
        if current_gen_name == pa.target_generation {
            if pa.same_head {
                let gen_no = commit::generation_number(&pa.target_generation);
                rep.min_history_generation =
                    Some(rep.min_history_generation.unwrap_or(0).max(gen_no));
                rep.prune_record_hashes_through(pa.cut_stream_pos);
            }
            if let Some(h) = pa.cut_record_hash {
                let hash = hex_decode_32(&h)?;
                rep.note_record_hash(pa.cut_stream_pos, hash);
            } else if pa.same_head || pa.cut_stream_pos > rep.applied_stream_pos {
                rep.applied_stream_pos = pa.cut_stream_pos;
                rep.last_record_hash = None;
            }
        }
        cleanup_rollback = Some((pa.rollback_commits, pa.rollback_annotations));
        dirty = true;
    }

    if dirty {
        rep.format = required_replication_format(rep);
        write_replication_file(root, rep)?;
        sync_dir(root)?;
    }
    if let Some((rc, ra)) = cleanup_rollback {
        cleanup_adopt_rollback_files(root, rc.as_deref(), ra.as_deref());
    }
    Ok(())
}

/// Recursively fsync every regular file and directory in `dir` before switching `CURRENT`.
fn sync_tree_files(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            sync_tree_files(&path)?;
        } else if ty.is_file() {
            crate::fsutil::sync_file(&path)?;
        }
    }
    sync_dir(dir)?;
    Ok(())
}

/// Scan a generation's `wal.log` for the committed `next_bnode` recorded at `target_seq`.
fn scan_wal_next_bnode(wal_path: &Path, target_seq: u64) -> Result<Option<u64>> {
    let bytes = match std::fs::read(wal_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    #[cfg(any(test, feature = "failpoints"))]
    next_bnode_stats::on_scan(wal_path, bytes.len() as u64);
    if (bytes.len() as u64) < wal::HEADER_BYTES {
        return Ok(None);
    }
    let mut pos = wal::HEADER_BYTES as usize;
    let mut txn_start = pos;
    while pos + WAL_REC <= bytes.len() {
        let rec: &[u8; WAL_REC] = bytes[pos..pos + WAL_REC].try_into().unwrap();
        let rec_start = pos;
        pos += WAL_REC;
        match rec[0] {
            WAL_INSERT | WAL_DELETE | WAL_CONFIGURATION | WAL_CONTROL => {}
            WAL_COMMIT => {
                let data_slice = &bytes[txn_start..rec_start];
                let Some(Ok((seq, _, _, _))) = commit::open_wal_commit(rec, data_slice) else {
                    break;
                };
                if seq == target_seq {
                    let nb = u64::from_le_bytes(rec[1..9].try_into().unwrap());
                    return Ok(Some(nb));
                }
                if seq > target_seq {
                    return Ok(None);
                }
                txn_start = pos;
            }
            _ => break,
        }
    }
    Ok(None)
}

/// Reads historical `next_bnode` counters for ascending commits (see
/// [`Store::commit_next_bnodes`]).
///
/// Each answer is the value [`Store::commit_next_bnode`] gives. A commit the open walk
/// cannot answer, because it lies outside the walk's log, the log ends or is damaged
/// before it, or the live generation changed, is answered by `commit_next_bnode`, and
/// the next commit after it opens a new walk.
pub struct CommitNextBnodes<'a> {
    store: &'a Store,
    walk: Option<NextBnodeWalk>,
}

impl CommitNextBnodes<'_> {
    /// The `next_bnode` counter committed at `seq`.
    pub fn get(&mut self, seq: u64) -> Result<u64> {
        if seq == 0 || self.store.root.is_none() {
            return self.store.commit_next_bnode(seq);
        }
        if self
            .walk
            .as_ref()
            .is_some_and(|w| !self.store.next_bnode_walk_valid(w, seq))
        {
            self.walk = None;
        }
        if self.walk.is_none() {
            self.walk = self.store.open_next_bnode_walk(seq)?;
        }
        if let Some(walk) = &mut self.walk {
            if let Some(nb) = walk.advance_to(seq) {
                return Ok(nb);
            }
            self.walk = None;
        }
        self.store.commit_next_bnode(seq)
    }
}

/// A forward walk of one generation's log for [`CommitNextBnodes`]. It reads from the
/// log's first transaction, so every commit it answers for comes after a prefix whose
/// checksums it verified in the file's current contents, as the per-commit scan does.
struct NextBnodeWalk {
    walk: wal::WalNextBnodes,
    /// the last commit the walk may answer for
    upper: u64,
    /// the live generation's name when the walk opened
    live_generation: String,
    /// a sealed generation's number, directory and base commit (`None`: the live log)
    sealed: Option<(u32, PathBuf, u64)>,
    /// the store root whose test counters the walk updates
    #[cfg(any(test, feature = "failpoints"))]
    stats_root: PathBuf,
}

impl NextBnodeWalk {
    /// A walk of `path` from the start of a generation whose base is `base`, or `None`
    /// when the log cannot be opened.
    fn open(
        path: &Path,
        base: u64,
        upper: u64,
        live_generation: String,
        sealed: Option<(u32, PathBuf, u64)>,
    ) -> Option<NextBnodeWalk> {
        let walk = wal::WalNextBnodes::open(path, base).ok()?;
        #[cfg(any(test, feature = "failpoints"))]
        let stats_root = next_bnode_stats::root_of(path);
        #[cfg(any(test, feature = "failpoints"))]
        next_bnode_stats::on_walk_open(&stats_root, walk.buffer_bytes() as u64);
        Some(NextBnodeWalk {
            walk,
            upper,
            live_generation,
            sealed,
            #[cfg(any(test, feature = "failpoints"))]
            stats_root,
        })
    }

    /// Read forward to commit `seq` and return its verified `next_bnode`, or `None` when
    /// the log ends, is damaged or skips past `seq` first.
    fn advance_to(&mut self, seq: u64) -> Option<u64> {
        loop {
            if self.walk.seq() >= seq {
                return None;
            }
            match self.walk.next() {
                Ok(Some((got, nb))) => {
                    #[cfg(any(test, feature = "failpoints"))]
                    next_bnode_stats::on_walk_txn(&self.stats_root);
                    if got == seq {
                        return Some(nb);
                    }
                }
                Ok(None) | Err(_) => return None,
            }
        }
    }
}

/// Test counters of the log reads behind historical `next_bnode` lookups, per thread and
/// per store root. The per-root counters see lookups made on any thread, such as a
/// server's blocking workers.
#[cfg(any(test, feature = "failpoints"))]
pub mod next_bnode_stats {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// What has been read for `next_bnode` lookups since the last reset.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct NextBnodeWalStats {
        /// whole-log scans by [`Store::commit_next_bnode`](crate::store::Store::commit_next_bnode)
        pub whole_log_scans: u64,
        /// bytes those scans read
        pub whole_log_bytes: u64,
        /// forward walks opened by [`CommitNextBnodes`](crate::store::CommitNextBnodes)
        pub walks_opened: u64,
        /// transactions those walks read and verified
        pub walk_transactions: u64,
        /// the largest read buffer a walk held, which is all the memory a walk holds
        pub walk_buffer_bytes: u64,
    }

    thread_local! {
        static STATS: Cell<NextBnodeWalStats> = const {
            Cell::new(NextBnodeWalStats {
                whole_log_scans: 0,
                whole_log_bytes: 0,
                walks_opened: 0,
                walk_transactions: 0,
                walk_buffer_bytes: 0,
            })
        };
    }

    static BY_ROOT: Mutex<BTreeMap<PathBuf, NextBnodeWalStats>> = Mutex::new(BTreeMap::new());

    /// The store root of a generation's `wal.log`.
    pub(super) fn root_of(wal: &Path) -> PathBuf {
        wal.parent()
            .and_then(Path::parent)
            .unwrap_or(Path::new(""))
            .to_path_buf()
    }

    fn update(root: &Path, f: impl Fn(&mut NextBnodeWalStats)) {
        STATS.with(|s| {
            let mut v = s.get();
            f(&mut v);
            s.set(v);
        });
        let mut by_root = BY_ROOT.lock().unwrap_or_else(|e| e.into_inner());
        f(by_root.entry(root.to_path_buf()).or_default());
    }

    /// The current thread's counters.
    pub fn get() -> NextBnodeWalStats {
        STATS.with(Cell::get)
    }

    /// Reset the current thread's counters.
    pub fn reset() {
        STATS.with(|s| s.set(NextBnodeWalStats::default()));
    }

    /// The counters of lookups on the store at `root`, made on any thread.
    pub fn for_root(root: &Path) -> NextBnodeWalStats {
        BY_ROOT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(root)
            .copied()
            .unwrap_or_default()
    }

    /// Reset the counters of the store at `root`.
    pub fn reset_root(root: &Path) {
        BY_ROOT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(root);
    }

    pub(super) fn on_scan(wal: &Path, bytes: u64) {
        update(&root_of(wal), |s| {
            s.whole_log_scans += 1;
            s.whole_log_bytes += bytes;
        });
    }

    pub(super) fn on_walk_open(root: &Path, buffer: u64) {
        update(root, |s| {
            s.walks_opened += 1;
            s.walk_buffer_bytes = s.walk_buffer_bytes.max(buffer);
        });
    }

    pub(super) fn on_walk_txn(root: &Path) {
        update(root, |s| s.walk_transactions += 1);
    }
}

/// Relabel blank nodes inside a replicated term by parsing stored `b<hex>` labels directly
/// into their primary blank-node ids without allocating local counters (spec F10 §4.2).
fn parse_replicated_bnode(b: &BlankNode) -> Result<Id> {
    parse_bnode_label(b.as_str()).ok_or_else(|| {
        Error::Diverged(format!(
            "replicated blank node label '{}' is not in stored b<hex> form",
            b.as_str()
        ))
    })
}

fn verify_replicated_term_bnodes(t: &Term) -> Result<()> {
    match t {
        Term::BlankNode(b) => {
            let _ = parse_replicated_bnode(b)?;
            Ok(())
        }
        Term::Triple(tr) => {
            if let NamedOrBlankNode::BlankNode(b) = &tr.subject {
                let _ = parse_replicated_bnode(b)?;
            }
            verify_replicated_term_bnodes(&tr.object)
        }
        Term::Literal(l) if cdt::may_name_bnodes(l) => {
            let mut bad: Option<String> = None;
            let _ = cdt::relabel_literal(l, &mut |b| {
                if parse_bnode_label(b).is_none() {
                    bad = Some(b.to_string());
                }
                b.to_string()
            });
            if let Some(label) = bad {
                return Err(Error::Diverged(format!(
                    "replicated CDT literal blank node '{label}' is not in stored b<hex> form"
                )));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Format a quad as a canonical N-Quads line matching [`annotations::change_digest`].
fn quad_to_nquads_line(q: &Quad) -> String {
    let mut s = String::new();
    match &q.subject {
        NamedOrBlankNode::NamedNode(n) => s.push_str(&n.to_string()),
        NamedOrBlankNode::BlankNode(b) => {
            s.push_str("_:");
            s.push_str(b.as_str());
        }
    }
    s.push(' ');
    s.push_str(&q.predicate.to_string());
    s.push(' ');
    write_nquads_term(&mut s, &q.object);
    match &q.graph_name {
        GraphName::DefaultGraph => {}
        GraphName::NamedNode(n) => {
            s.push(' ');
            s.push_str(&n.to_string());
        }
        GraphName::BlankNode(b) => {
            s.push_str(" _:");
            s.push_str(b.as_str());
        }
    }
    s.push_str(" .");
    s
}

fn write_nquads_term(out: &mut String, t: &Term) {
    match t {
        Term::NamedNode(n) => out.push_str(&n.to_string()),
        Term::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(b.as_str());
        }
        Term::Literal(l) => out.push_str(&l.to_string()),
        Term::Triple(tr) => {
            out.push_str("<<( ");
            match &tr.subject {
                NamedOrBlankNode::NamedNode(n) => out.push_str(&n.to_string()),
                NamedOrBlankNode::BlankNode(b) => {
                    out.push_str("_:");
                    out.push_str(b.as_str());
                }
            }
            out.push(' ');
            out.push_str(&tr.predicate.to_string());
            out.push(' ');
            write_nquads_term(out, &tr.object);
            out.push_str(" )>>");
        }
    }
}

fn intern_replicated_quad(gen_: &Generation, q: &Quad) -> Result<[Id; 4]> {
    let s = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => intern_term_into_gen(gen_, &Term::NamedNode(n.clone()))?,
        NamedOrBlankNode::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    let p = intern_term_into_gen(gen_, &Term::NamedNode(q.predicate.clone()))?;
    verify_replicated_term_bnodes(&q.object)?;
    let o = match &q.object {
        Term::BlankNode(b) => parse_replicated_bnode(b)?,
        other => intern_term_into_gen(gen_, other)?,
    };
    let g = match &q.graph_name {
        GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
        GraphName::NamedNode(n) => intern_term_into_gen(gen_, &Term::NamedNode(n.clone()))?,
        GraphName::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    Ok([s, p, o, g])
}

fn lookup_replicated_quad(gen_: &Generation, q: &Quad) -> Result<Option<[Id; 4]>> {
    let s = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => {
            let Some(id) = lookup_term_in_gen(gen_, &Term::NamedNode(n.clone()))? else {
                return Ok(None);
            };
            id
        }
        NamedOrBlankNode::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    let Some(p) = lookup_term_in_gen(gen_, &Term::NamedNode(q.predicate.clone()))? else {
        return Ok(None);
    };
    verify_replicated_term_bnodes(&q.object)?;
    let o = match &q.object {
        Term::BlankNode(b) => parse_replicated_bnode(b)?,
        other => {
            let Some(id) = lookup_term_in_gen(gen_, other)? else {
                return Ok(None);
            };
            id
        }
    };
    let g = match &q.graph_name {
        GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
        GraphName::NamedNode(n) => {
            let Some(id) = lookup_term_in_gen(gen_, &Term::NamedNode(n.clone()))? else {
                return Ok(None);
            };
            id
        }
        GraphName::BlankNode(b) => parse_replicated_bnode(b)?,
    };
    Ok(Some([s, p, o, g]))
}

fn intern_term_into_gen(gen_: &Generation, t: &Term) -> Result<Id> {
    crate::nesting::check_triple_term(t)?;
    if let Some(id) = id::inline_id(t) {
        return Ok(id);
    }
    let mut foreign = None;
    let mut key = Vec::new();
    id::write_term_key_with(t, &mut key, &mut |b| match parse_bnode_label(b.as_str()) {
        Some(id) => id.payload(),
        None => {
            foreign.get_or_insert_with(|| b.as_str().to_string());
            0
        }
    });
    if let Some(label) = foreign {
        return Err(Error::Diverged(format!(
            "replicated blank node _:{label} is not in stored b<hex> form"
        )));
    }
    if let Term::BlankNode(b) = t {
        return Ok(parse_bnode_label(b.as_str()).expect("checked above"));
    }
    gen_.intern_key(&key)
}

fn lookup_term_in_gen(gen_: &Generation, t: &Term) -> Result<Option<Id>> {
    if let Some(id) = id::inline_id(t) {
        return Ok(Some(id));
    }
    let mut foreign = None;
    let mut key = Vec::new();
    id::write_term_key_with(t, &mut key, &mut |b| match parse_bnode_label(b.as_str()) {
        Some(id) => id.payload(),
        None => {
            foreign.get_or_insert_with(|| b.as_str().to_string());
            0
        }
    });
    if let Some(label) = foreign {
        return Err(Error::Diverged(format!(
            "replicated blank node _:{label} is not in stored b<hex> form"
        )));
    }
    if let Term::BlankNode(b) = t {
        return Ok(Some(parse_bnode_label(b.as_str()).expect("checked above")));
    }
    if let Some(id) = gen_.base_id_for_write(&key)? {
        return Ok(Some(id));
    }
    Ok(gen_.dvocab.find(&key).map(Id::delta))
}

fn quad_present_in(base: &Snapshot, delta: &Delta, q: &[Id; 4]) -> Result<(bool, bool)> {
    let idx = Perm::Spo.index();
    let key = Perm::Spo.to_key(q);
    let in_base = base.generation.perms[idx].contains(&base.cache, &key)?;
    let present = delta.ins[idx].contains(&key) || (in_base && !delta.del[idx].contains(&key));
    Ok((present, in_base))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Move `src` to `dst`, falling back to recursive copy + remove on cross-device rename (`EXDEV`).
fn move_dir_into(src: &Path, dst: &Path) -> Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            copy_dir_recursive(src, dst)?;
            let _ = std::fs::remove_dir_all(src);
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// The role of a branch's dataset, held against a change.
pub(super) type MainRole = parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, Role>;

fn writable(role: &Role) -> Result<()> {
    match role {
        Role::Primary => Ok(()),
        Role::Replica { .. } => Err(Error::ReadReplica { primary: None }),
        Role::Demoted => Err(Error::Demoted),
    }
}

impl Store {
    /// Current replication role of this dataset (`Primary`, `Replica`, or `Demoted`).
    pub fn role(&self) -> Role {
        self.role.read().clone()
    }

    /// Apply `change` to a copy of the replication state, write it durably to
    /// `replication.json` and only then make it the in-memory state, so that a later write
    /// cannot persist a change whose caller was told it failed.
    ///
    /// When the file was replaced but its directory sync failed, either version may be found
    /// after a crash, so the writer is poisoned until the store is reopened.
    fn replace_replication_state(
        &self,
        w: &mut WriterState,
        rep: &mut ReplicationRuntime,
        change: impl FnOnce(&mut ReplicationFile),
    ) -> Result<()> {
        let mut next = rep.file.clone();
        change(&mut next);
        if let Some(root) = &self.root {
            replace_replication_file(root, &next)?;
            sync_dir(root).inspect_err(|_| w.poisoned = true)?;
        }
        rep.file = next;
        Ok(())
    }

    /// The last write of a promotion or lineage adoption, which clears its intent. The
    /// identity files have already changed, so any failure poisons the writer and the
    /// history epoch, and the next open completes the change from the intent on disk.
    fn finish_identity_change(
        &self,
        w: &mut WriterState,
        change: impl FnOnce(&mut ReplicationFile),
    ) -> Result<()> {
        let mut rep = self.replication.lock();
        let res = self.replace_replication_state(w, &mut rep, change);
        rep.history_epoch = rep.history_epoch.wrapping_add(1);
        if res.is_err() {
            w.poisoned = true;
            rep.history_poisoned = true;
        }
        res
    }

    /// Set the dataset's replication role durably in `replication.json`.
    pub fn set_role(&self, role: Role) -> Result<()> {
        self.set_role_with_transition(role, None)
    }

    /// Set the dataset's replication role durably in `replication.json`, optionally recording
    /// the administrative transition kind (`"promote"`, `"demote"`, `"follow"`). Fails with
    /// [`Error::WriterBusy`] while the write transaction waits for application code, and
    /// with [`Error::Poisoned`] once the writer is poisoned.
    pub fn set_role_with_transition(&self, role: Role, transition: Option<&str>) -> Result<()> {
        self.change_role(role, transition, false)
    }

    /// Set `role` again to undo a role change. Unlike [`set_role`](Self::set_role) this also
    /// runs on a writer that a failed role change poisoned, since the failed directory sync
    /// can leave the refused role in `replication.json`, where the next open would find it.
    /// `role` must then be the role in memory, which the failure left unchanged, and the
    /// writer stays poisoned. Every other call on a poisoned writer fails with
    /// [`Error::Poisoned`] and writes nothing.
    pub fn restore_role(&self, role: Role) -> Result<()> {
        self.change_role(role, None, true)
    }

    fn change_role(&self, role: Role, transition: Option<&str>, undo: bool) -> Result<()> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        // A failed group commit poisons the writer only once the group is drained, which
        // this does. It comes before the publish fence, which draining takes itself.
        let mut w = self.admitted_writer()?;
        if w.poisoned && !undo {
            return Err(Error::Poisoned);
        }
        let _fence = self.lock_branch_publish_fence()?;
        let mut rep = self.replication.lock();
        if w.poisoned && !(rep.refused_role_on_disk && *self.role.read() == role) {
            return Err(Error::Poisoned);
        }
        let res = self.replace_replication_state(&mut w, &mut rep, |file| {
            file.set_role(&role);
            if let Some(t) = transition {
                file.last_transition = Some(t.to_string());
            }
        });
        // on a poisoned writer only the undo of such a change gets here
        rep.refused_role_on_disk = res.is_err() && w.poisoned;
        res?;
        *self.role.write() = role;
        Ok(())
    }

    /// Refuse ordinary local writes when the dataset is a `Replica` or `Demoted`
    /// (spec F10 §2.4, §2.7).
    #[doc(hidden)]
    pub fn check_writable_role(&self) -> Result<()> {
        writable(&self.role.read())
    }

    /// For a branch, whose role is its own, refuse unless its dataset is a primary, and keep
    /// a role change of the dataset waiting until the guard drops. The holder must not read
    /// the dataset's role again, since a waiting change blocks new readers. `None` for the
    /// dataset's own store, whose role changes under its writer lock.
    pub(super) fn hold_main_role(&self) -> Result<Option<MainRole>> {
        if !self.is_branch() {
            return Ok(None);
        }
        let role = self
            .branching
            .set()
            .and_then(|set| set.main_role())
            .ok_or_else(|| Error::Conflict("the dataset of the branch is closed".into()))?;
        let held = role.read_arc();
        writable(&held)?;
        Ok(Some(held))
    }

    /// Previous dataset identities before promotions, oldest first (spec F10 §4.7).
    pub fn lineage(&self) -> Vec<LineageEntry> {
        self.lineage.read().clone()
    }

    /// Originating dataset UUID for commit `seq` under this dataset's lineage chain.
    /// Commits at or before an ancestor's fork `end` belong to that ancestor UUID so
    /// canonical record hashes remain identical before and after failover.
    pub fn origin_dataset_id(&self, seq: u64) -> uuid::Uuid {
        let lin = self.lineage.read();
        for entry in lin.iter() {
            if seq <= entry.end {
                return entry.id;
            }
        }
        self.dataset_id()
    }

    /// Check `(query_id, seq)` against this dataset's current id and lineage chain.
    pub fn check_lineage(&self, query_id: uuid::Uuid, seq: u64) -> LineageCheck {
        let cur = self.dataset_id();
        let lin = self.lineage.read();
        check_lineage(cur, &lin, query_id, seq)
    }

    /// Snapshot of this dataset's persisted replication metadata (`replication.json`).
    pub fn replication_file(&self) -> ReplicationFile {
        self.replication.lock().file.clone()
    }

    /// Look up the canonical `recordHash` stored for `seq` (`0` returns `[0u8; 32]`).
    pub fn canonical_record_hash(&self, seq: u64) -> Result<Option<[u8; 32]>> {
        if seq == 0 {
            return Ok(Some([0u8; 32]));
        }
        self.replication.lock().file.hash_at(seq)
    }

    /// Snapshot the current monotonic history epoch token used to fence cascade response
    /// construction and canonical hash cache publication against same-head replacement.
    pub fn history_epoch(&self) -> HistoryEpoch {
        let rep = self.replication.lock();
        HistoryEpoch {
            epoch: rep.history_epoch,
            min_history_generation: rep.file.min_history_generation.unwrap_or(0),
            dataset_id: self.dataset_id(),
            in_progress: rep.same_head_in_progress || rep.history_poisoned,
        }
    }

    /// Return true iff `expected` is a stable epoch that still matches this store's live
    /// history lineage and no same-head replacement is in progress or poisoned.
    pub fn check_history_epoch(&self, expected: HistoryEpoch) -> bool {
        if !expected.is_stable() {
            return false;
        }
        let rep = self.replication.lock();
        !rep.same_head_in_progress
            && !rep.history_poisoned
            && rep.history_epoch == expected.epoch
            && rep.file.min_history_generation.unwrap_or(0) == expected.min_history_generation
            && self.dataset_id() == expected.dataset_id
    }

    /// Execute `f` while holding the store's replication epoch lock iff `expected` is still
    /// stable and matches this store's live history lineage.
    ///
    /// Used to synchronize publication steps (such as capture registry promotion) with
    /// epoch validation so a concurrent same-head replacement cannot interleave between
    /// checking the epoch and registering an obsolete snapshot.
    pub fn with_history_epoch_checked<T>(
        &self,
        expected: HistoryEpoch,
        f: impl FnOnce() -> T,
    ) -> Option<T> {
        if !expected.is_stable() {
            return None;
        }
        let rep = self.replication.lock();
        if rep.same_head_in_progress
            || rep.history_poisoned
            || rep.history_epoch != expected.epoch
            || rep.file.min_history_generation.unwrap_or(0) != expected.min_history_generation
            || self.dataset_id() != expected.dataset_id
        {
            return None;
        }
        Some(f())
    }

    fn poison_history_epoch(&self) {
        let mut rep = self.replication.lock();
        rep.history_poisoned = true;
        rep.history_epoch = rep.history_epoch.wrapping_add(1);
    }

    /// Cache (and optionally persist to `replication.json`) the canonical `recordHash` for
    /// commit `seq` on a primary without altering `applied_stream_pos` or `followers`.
    pub fn note_canonical_record_hash(
        &self,
        seq: u64,
        hash: [u8; 32],
        persist: bool,
    ) -> Result<()> {
        let _fence = self.lock_branch_publish_fence()?;
        let mut rep = self.replication.lock();
        rep.file.record_hashes.insert(seq, hex_encode(&hash));
        while rep.file.record_hashes.len() > crate::replication::MAX_RETAINED_RECORD_HASHES {
            if let Some(&oldest) = rep.file.record_hashes.keys().next() {
                rep.file.record_hashes.remove(&oldest);
            }
        }
        if persist && let Some(root) = &self.root {
            write_replication_file(root, &rep.file)?;
            sync_dir(root)?;
        }
        Ok(())
    }

    /// Epoch-fenced version of [`Store::note_canonical_record_hash`].
    ///
    /// Returns `Ok(false)` without mutating `record_hashes` or writing `replication.json`
    /// if a same-head replacement is in progress, poisoned, or superseded history since
    /// `expected` was sampled.
    pub fn note_canonical_record_hash_for_epoch(
        &self,
        seq: u64,
        hash: [u8; 32],
        persist: bool,
        expected: HistoryEpoch,
    ) -> Result<bool> {
        let _fence = self.lock_branch_publish_fence()?;
        if !expected.is_stable() {
            return Ok(false);
        }
        let mut rep = self.replication.lock();
        if rep.same_head_in_progress
            || rep.history_poisoned
            || rep.history_epoch != expected.epoch
            || rep.file.min_history_generation.unwrap_or(0) != expected.min_history_generation
            || self.dataset_id() != expected.dataset_id
        {
            return Ok(false);
        }
        rep.file.record_hashes.insert(seq, hex_encode(&hash));
        while rep.file.record_hashes.len() > crate::replication::MAX_RETAINED_RECORD_HASHES {
            if let Some(&oldest) = rep.file.record_hashes.keys().next() {
                rep.file.record_hashes.remove(&oldest);
            }
        }
        if persist && let Some(root) = &self.root {
            write_replication_file(root, &rep.file)?;
            sync_dir(root)?;
        }
        Ok(true)
    }

    /// Record the last applied followed settings tag in `replication.json`.
    pub fn set_replication_settings_tag(&self, tag: Option<String>) -> Result<()> {
        let _fence = self.lock_branch_publish_fence()?;
        let mut rep = self.replication.lock();
        rep.file.settings_tag = tag;
        if let Some(root) = &self.root {
            write_replication_file(root, &rep.file)?;
            sync_dir(root)?;
        }
        Ok(())
    }

    /// Replace the prefix map on a replica from the primary's followed settings without
    /// hitting the ordinary user write fence (spec F10 §4.6).
    pub fn apply_replicated_prefixes(&self, prefixes: BTreeMap<String, String>) -> Result<()> {
        self.apply_replicated_prefixes_with_removed(prefixes, BTreeSet::new())
    }

    /// Replace both the prefix map and the removed-prefixes layer on a replica durably
    /// without hitting the ordinary user write fence (spec F10 §4.6, C20 §3.2).
    pub fn apply_replicated_prefixes_with_removed(
        &self,
        prefixes: BTreeMap<String, String>,
        removed: BTreeSet<String>,
    ) -> Result<()> {
        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "apply_replicated_prefixes requires a replica dataset".into(),
            ));
        }
        let _fence = self.lock_branch_publish_fence()?;
        // Acquire `removed_prefixes` before `prefixes` (matching `set_prefix` lock order).
        let mut cur_removed = self.removed_prefixes.lock();
        let mut cur_prefixes = self.prefixes.lock();
        if let Some(root) = &self.root {
            let p_bytes = serde_json::to_vec_pretty(&prefixes)
                .map_err(|e| Error::Invalid(format!("serializing prefixes: {e}")))?;
            write_atomic(&root.join("prefixes.json"), &p_bytes)?;
            let r_path = root.join(REMOVED_PREFIXES_FILE);
            if removed.is_empty() {
                match std::fs::remove_file(&r_path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            } else {
                let r_bytes = serde_json::to_vec_pretty(&removed)
                    .map_err(|e| Error::Invalid(format!("serializing removed prefixes: {e}")))?;
                write_atomic(&r_path, &r_bytes)?;
            }
            sync_dir(root)?;
        }
        *cur_removed = removed;
        *cur_prefixes = prefixes;
        Ok(())
    }

    /// Update the primary's follower registry and history hold for `name` (spec F10 §2.3.3).
    ///
    /// Evicts expired followers from both the registry and hold TTL table and enforces
    /// [`MAX_FOLLOWER_RECORDS`] to bound persistent metadata growth.
    pub fn record_follower(
        &self,
        name: &str,
        applied: u64,
        applied_stream_pos: u64,
        last_record_hash: Option<String>,
        address: Option<String>,
        hold_ttl_ms: u64,
    ) -> Result<()> {
        self.check_branch_writable()?;
        // Read the clock (which may invoke a test/custom clock callback) BEFORE acquiring
        // `publish_fence`, then linearize the durable `replication.json` write against
        // branch deletion/retirement under `publish_fence`.
        let now = self.now_ms();
        let _fence = self.lock_branch_publish_fence()?;
        let expire_window = if hold_ttl_ms > 0 {
            hold_ttl_ms.min(i64::MAX as u64) as i64
        } else {
            FOLLOWER_IDLE_EXPIRE_MS
        };
        let mut rep = self.replication.lock();
        rep.file.followers.insert(
            name.to_string(),
            FollowerRecord {
                name: name.to_string(),
                applied,
                applied_stream_pos,
                last_record_hash,
                address,
                last_seen_ms: now,
            },
        );
        if hold_ttl_ms > 0 {
            rep.hold_ttls.insert(
                name.to_string(),
                now.saturating_add(hold_ttl_ms.min(i64::MAX as u64) as i64),
            );
        } else {
            rep.hold_ttls.remove(name);
        }

        // Expire stale followers from both maps.
        {
            let rt = &mut *rep;
            rt.file
                .followers
                .retain(|_, f| f.last_seen_ms.saturating_add(expire_window) > now);
            rt.hold_ttls
                .retain(|k, &mut exp| exp > now && rt.file.followers.contains_key(k));
        }

        // Bound total follower records by evicting oldest last_seen_ms first.
        while rep.file.followers.len() > MAX_FOLLOWER_RECORDS {
            if let Some(oldest_name) = rep
                .file
                .followers
                .values()
                .min_by_key(|f| (f.last_seen_ms, f.name.clone()))
                .map(|f| f.name.clone())
            {
                rep.file.followers.remove(&oldest_name);
                rep.hold_ttls.remove(&oldest_name);
            } else {
                break;
            }
        }

        let active_holds: Vec<ReplicaHold> = rep
            .file
            .followers
            .values()
            .filter_map(|f| {
                let expires_ms = *rep.hold_ttls.get(&f.name)?;
                if expires_ms > now {
                    Some(ReplicaHold {
                        name: f.name.clone(),
                        applied: f.applied,
                        expires_ms,
                    })
                } else {
                    None
                }
            })
            .collect();
        self.replica_holds.store(Arc::new(active_holds));
        if let Some(root) = &self.root {
            write_replication_file(root, &rep.file)?;
        }
        Ok(())
    }

    /// Initialize persisted follower holds on open with a configured hold TTL, evicting
    /// expired followers and enforcing [`MAX_FOLLOWER_RECORDS`] before history GC runs.
    pub fn refresh_follower_holds(&self, hold_ttl_ms: u64) {
        if self.check_branch_writable().is_err() {
            return;
        }
        let now = self.now_ms();
        let Ok(_fence) = self.lock_branch_publish_fence() else {
            return;
        };
        let expire_window = if hold_ttl_ms > 0 {
            hold_ttl_ms.min(i64::MAX as u64) as i64
        } else {
            FOLLOWER_IDLE_EXPIRE_MS
        };
        let mut rep = self.replication.lock();
        let before = rep.file.followers.len();
        rep.file
            .followers
            .retain(|_, f| f.last_seen_ms.saturating_add(expire_window) > now);
        while rep.file.followers.len() > MAX_FOLLOWER_RECORDS {
            if let Some(oldest_name) = rep
                .file
                .followers
                .values()
                .min_by_key(|f| (f.last_seen_ms, f.name.clone()))
                .map(|f| f.name.clone())
            {
                rep.file.followers.remove(&oldest_name);
            } else {
                break;
            }
        }
        rep.hold_ttls.clear();
        let mut active = Vec::new();
        if hold_ttl_ms > 0 {
            let ttl_i64 = hold_ttl_ms.min(i64::MAX as u64) as i64;
            let entries: Vec<(String, u64, i64)> = rep
                .file
                .followers
                .values()
                .filter_map(|f| {
                    let exp = f.last_seen_ms.saturating_add(ttl_i64);
                    (exp > now).then(|| (f.name.clone(), f.applied, exp))
                })
                .collect();
            for (name, applied, exp) in entries {
                rep.hold_ttls.insert(name.clone(), exp);
                active.push(ReplicaHold {
                    name,
                    applied,
                    expires_ms: exp,
                });
            }
        }
        self.replica_holds.store(Arc::new(active));
        if rep.file.followers.len() != before
            && let Some(root) = &self.root
        {
            let _ = write_replication_file(root, &rep.file);
        }
    }

    /// Create a consistent replication capture whose generation lease is recorded as
    /// `Hold::Capture(capture_id)` (`capture:<id>` in `/$/history/{ds}`, spec F10 §2.3.2).
    pub fn replication_capture(&self, capture_id: &str) -> Result<BackupCapture> {
        self.backup_capture_with_kind(capture_id, &Default::default(), LeaseKind::Capture)
    }

    /// Current durable `next_bnode` counter for the live store head.
    pub fn next_bnode_counter(&self) -> u64 {
        self.lock_writer_mutex().next_bnode
    }

    fn history_gone_err(&self, seq: u64) -> Error {
        Error::HistoryGone(Box::new(crate::history::HistoryGone {
            message: format!("commit {seq} is no longer reconstructable"),
            seq: Some(seq),
            at: None,
            head: self.head_commit().seq,
            snapshot: None,
            reconstructable: Vec::new(),
            metadata: self.commit(seq),
        }))
    }

    /// Historical `next_bnode` counter committed at position `seq` (independent of later
    /// blank-node allocations; returns `Error::HistoryGone` if the covering generation was
    /// pruned).
    pub fn commit_next_bnode(&self, seq: u64) -> Result<u64> {
        if seq == 0 {
            return Ok(0);
        }
        if self.root.is_none() {
            if let Some(&nb) = self.replication.lock().mem_commit_bnodes.get(&seq) {
                return Ok(nb);
            }
            crate::sparql::extensions::check_family(self.owner_dataset_id())?;
            let w = self.wait_writer_mutex()?;
            if w.head.seq == seq {
                return Ok(w.next_bnode);
            }
            // the error reads the head under the same lock
            drop(w);
            return Err(self.history_gone_err(seq));
        }

        let root = self.root.as_deref().expect("persistent root");
        // Check current generation first.
        let snap = self.current.load_full();
        let cur_dir = root.join(&snap.generation.name);
        if let Some((_, base, _)) = commit::read_gen_commit(&cur_dir)? {
            if seq == base.seq {
                return Ok(snap.generation.meta.next_bnode);
            }
            if seq > base.seq
                && seq <= snap.commit
                && let Some(nb) = scan_wal_next_bnode(&cur_dir.join("wal.log"), seq)?
            {
                return Ok(nb);
            }
        }

        // Check retained history generations (newest first).
        if let Some(hist) = &self.history {
            let gens: Vec<(u64, u64, PathBuf)> = hist
                .lock()
                .gens
                .values()
                .rev()
                .map(|g| (g.base.seq, g.end, g.dir.clone()))
                .collect();
            for (base_seq, end_seq, dir) in gens {
                if seq < base_seq || seq > end_seq {
                    continue;
                }
                if seq == base_seq {
                    let meta = crate::builder::read_index_meta(&dir, None)?;
                    return Ok(meta.next_bnode);
                }
                if let Some(nb) = scan_wal_next_bnode(&dir.join("wal.log"), seq)? {
                    return Ok(nb);
                }
            }
        }
        Err(self.history_gone_err(seq))
    }

    /// A reader of historical [`commit_next_bnode`](Self::commit_next_bnode) counters for
    /// commits requested in ascending order, as replication catch-up and hash
    /// reconstruction request them. It walks the covering generation's log forward once
    /// from its first transaction, verifying every checksum on the way as the per-commit
    /// lookup does, instead of reading and verifying the whole log for every commit. The
    /// walk streams the log through a fixed buffer and keeps no transaction data.
    pub fn commit_next_bnodes(&self) -> CommitNextBnodes<'_> {
        CommitNextBnodes {
            store: self,
            walk: None,
        }
    }

    /// Open a forward walk of the log that [`commit_next_bnode`](Self::commit_next_bnode)
    /// would scan first for `seq`, bounded to the commits for which that log is the one
    /// it consults first. `None` when the first source is not a log scan (a generation's
    /// base, the memory store) or the log cannot be opened, in which case the caller
    /// asks `commit_next_bnode` itself.
    fn open_next_bnode_walk(&self, seq: u64) -> Result<Option<NextBnodeWalk>> {
        let Some(root) = self.root.as_deref() else {
            return Ok(None);
        };
        let snap = self.current.load_full();
        let cur_name = snap.generation.name.clone();
        let cur_dir = root.join(&cur_name);
        let cur_base = commit::read_gen_commit(&cur_dir)?.map(|(_, base, _)| base.seq);
        if let Some(base) = cur_base {
            if seq == base {
                return Ok(None);
            }
            if seq > base && seq <= snap.commit {
                return Ok(NextBnodeWalk::open(
                    &cur_dir.join("wal.log"),
                    base,
                    snap.commit,
                    cur_name,
                    None,
                ));
            }
        }

        let Some(hist) = &self.history else {
            return Ok(None);
        };
        let (no, entry, upper) = {
            let h = hist.lock();
            let Some((&no, entry)) = h
                .gens
                .iter()
                .rev()
                .find(|(_, g)| seq >= g.base.seq && seq <= g.end)
            else {
                return Ok(None);
            };
            if seq == entry.base.seq {
                return Ok(None);
            }
            // `commit_next_bnode` consults the live generation and newer generations
            // first, so this log answers only for commits below all of their bases.
            let mut upper = entry.end;
            for g in h.gens.range(no + 1..).map(|(_, g)| g) {
                upper = upper.min(g.base.seq.saturating_sub(1));
            }
            if let Some(base) = cur_base {
                upper = upper.min(base.saturating_sub(1));
            }
            (no, entry.clone(), upper)
        };
        if seq > upper {
            return Ok(None);
        }
        Ok(NextBnodeWalk::open(
            &entry.dir.join("wal.log"),
            entry.base.seq,
            upper,
            cur_name,
            Some((no, entry.dir, entry.base.seq)),
        ))
    }

    /// Whether `walk` may still answer for `seq` as `commit_next_bnode` would: the live
    /// generation is the one it was opened under, and a sealed generation's log it reads
    /// is still retained.
    fn next_bnode_walk_valid(&self, walk: &NextBnodeWalk, seq: u64) -> bool {
        if seq <= walk.walk.seq() || seq > walk.upper {
            return false;
        }
        if self.current.load().generation.name != walk.live_generation {
            return false;
        }
        match &walk.sealed {
            None => true,
            Some((no, dir, base)) => self.history.as_ref().is_some_and(|hist| {
                hist.lock()
                    .gens
                    .get(no)
                    .is_some_and(|g| g.dir == *dir && g.base.seq == *base)
            }),
        }
    }

    /// Validate a `BulkCopy` envelope against this replica's live engine state (lineage,
    /// commit sequence, stream position, and `recordHash` chain) before initiating a capture.
    pub fn validate_bulk_copy_envelope(&self, env: &ReplicationEnvelope) -> Result<()> {
        env.verify()?;
        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "validate_bulk_copy_envelope requires a dataset with role 'replica'".into(),
            ));
        }
        let EnvelopeVariant::BulkCopy { commit, .. } = &env.variant else {
            return Err(Error::Invalid("expected BulkCopy envelope".into()));
        };
        check_main_branch(env)?;
        let head = self.head_commit();
        let expected_origin = self.origin_dataset_id(commit.seq);
        if env.dataset_id != expected_origin {
            return Err(Error::Diverged(format!(
                "BulkCopy envelope dataset {} does not match expected origin {expected_origin} for commit {}",
                env.dataset_id, commit.seq
            )));
        }
        if commit.seq <= head.seq {
            let rep = self.replication.lock();
            if let Some(stored) = rep.file.hash_at(env.stream_pos)? {
                if stored != env.record_hash {
                    return Err(Error::Diverged(format!(
                        "duplicate BulkCopy commit {} recordHash mismatch",
                        commit.seq
                    )));
                }
                return Ok(());
            }
            return Err(Error::Conflict(format!(
                "duplicate BulkCopy commit {} lacks retained recordHash evidence; verified reset required",
                commit.seq
            )));
        }
        if commit.seq != head.seq + 1 {
            return Err(Error::Conflict(format!(
                "BulkCopy gap: expected commit {}, got {}",
                head.seq + 1,
                commit.seq
            )));
        }
        let rep = self.replication.lock();
        check_next_stream_pos(rep.file.applied_stream_pos, env.stream_pos, commit.seq)?;
        let expected_parent = match rep.file.last_hash_bytes()? {
            Some(h) => h,
            None if head.seq == 0 => [0u8; 32],
            None => {
                return Err(Error::Conflict(format!(
                    "replica at commit {} lacks a recordHash anchor; verified capture reset required",
                    head.seq
                )));
            }
        };
        if env.parent_record_hash != expected_parent {
            return Err(Error::Diverged(format!(
                "BulkCopy parentRecordHash mismatch at commit {}: expected {}, got {}",
                commit.seq,
                hex_encode(&expected_parent),
                hex_encode(&env.parent_record_hash)
            )));
        }
        Ok(())
    }

    /// Apply replicated commits that follow the head, in order, with one batched WAL fsync
    /// (spec F10 §2.10, §4.2).
    ///
    /// Fails with [`Error::Conflict`] on a sequence gap or non-replica role, and with
    /// [`Error::Diverged`] on a net-change violation (`A` present or `D` absent), count
    /// mismatch, quad-count mismatch, or digest mismatch.
    pub fn apply_replicated(&self, commits: &[ReplicatedCommit]) -> Result<u64> {
        if commits.is_empty() {
            return Ok(self.head_commit().seq);
        }
        let head_seq = self.head_commit().seq;
        let (mut stream_pos, mut prev_hash) = {
            let rep = self.replication.lock();
            (
                rep.file.applied_stream_pos,
                rep.file.last_hash_bytes()?.unwrap_or([0u8; 32]),
            )
        };
        let mut envelopes = Vec::with_capacity(commits.len());
        for rc in commits {
            let origin_id = self.origin_dataset_id(rc.commit.seq);
            let pos = if rc.commit.seq > head_seq {
                // Settings records take positions of their own, so a new commit follows the
                // durable cursor and its position is not its commit sequence.
                stream_pos = stream_pos.checked_add(1).ok_or_else(|| {
                    Error::Conflict("replication stream position is exhausted".into())
                })?;
                stream_pos
            } else if stream_pos == head_seq {
                rc.commit.seq
            } else {
                return Err(Error::Conflict(format!(
                    "retried commit {} has no known streamPos on a stream with settings records; apply its original envelope",
                    rc.commit.seq
                )));
            };
            let env = ReplicationEnvelope::data_commit(origin_id, pos, prev_hash, rc.clone());
            prev_hash = env.record_hash;
            envelopes.push(env);
        }
        self.apply_replicated_envelopes(&envelopes)
    }

    /// Apply versioned F10 [`ReplicationEnvelope`]s, verifying format version, unconditional
    /// `recordHash` chain continuity, idempotent duplicate hash equivalence, net-change
    /// invariants, counts, and optional F06 digests, with one batched WAL fsync.
    pub fn apply_replicated_envelopes(&self, envelopes: &[ReplicationEnvelope]) -> Result<u64> {
        if envelopes.is_empty() {
            return Ok(self.head_commit().seq);
        }
        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "apply_replicated requires a dataset with role 'replica'".into(),
            ));
        }

        let family = Arc::new(self.shared_family(&Default::default())?);
        let mut w = self.wait_writer_mutex()?;
        self.check_branch_writable()?;
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;

        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "apply_replicated requires a dataset with role 'replica'".into(),
            ));
        }

        let dataset_id = self.dataset_id();
        let lineage = self.lineage.read().clone();
        let base_snap = self.current.load_full();
        let gen_ = base_snap.generation.clone();
        let local_gen_no = commit::generation_number(&gen_.name);
        let mut working_delta = base_snap.delta.clone();
        let mut working_head = w.head;
        let mut working_next_bnode = w.next_bnode;
        let mut working_quads = working_head.quads;

        // Read current replica cursor fields without clobbering concurrent `followers` later.
        let (mut working_stream_pos, mut working_last_hash, mut working_hashes) = {
            let rep = self.replication.lock();
            (
                rep.file.applied_stream_pos,
                rep.file.last_hash_bytes()?,
                rep.file.record_hashes.clone(),
            )
        };

        let lookup_working_hash = |pos: u64,
                                   cur_pos: u64,
                                   cur_hash: Option<[u8; 32]>,
                                   map: &BTreeMap<u64, String>|
         -> Result<Option<[u8; 32]>> {
            if let Some(h) = map.get(&pos) {
                return Ok(Some(hex_decode_32(h)?));
            }
            if pos == cur_pos && cur_hash.is_some() {
                return Ok(cur_hash);
            }
            Ok(None)
        };

        let digests_on = self.annotations.lock().digests();
        let mut parent_digest = if digests_on {
            self.annotations
                .lock()
                .get(working_head.seq)
                .and_then(|a| a.digest)
        } else {
            None
        };

        // Check free-disk reserve before staging writes (no quota refusal on replicas, §4.2).
        if let (Some(root), Some(reserve)) = (&self.root, self.opts.min_free_disk_bytes) {
            crate::disk::check_reserve(root, reserve, 0, false)?;
        }

        struct PreparedCommit {
            info: CommitInfo,
            stream_pos: u64,
            record_hash: [u8; 32],
            next_bnode: u64,
            snapshot: Arc<Snapshot>,
            ops: Vec<(u8, [Id; 4])>,
            wal_bytes: Vec<u8>,
            annotation: Annotation,
        }

        let mut prepared: Vec<PreparedCommit> = Vec::with_capacity(envelopes.len());
        let mut settings_updates: Vec<(u64, [u8; 32])> = Vec::new();
        let mut unattached_settings: Vec<(u64, [u8; 32])> = Vec::new();
        let mut pending_settings: Vec<PendingSettingsEntry> = Vec::new();
        let mut total_wal_bytes: usize = 0;

        for env in envelopes {
            env.verify()?;
            check_main_branch(env)?;
            if env.format != REPLICATION_RECORD_FORMAT {
                return Err(Error::Unsupported(format!(
                    "replication-record format {} is not supported",
                    env.format
                )));
            }

            match &env.variant {
                EnvelopeVariant::BulkCopy { commit, .. } => {
                    return Err(Error::Conflict(format!(
                        "bulk copy required at commit {}",
                        commit.seq
                    )));
                }
                EnvelopeVariant::SettingsUpdate { .. } => {
                    if env.dataset_id != dataset_id {
                        return Err(Error::Diverged(format!(
                            "settings-update envelope dataset {} does not match replica dataset {dataset_id}",
                            env.dataset_id
                        )));
                    }
                    // Duplicate check for SettingsUpdate.
                    if env.stream_pos <= working_stream_pos && working_stream_pos > 0 {
                        match lookup_working_hash(
                            env.stream_pos,
                            working_stream_pos,
                            working_last_hash,
                            &working_hashes,
                        )? {
                            Some(stored_hash) if stored_hash == env.record_hash => continue,
                            Some(stored_hash) => {
                                return Err(Error::Diverged(format!(
                                    "duplicate settings-update at streamPos {} recordHash mismatch: expected {}, got {}",
                                    env.stream_pos,
                                    hex_encode(&stored_hash),
                                    hex_encode(&env.record_hash)
                                )));
                            }
                            None => {
                                return Err(Error::Conflict(format!(
                                    "duplicate settings-update at streamPos {} lacks retained recordHash evidence; verified reset required",
                                    env.stream_pos
                                )));
                            }
                        }
                    }
                    if env.stream_pos != working_stream_pos + 1 {
                        return Err(Error::Conflict(format!(
                            "settings-update streamPos gap: expected {}, got {}",
                            working_stream_pos + 1,
                            env.stream_pos
                        )));
                    }
                    let expected_parent = match working_last_hash {
                        Some(h) => h,
                        None if working_head.seq == 0 && working_stream_pos == 0 => [0u8; 32],
                        None => {
                            return Err(Error::Conflict(
                                "replica lacks recordHash anchor before settings-update; verified capture reset required".into(),
                            ));
                        }
                    };
                    if env.parent_record_hash != expected_parent {
                        return Err(Error::Diverged(format!(
                            "settings-update recordHash chain break at streamPos {}: expected parent {}, got {}",
                            env.stream_pos,
                            hex_encode(&expected_parent),
                            hex_encode(&env.parent_record_hash)
                        )));
                    }
                    working_stream_pos = env.stream_pos;
                    working_last_hash = Some(env.record_hash);
                    working_hashes.insert(env.stream_pos, hex_encode(&env.record_hash));
                    settings_updates.push((env.stream_pos, env.record_hash));
                    unattached_settings.push((env.stream_pos, env.record_hash));
                    continue;
                }
                EnvelopeVariant::DataCommit(rc) => {
                    // Verify dataset_id matches the originating lineage for rc.commit.seq.
                    let expected_origin = lineage
                        .iter()
                        .find(|e| rc.commit.seq <= e.end)
                        .map_or(dataset_id, |e| e.id);
                    if env.dataset_id != expected_origin {
                        return Err(Error::Diverged(format!(
                            "envelope dataset {} does not match expected origin {expected_origin} for commit {}",
                            env.dataset_id, rc.commit.seq
                        )));
                    }

                    // Strict idempotent duplicate check (spec F10 §4.2, §13.2):
                    // never skip without retained hash evidence.
                    if rc.commit.seq <= working_head.seq {
                        match lookup_working_hash(
                            env.stream_pos,
                            working_stream_pos,
                            working_last_hash,
                            &working_hashes,
                        )? {
                            Some(stored_hash) if stored_hash == env.record_hash => continue,
                            Some(stored_hash) => {
                                return Err(Error::Diverged(format!(
                                    "duplicate commit {} (streamPos {}) recordHash mismatch: expected {}, got {}",
                                    rc.commit.seq,
                                    env.stream_pos,
                                    hex_encode(&stored_hash),
                                    hex_encode(&env.record_hash)
                                )));
                            }
                            None => {
                                return Err(Error::Conflict(format!(
                                    "duplicate commit {} (streamPos {}) lacks retained recordHash evidence; verified reset required",
                                    rc.commit.seq, env.stream_pos
                                )));
                            }
                        }
                    }

                    // Gap check on commit seq and stream_pos.
                    if rc.commit.seq != working_head.seq + 1 {
                        return Err(Error::Conflict(format!(
                            "replicated commit gap: expected commit {}, got {}",
                            working_head.seq + 1,
                            rc.commit.seq
                        )));
                    }
                    check_next_stream_pos(working_stream_pos, env.stream_pos, rc.commit.seq)?;

                    // Strict recordHash chain verification (no zero-parent bypass!).
                    let expected_parent = match working_last_hash {
                        Some(h) => h,
                        None if working_head.seq == 0 => [0u8; 32],
                        None => {
                            return Err(Error::Conflict(format!(
                                "replica at commit {} lacks a recordHash anchor; verified capture reset required",
                                working_head.seq
                            )));
                        }
                    };
                    if env.parent_record_hash != expected_parent {
                        return Err(Error::Diverged(format!(
                            "recordHash chain break at commit {} (streamPos {}): expected parent {}, got {}",
                            rc.commit.seq,
                            env.stream_pos,
                            hex_encode(&expected_parent),
                            hex_encode(&env.parent_record_hash)
                        )));
                    }

                    // Apply net changes strictly against current state (§4.2 steps 3-5).
                    let mut commit_ops: Vec<(u8, [Id; 4])> = Vec::with_capacity(rc.changes.len());
                    let mut actual_ins: u64 = 0;
                    let mut actual_del: u64 = 0;
                    let mut deleted_nquads = Vec::new();
                    let mut inserted_nquads = Vec::new();
                    let mut touches_default_graph = false;

                    for (op, q) in &rc.changes {
                        if matches!(q.graph_name, GraphName::DefaultGraph) {
                            touches_default_graph = true;
                        }
                        match op {
                            DiffOp::Remove => {
                                let Some(ids) = lookup_replicated_quad(&gen_, q)? else {
                                    return Err(Error::Diverged(format!(
                                        "commit {}: D row references quad absent from replica vocabulary: {q}",
                                        rc.commit.seq
                                    )));
                                };
                                let (present, in_base) =
                                    quad_present_in(&base_snap, &working_delta, &ids)?;
                                if !present {
                                    return Err(Error::Diverged(format!(
                                        "commit {}: D row quad is not present in replica: {q}",
                                        rc.commit.seq
                                    )));
                                }
                                apply(&gen_, &mut working_delta, &ids, false, in_base);
                                commit_ops.push((WAL_DELETE, ids));
                                actual_del += 1;
                                if digests_on {
                                    deleted_nquads.push(quad_to_nquads_line(q));
                                }
                            }
                            DiffOp::Add => {
                                let ids = intern_replicated_quad(&gen_, q)?;
                                let (present, in_base) =
                                    quad_present_in(&base_snap, &working_delta, &ids)?;
                                if present {
                                    return Err(Error::Diverged(format!(
                                        "commit {}: A row quad is already present in replica: {q}",
                                        rc.commit.seq
                                    )));
                                }
                                apply(&gen_, &mut working_delta, &ids, true, in_base);
                                commit_ops.push((WAL_INSERT, ids));
                                actual_ins += 1;
                                if digests_on {
                                    inserted_nquads.push(quad_to_nquads_line(q));
                                }
                            }
                        }
                    }

                    // Count verification (§4.2 step 4).
                    if rc.commit.exact
                        && (actual_ins != rc.commit.inserted || actual_del != rc.commit.deleted)
                    {
                        return Err(Error::Diverged(format!(
                            "commit {}: exact count mismatch (expected +{} -{}, applied +{actual_ins} -{actual_del})",
                            rc.commit.seq, rc.commit.inserted, rc.commit.deleted
                        )));
                    }
                    let new_quads = working_quads
                        .checked_add(actual_ins)
                        .and_then(|v| v.checked_sub(actual_del))
                        .ok_or_else(|| {
                            Error::Diverged(format!(
                                "commit {}: quad count underflow",
                                rc.commit.seq
                            ))
                        })?;
                    if new_quads != rc.commit.quads {
                        return Err(Error::Diverged(format!(
                            "commit {}: quad count mismatch (expected {}, got {new_quads})",
                            rc.commit.seq, rc.commit.quads
                        )));
                    }

                    working_next_bnode = working_next_bnode.max(rc.next_bnode);
                    let mut commit_info = rc.commit;
                    commit_info.generation = local_gen_no;
                    commit_info.default_graph = touches_default_graph || rc.commit.default_graph;

                    // Optional F06 chained digest verification (§4.2 step 7).
                    // Bulk commits on the primary omit F06 change digests (`rc.digest == None`);
                    // never synthesize a digest that the primary did not emit, so cascade
                    // replicas keep identical annotations and canonical `recordHash` values (P1-4).
                    let computed_digest = if digests_on && (!rc.commit.bulk || rc.digest.is_some())
                    {
                        let d = change_digest(
                            expected_origin,
                            &commit_info,
                            parent_digest.as_ref(),
                            deleted_nquads,
                            inserted_nquads,
                        );
                        if let Some(expected) = rc.digest
                            && expected != d
                        {
                            return Err(Error::Diverged(format!(
                                "commit {}: F06 change digest mismatch (expected {}, got {})",
                                rc.commit.seq,
                                hex_encode(&expected),
                                hex_encode(&d)
                            )));
                        }
                        parent_digest = Some(d);
                        Some(d)
                    } else {
                        parent_digest = rc.digest;
                        rc.digest
                    };

                    let annotation = Annotation {
                        message: rc.message.clone(),
                        digest: computed_digest,
                    };
                    let ann_flag = if !annotation.is_empty() {
                        commit::WAL_FLAG_ANNOTATED
                    } else {
                        0
                    };

                    let wal_bytes = wal::encode_txn(
                        &commit_ops,
                        ConfigurationBinding::LegacyUnbound,
                        working_next_bnode,
                        wal::Seal::of(&commit_info, ann_flag, 0),
                    )?;
                    total_wal_bytes = total_wal_bytes.saturating_add(wal_bytes.len());

                    let prev_snap_ref = prepared.last().map_or(&base_snap, |p| &p.snapshot);
                    let mut new_snap = SnapshotBuilder::after(prev_snap_ref, commit_info.seq)
                        .delta(working_delta.clone())
                        .build();
                    self.maintain_geo(&mut new_snap, prev_snap_ref, &commit_ops);

                    working_head = commit_info;
                    working_quads = new_quads;
                    working_stream_pos = env.stream_pos;
                    working_last_hash = Some(env.record_hash);
                    working_hashes.insert(env.stream_pos, hex_encode(&env.record_hash));
                    for (s_pos, s_hash) in unattached_settings.drain(..) {
                        pending_settings.push(PendingSettingsEntry {
                            stream_pos: s_pos,
                            record_hash: hex_encode(&s_hash),
                            required_seq: Some(commit_info.seq),
                        });
                    }

                    prepared.push(PreparedCommit {
                        info: commit_info,
                        stream_pos: env.stream_pos,
                        record_hash: env.record_hash,
                        next_bnode: working_next_bnode,
                        snapshot: Arc::new(new_snap),
                        ops: commit_ops,
                        wal_bytes,
                        annotation,
                    });
                }
            }
        }

        let publish_fence = self.lock_branch_publish_fence()?;
        if prepared.is_empty() {
            if !settings_updates.is_empty() {
                let mut rep = self.replication.lock();
                if let Some(root) = &self.root {
                    // Stage candidate replication metadata before persisting so a failure
                    // prior to atomic rename never advances in-memory cursor/evidence ahead
                    // of disk, while an ambiguous post-rename sync failure poisons the writer
                    // until reopen.
                    let mut candidate = rep.file.clone();
                    for &(pos, hash) in &settings_updates {
                        candidate.note_record_hash(pos, hash);
                    }
                    #[cfg(any(test, feature = "failpoints"))]
                    if take_adopt_crash_point("settings-before-rename") {
                        return Err(Error::Io(std::io::Error::other(
                            "injected failpoint: settings-before-rename",
                        )));
                    }
                    replace_replication_file(root, &candidate)?;
                    #[cfg(any(test, feature = "failpoints"))]
                    if take_adopt_crash_point("settings-after-rename") {
                        w.poisoned = true;
                        return Err(Error::Io(std::io::Error::other(
                            "injected failpoint: settings-after-rename",
                        )));
                    }
                    if let Err(e) = sync_dir(root) {
                        w.poisoned = true;
                        return Err(e);
                    }
                    rep.file = candidate;
                } else {
                    for &(pos, hash) in &settings_updates {
                        rep.file.note_record_hash(pos, hash);
                    }
                }
            }
            return Ok(w.head.seq);
        }

        // Trailing settings updates after the last data commit have no dependent data commit
        // (`required_seq: None`) and are not recovered until Step 6 finishes durably.
        for (s_pos, s_hash) in unattached_settings.drain(..) {
            pending_settings.push(PendingSettingsEntry {
                stream_pos: s_pos,
                record_hash: hex_encode(&s_hash),
                required_seq: None,
            });
        }

        // Batched crash-safe durability (P1-3):
        // 1) Persist `pending_batch` intent (seq, streamPos, recordHash, annotation,
        //    commitMeta, and ordered settings evidence) in `replication.json` BEFORE
        //    mutating annotations or WAL.
        // 2) Flush & sync delta vocabulary once for the batch.
        // 3) Append batch annotations BEFORE WAL (so `WAL_FLAG_ANNOTATED` records always
        //    have durable annotations; if we crash before WAL fsync, `Annotations::open`
        //    truncates any `seq > head.seq` cleanly).
        // 4) Write all WAL bytes in one contiguous buffer and fsync ONCE (the atomic commit
        //    point). Any I/O error at or after step 3 poisons `w.poisoned = true`.
        // 5) Note canonical hashes in memory, publish commits in order, and fsync `commits.bin`
        //    so canonical bulk/exact catalog metadata is durable BEFORE clearing `pending_batch`.
        // 6) Persist updated cursor & hashes and clear `pending_batch` in `replication.json`
        //    while preserving concurrent `followers` under `self.replication.lock()`.
        if let Some(root) = &self.root {
            let pending_entries: Vec<PendingBatchEntry> = prepared
                .iter()
                .map(|p| PendingBatchEntry {
                    seq: p.info.seq,
                    stream_pos: p.stream_pos,
                    record_hash: hex_encode(&p.record_hash),
                    message: p.annotation.message.as_deref().map(str::to_string),
                    digest: p.annotation.digest.as_ref().map(|d| hex_encode(d)),
                    commit_meta: Some(PendingCommitMeta::from(&p.info)),
                })
                .collect();

            // 1. Write durable pending_batch intent before touching annotations or WAL.
            let batch_base_seq = w.head.seq;
            #[cfg(any(test, feature = "failpoints"))]
            let batch_end_seq = working_head.seq;
            {
                let mut rep = self.replication.lock();
                let mut candidate = rep.file.clone();
                candidate.pending_batch = Some(PendingBatch {
                    base_seq: batch_base_seq,
                    entries: pending_entries,
                    settings_entries: pending_settings,
                });
                candidate.format = required_replication_format(&candidate);
                write_replication_file(root, &candidate)?;
                sync_dir(root)?;
                rep.file = candidate;
            }
            #[cfg(any(test, feature = "failpoints"))]
            run_replication_apply_hook("after-pending-batch", batch_base_seq, batch_end_seq);

            // 2. Flush & sync delta vocabulary once for the batch.
            let vocab_len = gen_.dvocab.len();
            if gen_.dvocab.needs_sync_to(vocab_len) {
                gen_.dvocab.flush_to(vocab_len).inspect_err(|_| {
                    w.poisoned = true;
                })?;
            }

            // 3. Persist annotations for the batch BEFORE WAL fsync.
            {
                let mut anns = self.annotations.lock();
                for p in &prepared {
                    if !p.annotation.is_empty() {
                        anns.append(p.info.seq, p.annotation.clone(), dataset_id, || 0)
                            .inspect_err(|_| {
                                w.poisoned = true;
                            })?;
                    }
                }
            }

            // 4. Write all WAL bytes in one contiguous buffer and fsync ONCE.
            let mut combined_wal = Vec::with_capacity(total_wal_bytes);
            let mut log_ends = Vec::with_capacity(prepared.len());
            let mut cursor = w.wal_len;
            for p in &prepared {
                combined_wal.extend_from_slice(&p.wal_bytes);
                cursor += p.wal_bytes.len() as u64;
                log_ends.push(cursor);
            }
            if let Some(wal_file) = w.wal.as_ref() {
                let res = {
                    let mut io = w.tail.lock();
                    let r = wal::write_commit(wal_file, w.wal_len, &mut io.alloc, &combined_wal, 0)
                        .and_then(|()| wal_file.sync_data());
                    if r.is_ok() {
                        io.end = cursor;
                    }
                    r
                };
                if let Err(e) = res {
                    w.poisoned = true;
                    return Err(Error::Io(e));
                }
                w.wal_len = cursor;
            }
            #[cfg(any(test, feature = "failpoints"))]
            run_replication_apply_hook("after-wal-sync", batch_base_seq, batch_end_seq);

            // 5. Record canonical hashes in memory in stream order, publish each commit in
            //    order, and fsync `commits.bin` BEFORE clearing `pending_batch` on disk (P1-4).
            {
                let mut rep = self.replication.lock();
                let mut ordered_hashes: Vec<(u64, [u8; 32])> =
                    Vec::with_capacity(settings_updates.len() + prepared.len());
                ordered_hashes.extend_from_slice(&settings_updates);
                for p in &prepared {
                    ordered_hashes.push((p.stream_pos, p.record_hash));
                }
                ordered_hashes.sort_unstable_by_key(|(pos, _)| *pos);
                for (pos, hash) in ordered_hashes {
                    rep.file.note_record_hash(pos, hash);
                }
            }
            w.head = working_head;
            w.next_bnode = working_next_bnode;
            for (p, end) in prepared.into_iter().zip(log_ends) {
                let change =
                    self.change_of_log(&p.info, None, p.annotation.message.clone(), &gen_, &p.ops);
                self.publish_committed(Publication::Commit(Committed {
                    info: p.info,
                    snapshot: p.snapshot,
                    configuration: ConfigurationBinding::LegacyUnbound,
                    log_end: Some(end),
                    changes: Some(&p.ops),
                    change,
                    validated: false,
                    release_fences: PublishFences::default(),
                }));
            }
            if let Err(e) = self.catalog.lock().sync() {
                w.poisoned = true;
                return Err(e);
            }

            // 6. Commit cursor & clear pending_batch atomically without clobbering `followers`.
            {
                let mut rep = self.replication.lock();
                rep.file.pending_batch = None;
                rep.file.format = required_replication_format(&rep.file);
                let write_res =
                    write_replication_file(root, &rep.file).and_then(|()| sync_dir(root));
                if let Err(e) = write_res {
                    w.poisoned = true;
                    return Err(e);
                }
            }
        } else {
            // In-memory replica support (primarily for unit tests).
            {
                let mut anns = self.annotations.lock();
                for p in &prepared {
                    if !p.annotation.is_empty() {
                        let _ = anns.append(p.info.seq, p.annotation.clone(), dataset_id, || 0);
                    }
                }
            }
            {
                let mut rep = self.replication.lock();
                let mut ordered_hashes: Vec<(u64, [u8; 32])> =
                    Vec::with_capacity(settings_updates.len() + prepared.len());
                ordered_hashes.extend_from_slice(&settings_updates);
                for p in &prepared {
                    ordered_hashes.push((p.stream_pos, p.record_hash));
                    rep.mem_commit_bnodes.insert(p.info.seq, p.next_bnode);
                }
                ordered_hashes.sort_unstable_by_key(|(pos, _)| *pos);
                for (pos, hash) in ordered_hashes {
                    rep.file.note_record_hash(pos, hash);
                }
            }
            w.head = working_head;
            w.next_bnode = working_next_bnode;
            for p in prepared {
                let change =
                    self.change_of_log(&p.info, None, p.annotation.message.clone(), &gen_, &p.ops);
                self.publish_committed(Publication::Commit(Committed {
                    info: p.info,
                    snapshot: p.snapshot,
                    configuration: ConfigurationBinding::LegacyUnbound,
                    log_end: None,
                    changes: Some(&p.ops),
                    change,
                    validated: false,
                    release_fences: PublishFences::default(),
                }));
            }
        }
        let _publish_tail = self.branching.publish_tails.enter();
        drop(publish_fence);

        // Update history's current generation end.
        if let Some(hist) = &self.history {
            let mut h = hist.lock();
            if let Some(entry) = h.gens.get_mut(&local_gen_no) {
                entry.end = working_head.seq;
            }
        }
        Ok(working_head.seq)
    }

    /// Online adoption of a verified copied generation whose head is at or after this
    /// replica's head (bulk commit or `410 history-gone` gap catch-up; spec F10 §4.3).
    ///
    /// Never moves `Sparkles-Commit` backwards and never disrupts concurrent readers.
    pub fn adopt_generation(&self, staged: &Path) -> Result<CommitInfo> {
        self.adopt_generation_with_cut(staged, None, None)
    }

    /// Online adoption of a staged generation with optional cut `(stream_pos, record_hash)`
    /// to record atomically in `replication.json`.
    pub fn adopt_generation_with_cut(
        &self,
        staged: &Path,
        cut_stream_pos: Option<u64>,
        cut_record_hash: Option<[u8; 32]>,
    ) -> Result<CommitInfo> {
        self.check_branch_writable()?;
        let Some(root) = &self.root else {
            return Err(Error::unsupported(
                "adopt_generation requires a persistent replica store",
            ));
        };
        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "adopt_generation requires a dataset with role 'replica'".into(),
            ));
        }

        // Pre-validate staged directory outside the writer lock (format, features, check).
        commit::check_dataset_compatibility(staged)?;
        let (staged_current, staged_meta, _) = crate::replication::staged_index(staged)?;
        crate::formats::check_dataset_dir(staged)?;
        let staged_id = commit::read_dataset_file(staged)?
            .ok_or_else(|| Error::Corrupt("staged copy missing dataset.json".into()))?;
        let local_id = self.dataset_id();
        if staged_id != local_id {
            return Err(Error::Diverged(format!(
                "staged copy belongs to dataset {staged_id}, expected {local_id}"
            )));
        }
        let check_report =
            crate::check::check(staged, &crate::check::CheckOptions { quick: true })?;
        if check_report.status == crate::check::Status::Error {
            let errs: Vec<String> = check_report
                .checks
                .iter()
                .flat_map(|c| c.issues.iter())
                .filter(|i| i.status == crate::check::Status::Error)
                .map(|i| i.message.clone())
                .collect();
            return Err(Error::Corrupt(format!(
                "staged generation failed integrity check: {}",
                errs.join("; ")
            )));
        }

        let staged_gen_dir = staged.join(&staged_current);
        let staged_catalog = commit::read_catalog(&staged.join("commits.bin"))?
            .ok_or_else(|| Error::Corrupt("staged copy missing valid commits.bin".into()))?;
        if staged_catalog.0 != local_id {
            return Err(Error::Diverged(format!(
                "staged commits.bin belongs to {}, expected {local_id}",
                staged_catalog.0
            )));
        }
        let staged_head = *staged_catalog
            .1
            .last()
            .ok_or_else(|| Error::Corrupt("staged commits.bin is empty".into()))?;
        let staged_gen_commit = commit::read_gen_commit_full(&staged_gen_dir)?
            .ok_or_else(|| Error::Corrupt("staged generation missing commit.json".into()))?;
        let staged_annotations = crate::annotations::read(staged)?;
        let staged_sources = super::source_manifests::Current::open(staged, staged_head.seq)?;

        // Take writer lock for the atomic install and CURRENT switch.
        let family = Arc::new(self.shared_family(&Default::default())?);
        let mut w = self.wait_writer_mutex()?;
        self.check_branch_writable()?;
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;

        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "adopt_generation requires a dataset with role 'replica'".into(),
            ));
        }

        let old_head = w.head;
        if staged_head.seq < old_head.seq {
            return Err(Error::Conflict(format!(
                "refusing to adopt generation at commit {} behind current head {}",
                staged_head.seq, old_head.seq
            )));
        }
        // Always install the verified staged generation even when `staged_head.seq == old_head.seq`,
        // so a same-head capture never certifies divergent local quads without replacing them (P1-3).
        let is_same_head = staged_head.seq == old_head.seq;

        let staged_catalog_map: BTreeMap<u64, CommitInfo> =
            staged_catalog.1.iter().map(|c| (c.seq, *c)).collect();

        // Sync current catalog before switching away from the old generation's WAL.
        self.catalog.lock().sync()?;
        self.sync_change_log()?;

        w.settle_compaction_cleanup(root)?;
        // Pick the next unused local generation number (`gen-NNNN`).
        // The off-lock cleanup still owns its reserved name after retirement.
        let mut max_gen = commit::generation_number(&self.current.load().generation.name)
            .max(self.compaction.reserved.load(Ordering::Relaxed));
        if let Some(hist) = &self.history
            && let Some(&highest) = hist.lock().gens.keys().next_back()
        {
            max_gen = max_gen.max(highest);
        }
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let n = commit::generation_number(&entry.file_name().to_string_lossy());
            max_gen = max_gen.max(n);
        }
        let local_gen_no = max_gen + 1;
        let local_gen_name = commit::generation_name(local_gen_no);
        let local_gen_dir = root.join(&local_gen_name);

        // Hold this branch's publish fence across directory installation and `CURRENT`
        // switching so forced deletion/retirement linearizes atomically with the switch
        // (and drop it before `self.history.lock()` and `collect_history` below).
        let publish_fence = self.lock_branch_publish_fence()?;

        // Freshness is stable under the writer lock. Only now may the incoming
        // generation raise the live family's irreversible reader barrier.
        self.require_generation_reader(
            staged_meta.required_reader(staged_gen_dir.join("stats.bin").try_exists()?),
        )?;

        // Move staged generation directory into `<root>/gen-NNNN` and remap `commit.json`
        // to the local generation name (spec F10 §4.1, §4.3).
        move_dir_into(&staged_gen_dir, &local_gen_dir)?;
        let mut remapped_base = staged_catalog_map
            .get(&staged_gen_commit.commit.seq)
            .copied()
            .unwrap_or(staged_gen_commit.commit);
        remapped_base.generation = local_gen_no;
        let commit_json_bytes =
            commit::gen_commit_bytes(local_id, &staged_gen_commit.origin, &remapped_base);
        write_atomic(&local_gen_dir.join("commit.json"), &commit_json_bytes)?;

        // Open the moved generation and replay its WAL (if any commits sit atop its base),
        // preserving staged catalog metadata (flags, bulk, exact, default_graph) rather
        // than synthesizing defaults.
        let gen_ = Arc::new(Generation::open(&local_gen_dir, &local_gen_name, true)?);
        let wal_path = local_gen_dir.join("wal.log");
        let (delta, wal_file, wal_len, wal_index, replayed_next_bnode, replayed_commits) =
            if wal_path.exists() {
                let mut replay_delta = Delta::default();
                let mut replayed_next = gen_.meta.next_bnode;
                let mut replayed = Vec::new();
                let mut idx = wal::WalIndex::new(remapped_base.seq);
                let mut good_end = wal::HEADER_BYTES;
                let bytes = std::fs::read(&wal_path)?;
                if bytes.len() as u64 >= wal::HEADER_BYTES {
                    if bytes[..8] == wal::MAGIC {
                        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
                        crate::formats::WAL.check("staged wal.log", version, None)?;
                    }
                    let mut pos = wal::HEADER_BYTES as usize;
                    let mut txn_start = pos;
                    let mut txn_ops: Vec<(u8, [Id; 4])> = Vec::new();
                    let mut txn_quads = remapped_base.quads;
                    while pos + WAL_REC <= bytes.len() {
                        let rec: &[u8; WAL_REC] = bytes[pos..pos + WAL_REC].try_into().unwrap();
                        let rec_start = pos;
                        pos += WAL_REC;
                        match rec[0] {
                            WAL_INSERT => {
                                let q = wal_decode_quad(rec);
                                txn_ops.push((WAL_INSERT, q));
                            }
                            WAL_DELETE => {
                                let q = wal_decode_quad(rec);
                                txn_ops.push((WAL_DELETE, q));
                            }
                            WAL_COMMIT => {
                                let data_slice = &bytes[txn_start..rec_start];
                                let Some(Ok((seq, timestamp_ms, kind, flags))) =
                                    commit::open_wal_commit(rec, data_slice)
                                else {
                                    break;
                                };
                                let next_bnode = u64::from_le_bytes(rec[1..9].try_into().unwrap());
                                let mut ins = 0u64;
                                let mut del = 0u64;
                                for &(op, q) in &txn_ops {
                                    let in_base = gen_.perms[Perm::Spo.index()]
                                        .contains(&self.cache, &Perm::Spo.to_key(&q))?;
                                    if op == WAL_INSERT {
                                        apply(&gen_, &mut replay_delta, &q, true, in_base);
                                        ins += 1;
                                    } else {
                                        apply(&gen_, &mut replay_delta, &q, false, in_base);
                                        del += 1;
                                    }
                                }
                                txn_quads = txn_quads.saturating_add(ins).saturating_sub(del);
                                replayed_next = replayed_next.max(next_bnode);
                                let info = if let Some(&cat_info) = staged_catalog_map.get(&seq) {
                                    let mut preserved = cat_info;
                                    preserved.generation = local_gen_no;
                                    preserved
                                } else {
                                    CommitInfo {
                                        seq,
                                        timestamp_ms,
                                        kind,
                                        inserted: ins,
                                        deleted: del,
                                        quads: txn_quads,
                                        generation: local_gen_no,
                                        bulk: false,
                                        exact: true,
                                        reconstructed: false,
                                        default_graph: true,
                                        unvalidated: flags & commit::WAL_FLAG_UNVALIDATED != 0,
                                    }
                                };
                                good_end = pos as u64;
                                idx.note(wal::WalPoint {
                                    seq: info.seq,
                                    offset: good_end,
                                });
                                replayed.push(info);
                                txn_ops.clear();
                                txn_start = pos;
                            }
                            WAL_CONFIGURATION | WAL_CONTROL => {}
                            _ => break,
                        }
                    }
                }
                let f = OpenOptions::new().read(true).write(true).open(&wal_path)?;
                f.set_len(good_end)?;
                f.sync_data()?;
                (replay_delta, f, good_end, idx, replayed_next, replayed)
            } else {
                let f = wal::open_for_append(&wal_path, wal::PLAIN_VERSION)?;
                (
                    Delta::default(),
                    f,
                    wal::HEADER_BYTES,
                    wal::WalIndex::new(remapped_base.seq),
                    gen_.meta.next_bnode,
                    Vec::new(),
                )
            };

        let mut adopted_head = replayed_commits.last().copied().unwrap_or(remapped_base);
        if let Some(&cat_head) = staged_catalog_map.get(&adopted_head.seq) {
            adopted_head = cat_head;
            adopted_head.generation = local_gen_no;
        }
        if adopted_head.seq != staged_head.seq {
            let _ = std::fs::remove_dir_all(&local_gen_dir);
            return Err(Error::Corrupt(format!(
                "staged generation replayed to commit {}, but commits.bin reports {}",
                adopted_head.seq, staged_head.seq
            )));
        }

        // Fsync every file and subdirectory in the adopted generation tree and read WAL
        // metadata BEFORE touching live catalog, annotations, or `replication.json` (P1-2).
        if let Err(e) = sync_tree_files(&local_gen_dir) {
            let _ = std::fs::remove_dir_all(&local_gen_dir);
            return Err(e);
        }
        let wal_size = match wal_file.metadata() {
            Ok(m) => m.len(),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&local_gen_dir);
                return Err(e.into());
            }
        };

        // For same-head adoption, persist durable pre-switch rollback backups of `commits.bin`
        // and `annotations.bin` BEFORE writing `pending_adoption` or touching live metadata,
        // so any crash before `CURRENT` switches recovers the old catalog and annotations
        // cleanly on reopen (P1-1).
        let (rollback_commits_file, rollback_annotations_file) = if is_same_head {
            let commits_path = root.join("commits.bin");
            let rb_commits = match std::fs::read(&commits_path) {
                Ok(bytes) => {
                    if let Err(e) = write_atomic(&root.join(ADOPT_ROLLBACK_COMMITS_FILE), &bytes) {
                        let _ = std::fs::remove_dir_all(&local_gen_dir);
                        return Err(e);
                    }
                    Some(ADOPT_ROLLBACK_COMMITS_FILE.to_string())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&local_gen_dir);
                    return Err(e.into());
                }
            };
            let anns_path = root.join("annotations.bin");
            let rb_anns = match std::fs::read(&anns_path) {
                Ok(bytes) => {
                    if let Err(e) =
                        write_atomic(&root.join(ADOPT_ROLLBACK_ANNOTATIONS_FILE), &bytes)
                    {
                        cleanup_adopt_rollback_files(root, rb_commits.as_deref(), None);
                        let _ = std::fs::remove_dir_all(&local_gen_dir);
                        return Err(e);
                    }
                    Some(ADOPT_ROLLBACK_ANNOTATIONS_FILE.to_string())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let _ = std::fs::remove_file(root.join(ADOPT_ROLLBACK_ANNOTATIONS_FILE));
                    None
                }
                Err(e) => {
                    cleanup_adopt_rollback_files(root, rb_commits.as_deref(), None);
                    let _ = std::fs::remove_dir_all(&local_gen_dir);
                    return Err(e.into());
                }
            };
            if let Err(e) = sync_dir(root) {
                cleanup_adopt_rollback_files(root, rb_commits.as_deref(), rb_anns.as_deref());
                let _ = std::fs::remove_dir_all(&local_gen_dir);
                return Err(e);
            }
            (rb_commits, rb_anns)
        } else {
            (None, None)
        };

        // The change log's records up to this head belong to the history being replaced.
        // Drop them before the intent is durable, so that no crash can leave a log that a
        // change feed or a reconstruction would apply to the adopted states. An adoption
        // that fails after this loses recorded changes, never correctness.
        if is_same_head
            && let Some(log) = &self.changelog
            && let Err(e) = log.remove_all()
        {
            cleanup_adopt_rollback_files(
                root,
                rollback_commits_file.as_deref(),
                rollback_annotations_file.as_deref(),
            );
            let _ = std::fs::remove_dir_all(&local_gen_dir);
            return Err(e);
        }

        // Persist `pending_adoption` intent BEFORE touching live catalog/annotations or
        // switching `CURRENT` (P1-1, P1-2). Enter the same-head epoch guard atomically
        // with durable intent persistence so any subsequent fault (including `after-intent`)
        // fails closed until reopen (P3-1).
        let cut_pos = cut_stream_pos.unwrap_or(adopted_head.seq);
        let mut same_head_guard = {
            let mut rep = self.replication.lock();
            rep.file.pending_adoption = Some(PendingGenerationAdoption {
                target_generation: local_gen_name.clone(),
                head_seq: adopted_head.seq,
                cut_stream_pos: cut_pos,
                cut_record_hash: cut_record_hash.as_ref().map(|h| hex_encode(h)),
                same_head: is_same_head,
                rollback_commits: rollback_commits_file.clone(),
                rollback_annotations: rollback_annotations_file.clone(),
            });
            if let Err(e) = write_replication_file(root, &rep.file).and_then(|()| sync_dir(root)) {
                rep.file.pending_adoption = None;
                cleanup_adopt_rollback_files(
                    root,
                    rollback_commits_file.as_deref(),
                    rollback_annotations_file.as_deref(),
                );
                let _ = std::fs::remove_dir_all(&local_gen_dir);
                return Err(e);
            }
            is_same_head.then(|| SameHeadEpochGuard::enter_locked(&self.replication, &mut rep))
        };
        #[cfg(any(test, feature = "failpoints"))]
        if take_adopt_crash_point("after-intent") {
            w.poisoned = true;
            if same_head_guard.is_none() {
                self.poison_history_epoch();
            }
            return Err(Error::Invalid("injected crash after-intent".into()));
        }

        // Snapshot prior catalog/annotations for same-head rollback before mutating them.
        let prev_catalog_records = if is_same_head {
            Some(self.catalog.lock().snapshot_records())
        } else {
            None
        };
        let prev_annotations = if is_same_head {
            Some(self.annotations.lock().snapshot_map())
        } else {
            None
        };

        // Helper to cleanly roll back any pre-`CURRENT` mutations on failure, poisoning the
        // writer and keeping the cascade epoch fence closed if rollback itself fails so live
        // retries and cascade readers never see a dirty catalog or mixed state (P1-1, P1-2).
        let rollback_pre_switch =
            |w: &mut WriterState,
             cat_dirty: bool,
             ann_dirty: bool,
             prev_cat: Option<Vec<CommitInfo>>,
             prev_ann: Option<BTreeMap<u64, Annotation>>,
             same_head_guard: &mut Option<SameHeadEpochGuard<'_>>| {
                let mut clean = true;
                if cat_dirty {
                    let res = if let Some(recs) = prev_cat {
                        self.catalog.lock().replace_records(local_id, recs)
                    } else {
                        self.catalog.lock().truncate_to(old_head.seq)
                    };
                    if res.is_err() {
                        clean = false;
                    }
                }
                if ann_dirty {
                    let res = if let Some(map) = prev_ann {
                        self.annotations.lock().replace_from_map(local_id, map)
                    } else {
                        self.annotations
                            .lock()
                            .reopen_after_reidentify(local_id, old_head.seq)
                    };
                    if res.is_err() {
                        clean = false;
                    }
                }
                let _ = std::fs::remove_dir_all(&local_gen_dir);
                if clean {
                    let mut rep = self.replication.lock();
                    rep.file.pending_adoption = None;
                    if write_replication_file(root, &rep.file)
                        .and_then(|()| sync_dir(root))
                        .is_err()
                    {
                        clean = false;
                    } else if let Some(guard) = same_head_guard.as_mut() {
                        guard.finish_locked(&mut rep);
                    }
                }
                if clean {
                    cleanup_adopt_rollback_files(
                        root,
                        rollback_commits_file.as_deref(),
                        rollback_annotations_file.as_deref(),
                    );
                } else {
                    w.poisoned = true;
                    if same_head_guard.is_none() {
                        self.poison_history_epoch();
                    }
                }
            };

        // Update catalog records with local generation remapping (0 for commits never held
        // locally, `local_gen_no` for commits held by this generation; §4.1).
        let cat_res: Result<()> = if is_same_head {
            let remapped: Vec<CommitInfo> = staged_catalog
                .1
                .into_iter()
                .map(|mut rec| {
                    rec.generation = if rec.seq >= remapped_base.seq {
                        local_gen_no
                    } else {
                        0
                    };
                    rec
                })
                .collect();
            self.catalog.lock().replace_records(local_id, remapped)
        } else {
            let mut cat = self.catalog.lock();
            for mut rec in staged_catalog
                .1
                .into_iter()
                .filter(|c| c.seq > old_head.seq)
            {
                rec.generation = if rec.seq >= remapped_base.seq {
                    local_gen_no
                } else {
                    0
                };
                cat.append(rec);
            }
            cat.sync()
        };
        if let Err(e) = cat_res {
            rollback_pre_switch(
                &mut w,
                true,
                false,
                prev_catalog_records,
                prev_annotations,
                &mut same_head_guard,
            );
            return Err(e);
        }
        #[cfg(any(test, feature = "failpoints"))]
        if take_adopt_crash_point("after-catalog") {
            w.poisoned = true;
            if same_head_guard.is_none() {
                self.poison_history_epoch();
            }
            return Err(Error::Invalid("injected crash after-catalog".into()));
        }

        // Update annotations.
        let ann_res: Result<()> = if is_same_head {
            self.annotations
                .lock()
                .replace_from_map(local_id, staged_annotations)
        } else {
            let mut anns = self.annotations.lock();
            let mut r = Ok(());
            for (seq, ann) in staged_annotations {
                if seq > old_head.seq
                    && !ann.is_empty()
                    && let Err(e) = anns.append(seq, ann, local_id, || 0)
                {
                    r = Err(e);
                    break;
                }
            }
            r
        };
        if let Err(e) = ann_res {
            rollback_pre_switch(
                &mut w,
                true,
                true,
                prev_catalog_records,
                prev_annotations,
                &mut same_head_guard,
            );
            return Err(e);
        }
        #[cfg(any(test, feature = "failpoints"))]
        if take_adopt_crash_point("after-annotations") {
            w.poisoned = true;
            if same_head_guard.is_none() {
                self.poison_history_epoch();
            }
            return Err(Error::Invalid("injected crash after-annotations".into()));
        }

        // A generation switch adopts RDF and annotations, but the stream
        // carries no historical sidecars. If the staged checkpoint names
        // evidence absent here, make that uncertainty durable before the
        // new RDF can become visible. An interrupted switch may conservatively
        // retain the restriction, never silently remove it.
        let missing_sources = staged_sources.unknown
            || staged_sources
                .bindings
                .iter()
                .any(|(&seq, digest)| self.source_manifest_digest(seq).as_ref() != Some(digest));
        if missing_sources && !self.source_provenance_unknown() {
            let mut current = self.annotations.lock().current.clone();
            current.unknown = true;
            if let Err(e) = self.publish_source_checkpoint(current) {
                rollback_pre_switch(
                    &mut w,
                    true,
                    true,
                    prev_catalog_records,
                    prev_annotations,
                    &mut same_head_guard,
                );
                return Err(e);
            }
        }

        if let Err(f) = self.switch_generation(&mut w, root, &gen_) {
            if f.maybe_switched {
                w.poisoned = true;
                if same_head_guard.is_none() {
                    self.poison_history_epoch();
                }
            } else {
                rollback_pre_switch(
                    &mut w,
                    true,
                    true,
                    prev_catalog_records,
                    prev_annotations,
                    &mut same_head_guard,
                );
            }
            return Err(f.error);
        }
        #[cfg(any(test, feature = "failpoints"))]
        if take_adopt_crash_point("after-switch") {
            w.poisoned = true;
            if same_head_guard.is_none() {
                self.poison_history_epoch();
            }
            return Err(Error::Invalid("injected crash after-switch".into()));
        }

        self.adopt_generation_log(
            &mut w,
            &gen_,
            NextLog {
                wal: Arc::new(wal_file),
                tail: wal::Tail::new(wal_size, wal_len),
                len: wal_len,
                index: wal_index,
                vocab_preallocated: 0,
            },
        );

        w.head = adopted_head;
        w.next_bnode = w.next_bnode.max(replayed_next_bnode);
        w.tap = None;

        let old_snap = self.current.load_full();
        let old_gen_no = commit::generation_number(&old_snap.generation.name);

        // Finalize replication.json cut, record `min_history_generation` on same-head
        // replacement, and clear `pending_adoption` while `publish_fence` is still held,
        // then drop `publish_fence` BEFORE updating `self.history` and publishing
        // `self.current`. Defer any final-sidecar write/sync error until AFTER history
        // ownership and the live snapshot are updated coherently (since `CURRENT` has
        // already switched on disk), keeping `same_head_guard` closed on error.
        let final_sidecar_err: Option<Error> = {
            let mut rep = self.replication.lock();
            if is_same_head {
                rep.file.min_history_generation = Some(
                    rep.file
                        .min_history_generation
                        .unwrap_or(0)
                        .max(local_gen_no),
                );
                rep.file.prune_record_hashes_through(cut_pos);
            }
            if let Some(hash) = cut_record_hash {
                rep.file.note_record_hash(cut_pos, hash);
            } else if is_same_head || cut_pos > rep.file.applied_stream_pos {
                rep.file.applied_stream_pos = cut_pos;
                rep.file.last_record_hash = None;
            }
            rep.file.pending_adoption = None;
            #[cfg(any(test, feature = "failpoints"))]
            let injected_final_err = take_adopt_crash_point("final-sidecar")
                .then(|| Error::Invalid("injected failure at final-sidecar".into()));
            #[cfg(not(any(test, feature = "failpoints")))]
            let injected_final_err: Option<Error> = None;
            let write_res = match injected_final_err {
                Some(e) => Err(e),
                None => write_replication_file(root, &rep.file).and_then(|()| sync_dir(root)),
            };
            if let Err(e) = write_res {
                w.poisoned = true;
                rep.history_poisoned = true;
                rep.history_epoch = rep.history_epoch.wrapping_add(1);
                Some(e)
            } else {
                None
            }
        };
        if final_sidecar_err.is_none() {
            cleanup_adopt_rollback_files(
                root,
                rollback_commits_file.as_deref(),
                rollback_annotations_file.as_deref(),
            );
        }
        let _publish_tail = self.branching.publish_tails.enter();
        drop(publish_fence);

        // Register adopted generation in history outside `publish_fence` and BEFORE
        // publishing `self.current`, so point-in-time readers can never observe the new
        // head while resolving historical commits through superseded generations — even
        // when the final sidecar write above failed.
        if let Some(hist) = &self.history {
            let mut h = hist.lock();
            if is_same_head {
                let superseded: Vec<(u32, PathBuf)> = h
                    .gens
                    .iter()
                    .filter(|(no, _)| **no < local_gen_no)
                    .map(|(&no, g)| (no, g.dir.clone()))
                    .collect();
                for (no, dir) in superseded {
                    h.gens.remove(&no);
                    h.open.retain(|(n, _)| *n != no);
                    h.forget_states(no);
                    h.superseded_gens.insert(no, dir);
                }
            } else if let Some(old_entry) = h.gens.get_mut(&old_gen_no) {
                old_entry.end = old_head.seq;
                old_entry.shared.take();
                old_entry.bytes = dir_bytes(old_entry.dir.as_path());
            }
            h.gens.insert(
                local_gen_no,
                crate::history::GenEntry {
                    shared: Default::default(),
                    name: local_gen_name.clone(),
                    dir: local_gen_dir.clone(),
                    base: remapped_base,
                    end: adopted_head.seq,
                    bytes: 0,
                },
            );
        }

        // Build and publish new snapshot AFTER history ownership is updated.
        let mut new_snap = self
            .snapshot_of(gen_, adopted_head.seq)
            .version(old_snap.version + 1)
            .delta(delta)
            .build();
        self.rebuild_text_locked(&mut new_snap, &old_snap);
        self.rebuild_geo_locked(&mut new_snap, &old_snap);
        self.current.store(Arc::new(new_snap));
        self.commits.send_replace(adopted_head.seq);

        if let Some(e) = final_sidecar_err {
            // Keep `same_head_guard` un-finished so the cascade history epoch remains
            // closed/poisoned until reopen.
            return Err(e);
        }
        self.disarm_switch(&mut w);

        if let Some(guard) = same_head_guard.as_mut() {
            let mut rep = self.replication.lock();
            guard.finish_locked(&mut rep);
        }

        // Run history GC (which refreshes branch holds and retires unheld superseded
        // generations while preserving directories held by linked branches or active leases).
        self.collect_history(local_gen_no, adopted_head.seq);
        self.quota.invalidate();

        Ok(adopted_head)
    }

    /// Manually promote this replica to a writable primary (spec F10 §2.7, §4.7, §6).
    ///
    /// Writes a crash-safe `promoting` marker to `replication.json` before reidentifying
    /// files, mints a fresh dataset UUID, appends the old identity and fork commit to
    /// `dataset.json`'s `lineage`, finishes all fallible writes (including clearing
    /// `promoting` and persisting `role = primary`) BEFORE exposing `Role::Primary` in
    /// memory, and poisons the writer on any post-mutation I/O error.
    pub fn promote(&self) -> Result<(uuid::Uuid, LineageEntry)> {
        let family = Arc::new(self.shared_family(&Default::default())?);
        let mut w = self.wait_writer_mutex()?;
        self.check_branch_writable()?;
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;
        let _publish_fence = self.lock_branch_publish_fence()?;

        if !self.role().is_replica() {
            return Err(Error::Conflict(format!(
                "cannot promote dataset with role '{}' (must be 'replica')",
                self.role().as_str()
            )));
        }

        let old_id = self.dataset_id();
        let new_id = uuid::Uuid::new_v4();
        let fork_seq = w.head.seq;
        let promoted_ms = self.now_ms();
        let entry = LineageEntry {
            id: old_id,
            end: fork_seq,
            promoted_ms,
        };

        if let Some(root) = &self.root {
            // 1. Write crash-recovery promotion marker BEFORE mutating any identity file.
            self.replace_replication_state(&mut w, &mut self.replication.lock(), |file| {
                file.promoting = Some(PendingPromotion {
                    new_id,
                    old_id,
                    fork_seq,
                    promoted_ms,
                });
            })?;

            // 2. Sync catalog, changelog, and WAL so on-disk files are complete.
            self.catalog.lock().sync().inspect_err(|_| {
                w.poisoned = true;
            })?;
            self.sync_change_log().inspect_err(|_| {
                w.poisoned = true;
            })?;
            if let Some(wal) = &w.wal {
                wal.sync_data().inspect_err(|_| {
                    w.poisoned = true;
                })?;
            }

            // 3. Reidentify all on-disk metadata files atomically (`dataset.json` last).
            commit::reidentify_with_origin(
                root,
                new_id,
                ForkedFrom {
                    id: old_id,
                    seq: fork_seq,
                },
                "promote",
                Some(entry),
            )
            .inspect_err(|_| {
                w.poisoned = true;
            })?;

            // 4. Reopen live file handles against the reidentified files.
            self.catalog
                .lock()
                .reopen_after_reidentify()
                .inspect_err(|_| {
                    w.poisoned = true;
                })?;
            self.annotations
                .lock()
                .reopen_after_reidentify(new_id, fork_seq)
                .inspect_err(|_| {
                    w.poisoned = true;
                })?;
            if let Some(log) = &self.changelog {
                log.reopen_after_reidentify(new_id).inspect_err(|_| {
                    w.poisoned = true;
                })?;
            }
        }

        // 5. Persist final `role = primary` + `last_transition = promote` and clear
        //    `promoting` BEFORE exposing the writable `Primary` role in memory (P1-4).
        self.finish_identity_change(&mut w, |file| {
            file.set_role(&Role::Primary);
            file.last_transition = Some("promote".into());
            file.promoting = None;
        })?;

        // 6. All fallible disk writes succeeded; expose new identity, lineage, snapshot
        //    identity, quota registration (refreshing truncated annotation/change-log
        //    tail credits), and Primary role.
        self.dataset_id.store(Arc::new(new_id));
        self.lineage.write().push(entry);
        self.republish_reidentified_snapshot();
        let ann_pad = self.annotations.lock().preallocated();
        let cl_pad = self.changelog.as_ref().map_or(0, |l| l.preallocated());
        self.quota.rekey_store(old_id, new_id, ann_pad, cl_pad);
        *self.role.write() = Role::Primary;

        Ok((new_id, entry))
    }

    /// Republish `self.current` after a dataset UUID transition (`promote` or
    /// `adopt_lineage`) so `Store::holds_state(&store.snapshot())` and all subsequent
    /// `SnapshotBuilder::after` commits reflect the new dataset identity.
    fn republish_reidentified_snapshot(&self) {
        let mut next_snap = (**self.current.load()).clone();
        next_snap.dataset_id = self.owner_dataset_id();
        next_snap.branch_id = self.branch_id();
        next_snap.origin_branch_id = self.branch_id();
        next_snap.version = next_snap.version.saturating_add(1);
        self.current.store(Arc::new(next_snap));
    }

    /// Adopt a promoted primary's new dataset identity and lineage when this replica's
    /// head is at or before the fork commit (spec F10 §2.7, §4.7).
    ///
    /// Persists a crash-safe `adopting_lineage` intent marker in `replication.json` BEFORE
    /// changing any identity file, completes it idempotently on reopen after a crash, and
    /// poisons the writer on any post-mutation I/O error (P1-4).
    pub fn adopt_lineage(&self, new_id: uuid::Uuid, new_lineage: &[LineageEntry]) -> Result<()> {
        let family = Arc::new(self.shared_family(&Default::default())?);
        let mut w = self.wait_writer_mutex()?;
        self.check_branch_writable()?;
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        self.drain_group(&mut w, None)?;
        let _family = family;
        let _publish_fence = self.lock_branch_publish_fence()?;

        if !self.role().is_replica() {
            return Err(Error::Conflict(
                "adopt_lineage requires a dataset with role 'replica'".into(),
            ));
        }

        let old_id = self.dataset_id();
        let old_lineage = self.lineage.read().clone();
        let head_seq = w.head.seq;
        validate_lineage_adoption(new_id, new_lineage, old_id, &old_lineage, head_seq)?;
        if new_id == old_id {
            return Ok(());
        }

        if let Some(root) = &self.root {
            // 1. Persist crash-recovery adoption intent BEFORE mutating any identity file.
            self.replace_replication_state(&mut w, &mut self.replication.lock(), |file| {
                file.adopting_lineage = Some(PendingLineageAdoption {
                    new_id,
                    old_id,
                    head_seq,
                    lineage: new_lineage.to_vec(),
                });
            })?;

            // 2. Sync metadata files and reidentify atomically (`dataset.json` last).
            self.catalog.lock().sync().inspect_err(|_| {
                w.poisoned = true;
            })?;
            self.sync_change_log().inspect_err(|_| {
                w.poisoned = true;
            })?;
            if let Some(wal) = &w.wal {
                wal.sync_data().inspect_err(|_| {
                    w.poisoned = true;
                })?;
            }
            commit::reidentify_with_lineage(
                root,
                new_id,
                ForkedFrom {
                    id: old_id,
                    seq: head_seq,
                },
                "promote",
                new_lineage,
                true,
            )
            .inspect_err(|_| {
                w.poisoned = true;
            })?;
            self.catalog
                .lock()
                .reopen_after_reidentify()
                .inspect_err(|_| {
                    w.poisoned = true;
                })?;
            self.annotations
                .lock()
                .reopen_after_reidentify(new_id, head_seq)
                .inspect_err(|_| {
                    w.poisoned = true;
                })?;
            if let Some(log) = &self.changelog {
                log.reopen_after_reidentify(new_id).inspect_err(|_| {
                    w.poisoned = true;
                })?;
            }
        }

        // 3. Clear `adopting_lineage` intent durably BEFORE exposing new identity.
        self.finish_identity_change(&mut w, |file| file.adopting_lineage = None)?;

        self.dataset_id.store(Arc::new(new_id));
        *self.lineage.write() = new_lineage.to_vec();
        self.republish_reidentified_snapshot();
        {
            let mut rep = self.replication.lock();
            rep.history_epoch = rep.history_epoch.wrapping_add(1);
        }
        let ann_pad = self.annotations.lock().preallocated();
        let cl_pad = self.changelog.as_ref().map_or(0, |l| l.preallocated());
        self.quota.rekey_store(old_id, new_id, ann_pad, cl_pad);
        Ok(())
    }

    /// Update the replica's upstream primary reference durably in `replication.json`.
    pub fn set_primary_ref(&self, primary: PrimaryRef) -> Result<()> {
        self.set_role_with_transition(Role::Replica { primary }, Some("follow"))
    }
}

/// Refuse a record that does not take the position right after the durable cursor. A
/// position that skips ahead names a record this replica never received, even when its
/// parent hash happens to match.
fn check_next_stream_pos(applied: u64, found: u64, seq: u64) -> Result<()> {
    if applied.checked_add(1) == Some(found) {
        return Ok(());
    }
    Err(Error::Conflict(format!(
        "replicated streamPos gap at commit {seq}: the record after streamPos {applied} is expected, got {found}"
    )))
}

/// Format 1 streams main only, whose branch id is the originating dataset id. The parsers
/// set it so, and this covers an envelope built by a library caller.
fn check_main_branch(env: &ReplicationEnvelope) -> Result<()> {
    if env.branch_id == env.dataset_id {
        return Ok(());
    }
    Err(Error::Diverged(format!(
        "replication-record format 1 at streamPos {} names branch {}, expected main {}",
        env.stream_pos, env.branch_id, env.dataset_id
    )))
}

/// Validate a proposed `(new_id, new_lineage)` transition against a replica's current
/// `(old_id, old_lineage, head_seq)` before persisting or adopting it.
///
/// Enforces:
/// 1. `new_id` does not appear inside `new_lineage`.
/// 2. All identities in `new_lineage` are unique.
/// 3. `end` sequences in `new_lineage` are nondecreasing (equal ends are valid for
///    consecutive promotions at the same head).
/// 4. Existing `old_lineage` entries are preserved verbatim as a prefix `(id, end)` so
///    origin-UUID lookup for earlier commits never shifts silently.
/// 5. When `new_id != old_id`, `new_lineage[old_lineage.len()]` names `old_id` with
///    `head_seq <= entry.end`.
fn validate_lineage_adoption(
    new_id: uuid::Uuid,
    new_lineage: &[LineageEntry],
    old_id: uuid::Uuid,
    old_lineage: &[LineageEntry],
    head_seq: u64,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut prev_end: Option<u64> = None;
    for entry in new_lineage {
        if entry.id == new_id {
            return Err(Error::Diverged(format!(
                "lineage for dataset {new_id} contains current dataset id"
            )));
        }
        if !seen.insert(entry.id) {
            return Err(Error::Diverged(format!(
                "lineage for dataset {new_id} contains duplicate identity {}",
                entry.id
            )));
        }
        if let Some(prev) = prev_end
            && entry.end < prev
        {
            return Err(Error::Diverged(format!(
                "lineage for dataset {new_id} has decreasing end sequence ({} < {prev})",
                entry.end
            )));
        }
        prev_end = Some(entry.end);
    }

    if new_id == old_id {
        let same_prefix = new_lineage.len() == old_lineage.len()
            && new_lineage
                .iter()
                .zip(old_lineage.iter())
                .all(|(a, b)| a.id == b.id && a.end == b.end);
        if !same_prefix {
            return Err(Error::Diverged(format!(
                "primary dataset {new_id} lineage disagrees with replica lineage for the same id"
            )));
        }
        return Ok(());
    }

    match check_lineage(new_id, new_lineage, old_id, head_seq) {
        LineageCheck::Current => return Ok(()),
        LineageCheck::AncestorCovered(_) => {}
        LineageCheck::AncestorLost(entry) => {
            return Err(Error::Diverged(format!(
                "replica head {head_seq} is past fork commit {} of lineage {old_id}",
                entry.end
            )));
        }
        LineageCheck::Mismatch => {
            return Err(Error::Diverged(format!(
                "primary dataset {new_id} does not include replica lineage {old_id}"
            )));
        }
    }

    if new_lineage.len() <= old_lineage.len()
        || !old_lineage
            .iter()
            .zip(new_lineage.iter())
            .all(|(old_e, new_e)| old_e.id == new_e.id && old_e.end == new_e.end)
        || new_lineage[old_lineage.len()].id != old_id
    {
        return Err(Error::Diverged(format!(
            "primary dataset {new_id} lineage does not preserve replica lineage prefix before {old_id}"
        )));
    }
    Ok(())
}

fn wal_decode_quad(rec: &[u8; WAL_REC]) -> [Id; 4] {
    let mut q = [Id::UNDEF; 4];
    for (i, slot) in q.iter_mut().enumerate() {
        let start = 1 + i * 8;
        *slot = Id(u64::from_le_bytes(
            rec[start..start + 8].try_into().unwrap(),
        ));
    }
    q
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for e in entries.flatten() {
        if let Ok(m) = e.metadata() {
            if m.is_file() {
                total = total.saturating_add(m.len());
            } else if m.is_dir() {
                total = total.saturating_add(dir_bytes(&e.path()));
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::At;
    use crate::io::{RdfFormat, Source};
    use crate::store::DiffOptions;
    use oxrdf::{Literal, NamedNode};
    use tempfile::TempDir;

    fn test_primary_ref() -> PrimaryRef {
        PrimaryRef {
            url: "http://127.0.0.1:3030".into(),
            dataset: "ds".into(),
        }
    }

    fn materialize_test_capture(src: &Store, dst: &Path) {
        let cap = src.replication_capture("test-cap").unwrap();
        std::fs::create_dir_all(dst).unwrap();
        for f in &cap.files {
            let out = dst.join(&f.path);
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
    }

    fn make_quad(s: &str, p: &str, o: &str) -> Quad {
        Quad::new(
            NamedNode::new(format!("http://example.org/{s}")).unwrap(),
            NamedNode::new(format!("http://example.org/{p}")).unwrap(),
            Literal::new_simple_literal(o),
            GraphName::DefaultGraph,
        )
    }

    fn insert_test_quad(store: &Store, q: &Quad, msg: Option<&str>) {
        try_insert_test_quad(store, q, msg).unwrap();
    }

    fn try_insert_test_quad(store: &Store, q: &Quad, msg: Option<&str>) -> Result<()> {
        let opts = crate::guard::WriteOptions {
            message: msg.map(Arc::from),
            ..Default::default()
        };
        let mut tx = store.write_with(CommitKind::Update, opts);
        let ids = [
            tx.intern(&q.subject.clone().into()).unwrap(),
            tx.intern(&q.predicate.clone().into()).unwrap(),
            tx.intern(&q.object).unwrap(),
            Id::DEFAULT_GRAPH,
        ];
        tx.insert(ids).unwrap();
        tx.commit().map(drop)
    }

    /// A replica on disk whose next `replication.json` writes fail while the returned
    /// directory, which takes the name of the temporary file, exists.
    fn replica_with_failing_writes(dir: &Path) -> (Store, std::path::PathBuf) {
        let store = Store::open(dir, Default::default()).unwrap();
        insert_test_quad(&store, &make_quad("s", "p", "v"), None);
        store
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        let blocker = dir.join("replication.tmp");
        std::fs::create_dir(&blocker).unwrap();
        (store, blocker)
    }

    fn poll_follower(store: &Store) {
        store
            .record_follower("f", 1, 1, None, None, 60_000)
            .unwrap();
    }

    #[test]
    fn failed_set_role_is_not_persisted_by_a_later_write() {
        let tmp = TempDir::new().unwrap();
        let (store, blocker) = replica_with_failing_writes(tmp.path());
        let before = store.replication_file();
        assert!(
            store
                .set_role_with_transition(Role::Demoted, Some("demote"))
                .is_err()
        );
        assert_eq!(store.replication_file(), before);
        assert_eq!(read_replication_file(tmp.path()).unwrap().unwrap(), before);
        assert!(store.role().is_replica());

        std::fs::remove_dir(&blocker).unwrap();
        poll_follower(&store);
        drop(store);
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        assert!(store.role().is_replica());
        assert_eq!(store.replication_file().last_transition, None);

        store
            .set_role_with_transition(Role::Demoted, Some("demote"))
            .unwrap();
        drop(store);
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        assert_eq!(store.role(), Role::Demoted);
    }

    #[test]
    fn failed_promote_is_not_completed_by_the_next_open() {
        let tmp = TempDir::new().unwrap();
        let (store, blocker) = replica_with_failing_writes(tmp.path());
        let id = store.dataset_id();
        assert!(store.promote().is_err());
        assert!(store.replication_file().promoting.is_none());

        std::fs::remove_dir(&blocker).unwrap();
        store
            .set_role_with_transition(Role::Demoted, Some("demote"))
            .unwrap();
        drop(store);
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        assert_eq!(store.role(), Role::Demoted);
        assert_eq!(store.dataset_id(), id);

        store
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        let (new_id, _) = store.promote().unwrap();
        drop(store);
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        assert_eq!(store.role(), Role::Primary);
        assert_eq!(store.dataset_id(), new_id);
    }

    #[test]
    fn failed_adopt_lineage_does_not_rename_a_later_promotion() {
        let tmp = TempDir::new().unwrap();
        let (store, blocker) = replica_with_failing_writes(tmp.path());
        let other = uuid::Uuid::new_v4();
        let lineage = [LineageEntry {
            id: store.dataset_id(),
            end: store.head_commit().seq,
            promoted_ms: 1,
        }];
        assert!(store.adopt_lineage(other, &lineage).is_err());
        assert!(store.replication_file().adopting_lineage.is_none());

        std::fs::remove_dir(&blocker).unwrap();
        let (promoted, _) = store.promote().unwrap();
        drop(store);
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        assert_eq!(store.dataset_id(), promoted);
        drop(store);

        // the retry of an adoption goes through
        let tmp = TempDir::new().unwrap();
        let (store, blocker) = replica_with_failing_writes(tmp.path());
        let lineage = [LineageEntry {
            id: store.dataset_id(),
            ..lineage[0]
        }];
        assert!(store.adopt_lineage(other, &lineage).is_err());
        std::fs::remove_dir(&blocker).unwrap();
        store.adopt_lineage(other, &lineage).unwrap();
        drop(store);
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        assert_eq!(store.dataset_id(), other);
        assert!(store.replication_file().adopting_lineage.is_none());
    }

    /// The new file may or may not survive a crash when only its directory sync failed, so
    /// all three transitions keep the old state in memory and refuse writes until reopened.
    #[cfg(unix)]
    #[test]
    fn a_failed_directory_sync_poisons_the_writer() {
        use crate::fsutil::FAIL_DIR_SYNC;

        type Transition = fn(&Store) -> Result<()>;
        let transitions: [(&str, Transition); 3] = [
            ("set_role", |s| {
                s.set_role_with_transition(Role::Demoted, Some("demote"))
            }),
            ("promote", |s| s.promote().map(drop)),
            ("adopt_lineage", |s| {
                let entry = LineageEntry {
                    id: s.dataset_id(),
                    end: s.head_commit().seq,
                    promoted_ms: 1,
                };
                s.adopt_lineage(uuid::Uuid::new_v4(), &[entry])
            }),
        ];
        for (name, transition) in transitions {
            let tmp = TempDir::new().unwrap();
            let (store, blocker) = replica_with_failing_writes(tmp.path());
            std::fs::remove_dir(&blocker).unwrap();
            let before = store.replication_file();
            FAIL_DIR_SYNC.with(|p| p.replace(Some(tmp.path().to_owned())));
            let res = transition(&store);
            FAIL_DIR_SYNC.with(|p| p.replace(None));
            assert!(res.is_err(), "{name}");
            assert_eq!(store.replication_file(), before, "{name}");
            assert!(
                matches!(store.promote(), Err(Error::Poisoned)),
                "{name} left the writer usable"
            );
            let primary = test_primary_ref;
            let refused: [(&str, Result<()>); 3] = [
                ("set_role to primary", store.set_role(Role::Primary)),
                (
                    "set_role to replica",
                    store.set_role(Role::Replica { primary: primary() }),
                ),
                ("set_primary_ref", store.set_primary_ref(primary())),
            ];
            for (change, res) in refused {
                assert!(
                    matches!(res, Err(Error::Poisoned)),
                    "{change} after {name}: {res:?}"
                );
            }
            assert_eq!(store.replication_file(), before, "{name}");
            // the reported failure is what a later write records
            poll_follower(&store);
            drop(store);
            let store = Store::open(tmp.path(), Default::default()).unwrap();
            assert!(store.role().is_replica(), "{name}");
        }
    }

    /// A rejected configuration reload undoes its role changes, also on a store whose
    /// writer the failed change poisoned.
    #[cfg(unix)]
    #[test]
    fn restore_role_undoes_a_change_that_poisoned_the_writer() {
        use crate::fsutil::FAIL_DIR_SYNC;

        let tmp = TempDir::new().unwrap();
        let (store, blocker) = replica_with_failing_writes(tmp.path());
        std::fs::remove_dir(&blocker).unwrap();
        let before = store.replication_file();
        let old = store.role();
        FAIL_DIR_SYNC.with(|p| p.replace(Some(tmp.path().to_owned())));
        assert!(store.set_role(Role::Demoted).is_err());
        FAIL_DIR_SYNC.with(|p| p.replace(None));
        let on_disk = || read_replication_file(tmp.path()).unwrap().unwrap();
        // the refused role reached the file
        let refused = on_disk();
        assert_ne!(refused, before);

        // only the role in memory may be written back
        for role in [Role::Primary, Role::Demoted] {
            assert!(matches!(store.restore_role(role), Err(Error::Poisoned)));
            assert_eq!(on_disk(), refused);
            assert_eq!(store.role(), old);
        }
        // a restore that fails can be repeated
        std::fs::create_dir(&blocker).unwrap();
        assert!(store.restore_role(old.clone()).is_err());
        std::fs::remove_dir(&blocker).unwrap();
        assert_eq!(on_disk(), refused);
        store.restore_role(old.clone()).unwrap();
        assert_eq!(on_disk(), before);
        // nothing is left to restore
        assert!(matches!(
            store.restore_role(old.clone()),
            Err(Error::Poisoned)
        ));
        assert!(matches!(
            store.set_role(Role::Demoted),
            Err(Error::Poisoned)
        ));
        drop(store);
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        assert_eq!(store.role(), old);
        store.set_role(Role::Demoted).unwrap();
    }

    /// Without a failed role change there is nothing to undo on a poisoned writer.
    #[test]
    fn restore_role_refuses_a_writer_poisoned_by_something_else() {
        let tmp = TempDir::new().unwrap();
        let (store, blocker) = replica_with_failing_writes(tmp.path());
        std::fs::remove_dir(&blocker).unwrap();
        store.lock_writer_mutex().poisoned = true;
        let file = tmp.path().join("replication.json");
        std::fs::remove_file(&file).unwrap();
        for role in [store.role(), Role::Primary, Role::Demoted] {
            assert!(matches!(store.restore_role(role), Err(Error::Poisoned)));
        }
        assert!(store.role().is_replica());
        assert!(!file.exists(), "a refused restore wrote the file");
    }

    /// The commit that fails leaves the writer lock before its group synchronizes, so the
    /// next role change is the first to see the failure under that lock.
    #[test]
    fn a_role_change_after_a_failed_group_commit_is_refused() {
        type Change = fn(&Store) -> Result<()>;
        let changes: [(&str, Change); 3] = [
            ("demote", |s| {
                s.set_role_with_transition(Role::Demoted, Some("demote"))
            }),
            ("follow", |s| s.set_primary_ref(test_primary_ref())),
            ("restore", |s| s.restore_role(Role::Primary)),
        ];
        for (name, change) in changes {
            let tmp = TempDir::new().unwrap();
            let options = crate::store::StoreOptions {
                group_commit: true,
                ..Default::default()
            };
            let store = Store::open(tmp.path(), options).unwrap();
            insert_test_quad(&store, &make_quad("s", "p", "v"), None);
            let file = tmp.path().join("replication.json");
            let before = (store.replication_file(), std::fs::read(&file).ok());

            store.fail_next_group_sync();
            let lost = try_insert_test_quad(&store, &make_quad("s", "p", "lost"), None);
            assert!(matches!(lost, Err(Error::Poisoned)), "{name}: {lost:?}");
            assert!(
                !store.lock_writer_mutex().poisoned,
                "{name}: nothing has drained the failed group"
            );
            let res = change(&store);
            assert!(matches!(res, Err(Error::Poisoned)), "{name}: {res:?}");
            let after = (store.replication_file(), std::fs::read(&file).ok());
            assert_eq!(after, before, "{name}");
            assert_eq!(store.role(), Role::Primary, "{name}");

            drop(store);
            let store = Store::open(tmp.path(), Default::default()).unwrap();
            assert_eq!(store.role(), Role::Primary, "{name}");
            store.set_role(Role::Demoted).unwrap();
        }
    }

    #[test]
    fn format6_stale_virtual_capture_leaves_replica_unchanged() {
        if !*crate::format6::WRITE_DEFAULT_GSPO {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .arg("format6_stale_virtual_capture_leaves_replica_unchanged")
                    .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("replica");
        let primary = Store::open(&tmp.path().join("primary"), Default::default()).unwrap();
        insert_test_quad(&primary, &make_quad("first", "p", "v"), None);
        materialize_test_capture(&primary, &root);
        let replica = Store::open(&root, Default::default()).unwrap();
        insert_test_quad(&replica, &make_quad("second", "p", "v"), None);
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        commit::require_reader(&root, 18).unwrap();
        let stage = tmp.path().join("stage");
        primary
            .compact_with(&crate::store::CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        assert!(primary.snapshot().generation.meta.virtual_gspo());
        materialize_test_capture(&primary, &stage);
        let state = || {
            (
                std::fs::read_to_string(root.join("dataset.json")).unwrap(),
                std::fs::read_to_string(root.join("CURRENT")).unwrap(),
                replica.head_commit().seq,
            )
        };
        let before = state();
        assert!(
            matches!(replica.adopt_generation(&stage),Err(Error::Conflict(msg)) if msg.contains("behind"))
        );
        assert_eq!(state(), before);
    }

    #[test]
    fn format7_replica_adoption() {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("format6_replica_adoption")
                .env("SPARKLES_FORMAT7_LSM", "1")
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn format6_virtual_replica_adoption() {
        if !*crate::format6::WRITE_DEFAULT_GSPO {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .arg("format6_virtual_replica_adoption")
                    .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        format6_replica_adoption();
    }

    #[test]
    fn format6_replica_adoption() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("replica");
        let stage = dir.path().join("stage");
        let primary = Store::open(&dir.path().join("primary"), Default::default()).unwrap();
        materialize_test_capture(&primary, &root);
        let replica = Store::open(&root, Default::default()).unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        insert_test_quad(&primary, &make_quad("s", "p", "v"), None);
        insert_test_quad(&primary, &make_quad("s", "q", "another"), None);
        primary
            .compact_with(&crate::store::CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        let runs = *crate::format6::runs::WRITE;
        if runs {
            insert_test_quad(&primary, &make_quad("s", "q", "third"), None);
            primary.compact_with(&Default::default()).unwrap();
            assert_eq!(
                primary
                    .snapshot()
                    .generation
                    .meta
                    .directory
                    .as_ref()
                    .unwrap()
                    .layout
                    .as_ref()
                    .unwrap()
                    .runs
                    .len(),
                1
            );
        }
        materialize_test_capture(&primary, &stage);
        let path = stage
            .join(&primary.snapshot().generation.name)
            .join("meta.json");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, br#"{"format_version":999}"#).unwrap();
        assert!(replica.adopt_generation(&stage).is_err());
        std::fs::write(path, bytes).unwrap();
        let dataset = stage.join("dataset.json");
        let bytes = std::fs::read(&dataset).unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["minimumReader"] = 15.into();
        std::fs::write(&dataset, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(replica.adopt_generation(&stage).is_err());
        assert!(replica.snapshot().is_empty());
        std::fs::write(dataset, bytes).unwrap();
        replica.adopt_generation(&stage).unwrap();
        assert_eq!(
            replica.snapshot().generation.meta.format_version,
            if runs { 7 } else { 6 }
        );
        replica.snapshot().generation.stats.verify_sets().unwrap();
        assert_eq!(replica.snapshot().generation.stats.charsets.len(), 1);
        assert_eq!(replica.snapshot().len(), if runs { 3 } else { 2 });
        for perm in crate::index::Perm::ALL {
            assert_eq!(
                replica.snapshot().scan_keys(perm, &[]).unwrap(),
                primary.snapshot().scan_keys(perm, &[]).unwrap(),
                "{perm:?}"
            );
        }
        assert_eq!(
            commit::read_dataset_versions(&root)
                .unwrap()
                .unwrap()
                .minimum_reader,
            if runs {
                20
            } else if crate::format6::new_base_prefers_virtual_gspo() {
                assert!(replica.snapshot().generation.meta.virtual_gspo());
                19
            } else if primary
                .snapshot()
                .generation
                .meta
                .has_feature(crate::builder::FEATURE_BP128)
            {
                crate::format6::BP128_READER
            } else {
                crate::builder::binary::READER
            }
        );
    }

    #[test]
    fn streamed_source_bindings_survive_prune_promotion_and_clone_without_sidecars() {
        use crate::store::source_manifests::{ANNOTATION, CURRENT};
        let dir = TempDir::new().unwrap();
        let primary = Store::open(&dir.path().join("primary"), StoreOptions::default()).unwrap();
        let root = dir.path().join("replica");
        materialize_test_capture(&primary, &root);
        let replica = Store::open(&root, StoreOptions::default()).unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        let digest = "ab".repeat(32);
        let options = crate::guard::WriteOptions {
            message: Some(format!("{ANNOTATION}{digest}").into()),
            ..Default::default()
        };
        primary
            .replace_with(
                crate::store::ReplaceTarget::Default,
                &[Source::from_bytes(
                    b"<urn:s> <urn:p> <urn:o> .".to_vec(),
                    RdfFormat::NTriples,
                    None,
                )],
                CommitKind::Load,
                &options,
            )
            .unwrap();
        insert_test_quad(&primary, &make_quad("second", "p", "v"), None);
        for seq in 1..=2 {
            let diff = primary
                .diff(
                    &At::Commit(seq - 1),
                    &At::Commit(seq),
                    &DiffOptions::default(),
                )
                .unwrap();
            let annotation = primary.annotation(seq).unwrap_or_default();
            replica
                .apply_replicated(&[ReplicatedCommit {
                    commit: primary.commit(seq).unwrap(),
                    next_bnode: primary.commit_next_bnode(seq).unwrap(),
                    message: annotation.message,
                    digest: annotation.digest,
                    changes: diff.iter().collect(),
                }])
                .unwrap();
        }
        assert_eq!(replica.source_manifest_digest(1), Some(digest.clone()));
        let clone_dir = dir.path().join("clone");
        replica.clone_to(&clone_dir, &Default::default()).unwrap();
        let clone = Store::open(&clone_dir, StoreOptions::default()).unwrap();
        assert!(clone.source_provenance_unknown());
        assert!(clone.has_source_manifest(0));
        assert_eq!(
            commit::read_dataset_versions(&clone_dir)
                .unwrap()
                .unwrap()
                .minimum_reader,
            crate::builder::binary::READER
        );
        replica.compact().unwrap();
        replica
            .set_catalog_horizon(crate::history::CatalogHorizon {
                keep_commits: Some(1),
                keep_age_ms: None,
            })
            .unwrap();
        assert!(replica.annotation(1).is_none());
        assert_eq!(replica.source_manifest_digest(1), Some(digest.clone()));
        assert!(root.join(CURRENT).exists());
        assert_eq!(
            commit::read_dataset_versions(&root)
                .unwrap()
                .unwrap()
                .minimum_reader,
            replica.snapshot().generation.meta.required_reader(true)
        );
        replica.promote().unwrap();
        insert_test_quad(&replica, &make_quad("third", "p", "v"), None);
        replica.compact().unwrap();
        replica.prune_commits().unwrap();
        drop(replica);
        let reopened = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(reopened.source_manifest_digest(1), Some(digest));
        let (cloned, _) = reopened
            .clone_to_memory(&Default::default(), StoreOptions::default())
            .unwrap();
        assert!(cloned.source_provenance_unknown());
    }

    #[test]
    fn adopting_a_pruned_source_capture_marks_unavailable_bindings_unknown() {
        let dir = TempDir::new().unwrap();
        let primary = Store::open(&dir.path().join("primary"), StoreOptions::default()).unwrap();
        let root = dir.path().join("replica");
        materialize_test_capture(&primary, &root);
        let replica = Store::open(&root, StoreOptions::default()).unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        let message = format!(
            "{}{}",
            super::super::source_manifests::ANNOTATION,
            "cd".repeat(32)
        );
        insert_test_quad(&primary, &make_quad("first", "p", "v"), Some(&message));
        insert_test_quad(&primary, &make_quad("second", "p", "v"), None);
        primary.compact().unwrap();
        primary
            .set_catalog_horizon(crate::history::CatalogHorizon {
                keep_commits: Some(1),
                keep_age_ms: None,
            })
            .unwrap();
        let stage = dir.path().join("stage");
        materialize_test_capture(&primary, &stage);
        replica.adopt_generation(&stage).unwrap();
        drop(replica);
        let replica = Store::open(&root, StoreOptions::default()).unwrap();
        assert!(replica.source_provenance_unknown());
        assert!(replica.has_source_manifest(2));
    }

    #[test]
    fn replica_adoption_preserves_a_failed_compaction_reservation() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("replica");
        let stage = dir.path().join("stage");
        let primary = Store::open(&dir.path().join("primary"), Default::default()).unwrap();
        materialize_test_capture(&primary, &root);
        let replica = Store::open(&root, Default::default()).unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        insert_test_quad(&primary, &make_quad("s", "p", "v"), None);
        materialize_test_capture(&primary, &stage);

        let live = commit::generation_number(&replica.snapshot().generation.name);
        let reserved = live + 1;
        let failed = root.join(commit::generation_name(reserved));
        std::fs::create_dir(&failed).unwrap();
        replica
            .compaction
            .reserved
            .store(reserved, Ordering::Relaxed);
        replica.writer.lock().pending_compaction_cleanup = Some(failed.clone());
        replica.adopt_generation(&stage).unwrap();
        assert!(!failed.exists(), "unpublished generation was retired");
        assert_eq!(
            commit::generation_number(&replica.snapshot().generation.name),
            reserved + 1
        );
        replica.compaction.reserved.store(0, Ordering::Relaxed);
    }

    #[test]
    fn adopt_generation_pre_switch_catalog_failure_rolls_back_and_retries_cleanly() {
        let dir = TempDir::new().unwrap();
        let p_dir = dir.path().join("primary");
        let r_dir = dir.path().join("replica");
        let stage1 = dir.path().join("stage1");
        let stage2 = dir.path().join("stage2");

        let primary = Store::open(&p_dir, StoreOptions::default()).unwrap();
        materialize_test_capture(&primary, &r_dir);
        let replica = Store::open(&r_dir, StoreOptions::default()).unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();

        // Advance primary by 2 commits with annotations.
        insert_test_quad(&primary, &make_quad("s1", "p", "v1"), Some("m1"));
        insert_test_quad(&primary, &make_quad("s2", "p", "v2"), Some("m2"));

        // Inject catalog write failure BEFORE CURRENT switch.
        materialize_test_capture(&primary, &stage1);
        replica.fail_catalog_writes(true);
        let err = replica
            .adopt_generation_with_cut(&stage1, Some(2), Some([0xAAu8; 32]))
            .expect_err("adoption must fail when catalog sync fails");
        assert!(matches!(err, Error::Invalid(_)));

        // Rollback must leave live catalog, annotations, head, and pending_adoption clean.
        assert_eq!(replica.head_commit().seq, 0);
        assert!(replica.commit(1).is_none());
        assert!(replica.commit(2).is_none());
        assert!(replica.annotation(1).is_none());
        assert!(replica.annotation(2).is_none());
        assert!(replica.replication_file().pending_adoption.is_none());
        let on_disk_cat = commit::read_catalog(&r_dir.join("commits.bin"))
            .unwrap()
            .unwrap();
        assert_eq!(on_disk_cat.1.len(), 1);
        assert_eq!(on_disk_cat.1[0].seq, 0);

        // Clear fault and retry live: must succeed with zero duplicate catalog rows.
        replica.fail_catalog_writes(false);
        materialize_test_capture(&primary, &stage2);
        let adopted = replica
            .adopt_generation_with_cut(&stage2, Some(2), Some([0xAAu8; 32]))
            .unwrap();
        assert_eq!(adopted.seq, 2);
        assert_eq!(replica.head_commit().seq, 2);
        assert_eq!(replica.commit(1).unwrap().seq, 1);
        assert_eq!(replica.commit(2).unwrap().seq, 2);
        assert_eq!(
            replica.annotation(2).and_then(|a| a.message).as_deref(),
            Some("m2")
        );

        let on_disk_after = commit::read_catalog(&r_dir.join("commits.bin"))
            .unwrap()
            .unwrap();
        let seqs: Vec<u64> = on_disk_after.1.iter().map(|c| c.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2], "catalog must have no duplicate rows");
    }

    #[test]
    fn streamed_bulk_mid_apply_io_failure_recovers_canonical_metadata_and_hash() {
        let dir = TempDir::new().unwrap();
        let p_dir = dir.path().join("primary");
        let r_dir = dir.path().join("replica");
        let opts = StoreOptions {
            commit_digests: true,
            bulk_threshold: 1,
            ..StoreOptions::default()
        };

        let primary = Store::open(&p_dir, opts.clone()).unwrap();
        materialize_test_capture(&primary, &r_dir);
        let replica = Store::open(&r_dir, opts.clone()).unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();

        // Commit 1 on primary: real bulk commit (`bulk = true`).
        primary
            .load_base(&[Source::from_bytes(
                b"<http://example.org/b1> <http://example.org/p> \"v1\" .\n<http://example.org/b2> <http://example.org/p> \"v2\" .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let p_c1 = primary.commit(1).unwrap();
        assert!(p_c1.bulk, "expected commit 1 to be a bulk commit");
        let diff1 = primary
            .diff(&At::Commit(0), &At::Commit(1), &DiffOptions::default())
            .unwrap();
        let ann1 = primary.annotation(1);
        let env1 = ReplicationEnvelope::data_commit(
            primary.dataset_id(),
            1,
            [0u8; 32],
            ReplicatedCommit {
                commit: p_c1,
                next_bnode: primary.commit_next_bnode(1).unwrap(),
                message: ann1.as_ref().and_then(|a| a.message.clone()),
                digest: ann1.as_ref().and_then(|a| a.digest),
                changes: diff1.iter().collect(),
            },
        );

        // Inject catalog sync failure mid-apply (AFTER WAL fsync, BEFORE commits.bin sync
        // and BEFORE pending_batch is cleared).
        replica.fail_catalog_writes(true);
        let err = replica
            .apply_replicated_envelopes(std::slice::from_ref(&env1))
            .expect_err("mid-apply catalog sync failure must fail apply");
        assert!(matches!(err, Error::Invalid(_)));

        // Writer must be poisoned after post-WAL I/O failure.
        assert!(matches!(
            replica.apply_replicated_envelopes(std::slice::from_ref(&env1)),
            Err(Error::Poisoned)
        ));

        // On disk before reopen: commits.bin still only has commit 0, while pending_batch is set.
        let disk_cat_before = commit::read_catalog(&r_dir.join("commits.bin"))
            .unwrap()
            .unwrap();
        assert_eq!(disk_cat_before.1.len(), 1);
        assert!(
            read_replication_file(&r_dir)
                .unwrap()
                .unwrap()
                .pending_batch
                .is_some()
        );
        drop(replica);

        // Reopen: WAL replays commit 1, pending_batch restores canonical `bulk: true` metadata
        // into commits.bin, and replication cursor/hash reconciles cleanly.
        let recovered = Store::open(&r_dir, opts).unwrap();
        assert_eq!(recovered.head_commit().seq, 1);
        let r_c1 = recovered.commit(1).unwrap();
        assert!(
            r_c1.bulk,
            "recovered streamed bulk commit must retain bulk=true"
        );
        assert_eq!(r_c1.exact, p_c1.exact);
        assert_eq!(r_c1.inserted, p_c1.inserted);
        assert_eq!(r_c1.deleted, p_c1.deleted);
        assert_eq!(r_c1.quads, p_c1.quads);
        assert_eq!(r_c1.default_graph, p_c1.default_graph);
        assert_eq!(recovered.annotation(1), ann1);
        let rec_rep = recovered.replication_file();
        assert!(rec_rep.pending_batch.is_none());
        assert_eq!(rec_rep.applied_stream_pos, 1);
        assert_eq!(rec_rep.last_hash_bytes().unwrap(), Some(env1.record_hash));

        // Regenerating the envelope on a cascade replica must yield the exact canonical hash.
        let r_diff1 = recovered
            .diff(&At::Commit(0), &At::Commit(1), &DiffOptions::default())
            .unwrap();
        let r_ann1 = recovered.annotation(1);
        let cascade_env1 = ReplicationEnvelope::data_commit(
            recovered.origin_dataset_id(1),
            1,
            [0u8; 32],
            ReplicatedCommit {
                commit: r_c1,
                next_bnode: recovered.commit_next_bnode(1).unwrap(),
                message: r_ann1.as_ref().and_then(|a| a.message.clone()),
                digest: r_ann1.as_ref().and_then(|a| a.digest),
                changes: r_diff1.iter().collect(),
            },
        );
        assert_eq!(
            cascade_env1.record_hash, env1.record_hash,
            "cascade envelope hash after WAL/catalog crash recovery must match primary"
        );
    }

    #[test]
    fn same_head_adoption_crash_points_recover_consistently_before_and_after_switch() {
        let dump_quads = |store: &Store| -> BTreeSet<String> {
            let mut buf = Vec::new();
            store.dump_nquads(&mut buf).unwrap();
            String::from_utf8(buf)
                .unwrap()
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        };

        for point in [
            "after-intent",
            "after-catalog",
            "after-annotations",
            "after-switch",
        ] {
            let dir = TempDir::new().unwrap();
            let p_dir = dir.path().join("primary");
            let r_dir = dir.path().join("replica");
            let stage = dir.path().join("stage");
            let stage_retry = dir.path().join("stage_retry");
            let opts = StoreOptions {
                bulk_threshold: 1,
                ..StoreOptions::default()
            };

            let primary = Store::open(&p_dir, opts.clone()).unwrap();
            materialize_test_capture(&primary, &r_dir);
            let replica = Store::open(&r_dir, opts.clone()).unwrap();

            // Primary commit 1: bulk load (`bulk = true`) with annotation "primary-c1".
            primary
                .load_base(&[Source::from_bytes(
                    b"<http://example.org/s1> <http://example.org/p> \"primary-v1\" .\n".to_vec(),
                    RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            let p_c1 = primary.commit(1).unwrap();
            assert!(p_c1.bulk);

            // Replica commit 1: divergent normal write (`bulk = false`) with annotation "local-c1".
            insert_test_quad(
                &replica,
                &make_quad("s1", "p", "divergent-v1"),
                Some("local-c1"),
            );
            let r_c1_before = replica.commit(1).unwrap();
            assert!(!r_c1_before.bulk);
            let old_hash = [0x11u8; 32];
            let new_hash = [0x22u8; 32];
            replica
                .set_role(Role::Replica {
                    primary: test_primary_ref(),
                })
                .unwrap();
            replica
                .note_canonical_record_hash(1, old_hash, true)
                .unwrap();
            {
                let mut rep = replica.replication.lock();
                rep.file.note_record_hash(1, old_hash);
                write_replication_file(&r_dir, &rep.file).unwrap();
                sync_dir(&r_dir).unwrap();
            }

            let primary_quads = dump_quads(&primary);
            let divergent_quads = dump_quads(&replica);
            assert_ne!(primary_quads, divergent_quads);

            materialize_test_capture(&primary, &stage);
            set_adopt_crash_point(Some(point));
            let err = replica
                .adopt_generation_with_cut(&stage, Some(1), Some(new_hash))
                .expect_err("injected crash must abort adopt_generation_with_cut");
            assert!(matches!(err, Error::Invalid(_)));
            assert!(
                !replica.history_epoch().is_stable(),
                "injected crash at {point} must leave cascade history epoch fenced until reopen"
            );
            drop(replica);

            let recovered = Store::open(&r_dir, opts.clone()).unwrap();
            let rec_rep = recovered.replication_file();
            assert!(
                rec_rep.pending_adoption.is_none(),
                "pending_adoption must be cleared on reopen for crash point {point}"
            );
            assert!(
                !r_dir.join(ADOPT_ROLLBACK_COMMITS_FILE).exists(),
                "rollback commits backup must be cleaned up for {point}"
            );
            assert!(
                !r_dir.join(ADOPT_ROLLBACK_ANNOTATIONS_FILE).exists(),
                "rollback annotations backup must be cleaned up for {point}"
            );

            if point == "after-switch" {
                assert_eq!(
                    dump_quads(&recovered),
                    primary_quads,
                    "post-switch crash must recover to adopted primary quads"
                );
                assert!(
                    recovered.commit(1).unwrap().bulk,
                    "post-switch crash must preserve adopted catalog metadata"
                );
                assert!(
                    recovered.annotation(1).is_none(),
                    "post-switch crash must preserve adopted annotations (none on bulk load)"
                );
                assert_eq!(
                    rec_rep.last_hash_bytes().unwrap(),
                    Some(new_hash),
                    "post-switch crash must certify new cut hash"
                );
                assert!(rec_rep.min_history_generation.is_some_and(|g| g >= 2));
                assert!(
                    !r_dir.join("gen-0001").exists(),
                    "post-switch crash recovery must retire superseded gen-0001"
                );
            } else {
                assert_eq!(
                    dump_quads(&recovered),
                    divergent_quads,
                    "pre-switch crash ({point}) must retain old generation quads"
                );
                assert!(
                    !recovered.commit(1).unwrap().bulk,
                    "pre-switch crash ({point}) must restore old catalog metadata"
                );
                assert_eq!(
                    recovered.annotation(1).and_then(|a| a.message).as_deref(),
                    Some("local-c1"),
                    "pre-switch crash ({point}) must restore old annotations"
                );
                assert_eq!(
                    rec_rep.last_hash_bytes().unwrap(),
                    Some(old_hash),
                    "pre-switch crash ({point}) must NEVER certify the new upstream cut hash"
                );

                // Retrying same-head adoption after pre-switch crash recovery must succeed cleanly.
                materialize_test_capture(&primary, &stage_retry);
                recovered
                    .adopt_generation_with_cut(&stage_retry, Some(1), Some(new_hash))
                    .unwrap();
                assert_eq!(dump_quads(&recovered), primary_quads);
                assert!(recovered.commit(1).unwrap().bulk);
                assert_eq!(
                    recovered.replication_file().last_hash_bytes().unwrap(),
                    Some(new_hash)
                );
            }
        }
    }

    #[test]
    fn same_head_adoption_catalog_failure_preserves_on_disk_catalog_and_recovers() {
        let dir = TempDir::new().unwrap();
        let p_dir = dir.path().join("primary");
        let r_dir = dir.path().join("replica");
        let stage = dir.path().join("stage");
        let opts = StoreOptions::default();

        let primary = Store::open(&p_dir, opts.clone()).unwrap();
        materialize_test_capture(&primary, &r_dir);
        let replica = Store::open(&r_dir, opts.clone()).unwrap();

        insert_test_quad(&primary, &make_quad("s1", "p", "primary-v1"), Some("p1"));
        insert_test_quad(&replica, &make_quad("s1", "p", "divergent-v1"), Some("r1"));
        let old_hash = [0x33u8; 32];
        let new_hash = [0x44u8; 32];
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        {
            let mut rep = replica.replication.lock();
            rep.file.note_record_hash(1, old_hash);
            write_replication_file(&r_dir, &rep.file).unwrap();
            sync_dir(&r_dir).unwrap();
        }

        let before_bytes = std::fs::read(r_dir.join("commits.bin")).unwrap();
        materialize_test_capture(&primary, &stage);
        replica.fail_catalog_writes(true);
        let err = replica
            .adopt_generation_with_cut(&stage, Some(1), Some(new_hash))
            .expect_err("same-head adoption must fail when catalog replace fails");
        assert!(matches!(err, Error::Invalid(_)));

        // Live `commits.bin` must never be truncated or corrupted, and the failed rollback
        // must keep the cascade history epoch fence closed until reopen.
        assert!(
            !replica.history_epoch().is_stable(),
            "failed rollback during same-head adoption must keep cascade epoch fence closed"
        );
        assert_eq!(
            std::fs::read(r_dir.join("commits.bin")).unwrap(),
            before_bytes
        );
        drop(replica);

        let recovered = Store::open(&r_dir, opts).unwrap();
        assert_eq!(
            recovered.annotation(1).and_then(|a| a.message).as_deref(),
            Some("r1")
        );
        assert_eq!(
            recovered.replication_file().last_hash_bytes().unwrap(),
            Some(old_hash)
        );
        assert!(recovered.replication_file().pending_adoption.is_none());
    }

    #[test]
    fn same_head_adoption_final_sidecar_failure_keeps_history_and_head_coherent() {
        let dir = TempDir::new().unwrap();
        let p_dir = dir.path().join("primary");
        let r_dir = dir.path().join("replica");
        let stage = dir.path().join("stage");
        let opts = StoreOptions::default();

        let primary = Store::open(&p_dir, opts.clone()).unwrap();
        materialize_test_capture(&primary, &r_dir);
        let replica = Store::open(&r_dir, opts.clone()).unwrap();

        insert_test_quad(&primary, &make_quad("s1", "p", "primary-v1"), Some("p1"));
        insert_test_quad(&primary, &make_quad("s2", "p", "primary-v2"), Some("p2"));
        insert_test_quad(&replica, &make_quad("s1", "p", "divergent-v1"), Some("r1"));
        insert_test_quad(&replica, &make_quad("s2", "p", "divergent-v2"), Some("r2"));
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();

        let new_hash = [0x55u8; 32];
        materialize_test_capture(&primary, &stage);
        set_adopt_crash_point(Some("final-sidecar"));
        let err = replica
            .adopt_generation_with_cut(&stage, Some(2), Some(new_hash))
            .expect_err("injected final-sidecar write failure must return Err");
        set_adopt_crash_point(None);
        assert!(matches!(err, Error::Invalid(_)), "{err:?}");

        // Cascade history epoch must stay closed until reopen.
        assert!(
            !replica.history_epoch().is_stable(),
            "final-sidecar failure after same-head switch must keep cascade epoch closed"
        );

        // Live head already shows primary's state after CURRENT switched.
        let head_res = crate::sparql::query(
            replica.snapshot(),
            "SELECT ?o WHERE { <http://example.org/s2> <http://example.org/p> ?o }",
            &Default::default(),
        )
        .unwrap();
        let head_vals: Vec<String> = head_res
            .test_application_rows()
            .into_iter()
            .map(|r| r[0].as_ref().unwrap().to_string())
            .collect();
        assert_eq!(head_vals, vec!["\"primary-v2\""]);

        // Before reopen, point-in-time reads at commit 1 must NEVER serve pre-repair
        // divergent data (`divergent-v1`): either primary's commit 1 or `HistoryGone`.
        match replica.snapshot_at(&At::Commit(1), &Default::default()) {
            Ok((snap1, _)) => {
                let res1 = crate::sparql::query(
                    snap1,
                    "SELECT ?o WHERE { <http://example.org/s1> <http://example.org/p> ?o }",
                    &Default::default(),
                )
                .unwrap();
                let vals1: Vec<String> = res1
                    .test_application_rows()
                    .into_iter()
                    .map(|r| r[0].as_ref().unwrap().to_string())
                    .collect();
                assert_eq!(
                    vals1,
                    vec!["\"primary-v1\""],
                    "point-in-time read must never serve pre-repair divergent data"
                );
            }
            Err(Error::HistoryGone(_)) => {}
            Err(other) => panic!("unexpected point-in-time error: {other:?}"),
        }
        drop(replica);

        let recovered = Store::open(&r_dir, opts).unwrap();
        assert!(recovered.replication_file().pending_adoption.is_none());
        assert_eq!(
            recovered.replication_file().last_hash_bytes().unwrap(),
            Some(new_hash)
        );
    }

    #[test]
    fn bulk_pending_batch_recovery_syncs_already_present_catalog_before_clearing_journal() {
        let dir = TempDir::new().unwrap();
        let p_dir = dir.path().join("primary");
        let r_dir = dir.path().join("replica");
        let opts = StoreOptions {
            commit_digests: true,
            bulk_threshold: 1,
            ..StoreOptions::default()
        };

        let primary = Store::open(&p_dir, opts.clone()).unwrap();
        materialize_test_capture(&primary, &r_dir);
        let replica = Store::open(&r_dir, opts.clone()).unwrap();
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();

        primary
            .load_base(&[Source::from_bytes(
                b"<http://example.org/b1> <http://example.org/p> \"v1\" .\n<http://example.org/b2> <http://example.org/p> \"v2\" .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let p_c1 = primary.commit(1).unwrap();
        assert!(p_c1.bulk);
        let diff1 = primary
            .diff(&At::Commit(0), &At::Commit(1), &DiffOptions::default())
            .unwrap();
        let ann1 = primary.annotation(1);
        let env1 = ReplicationEnvelope::data_commit(
            primary.dataset_id(),
            1,
            [0u8; 32],
            ReplicatedCommit {
                commit: p_c1,
                next_bnode: primary.commit_next_bnode(1).unwrap(),
                message: ann1.as_ref().and_then(|a| a.message.clone()),
                digest: ann1.as_ref().and_then(|a| a.digest),
                changes: diff1.iter().collect(),
            },
        );

        // Apply commit 1 normally so `commits.bin` already has the full record on disk
        // (simulating a kill after `flush_pending()` wrote to page cache, before `catalog.sync()`).
        assert_eq!(
            replica
                .apply_replicated_envelopes(std::slice::from_ref(&env1))
                .unwrap(),
            1
        );
        drop(replica);

        // Re-instate `pending_batch` with stale cursor while `commits.bin` already has all rows.
        let mut rep = read_replication_file(&r_dir).unwrap().unwrap();
        rep.applied_stream_pos = 0;
        rep.last_record_hash = None;
        rep.record_hashes.clear();
        rep.pending_batch = Some(PendingBatch {
            base_seq: 0,
            entries: vec![PendingBatchEntry {
                seq: 1,
                stream_pos: 1,
                record_hash: hex_encode(&env1.record_hash),
                message: ann1
                    .as_ref()
                    .and_then(|a| a.message.as_deref().map(str::to_string)),
                digest: ann1
                    .as_ref()
                    .and_then(|a| a.digest.as_ref().map(|d| hex_encode(d))),
                commit_meta: Some(PendingCommitMeta::from(&p_c1)),
            }],
            settings_entries: Vec::new(),
        });
        write_replication_file(&r_dir, &rep).unwrap();
        sync_dir(&r_dir).unwrap();

        let disk_cat = commit::read_catalog(&r_dir.join("commits.bin"))
            .unwrap()
            .unwrap();
        assert_eq!(
            disk_cat.1.len(),
            2,
            "commits.bin must already contain commit 0 and commit 1 before open"
        );

        // 1. If catalog sync_all fails during recovery, open MUST fail and keep `pending_batch`.
        commit::fail_next_catalog_sync_all(true);
        let err = Store::open(&r_dir, opts.clone())
            .err()
            .expect("open must fail when catalog sync fails during pending_batch recovery");
        assert!(matches!(err, Error::Invalid(_)));
        assert!(
            read_replication_file(&r_dir)
                .unwrap()
                .unwrap()
                .pending_batch
                .is_some(),
            "pending_batch must NOT be cleared when catalog sync fails"
        );

        // 2. Normal reopen MUST sync `commits.bin` even though all rows were already present,
        //    then clear `pending_batch` and preserve canonical bulk flags.
        let _ = commit::take_catalog_syncs();
        let recovered = Store::open(&r_dir, opts).unwrap();
        let syncs = commit::take_catalog_syncs();
        assert!(
            syncs.iter().any(|(p, _)| p == &r_dir.join("commits.bin")),
            "recovery must explicitly fsync commits.bin before clearing pending_batch even when already complete on disk; got {syncs:?}"
        );
        assert!(recovered.commit(1).unwrap().bulk);
        assert!(recovered.replication_file().pending_batch.is_none());
        assert_eq!(recovered.replication_file().applied_stream_pos, 1);
        assert_eq!(
            recovered.replication_file().last_hash_bytes().unwrap(),
            Some(env1.record_hash)
        );
    }

    #[test]
    fn same_head_adoption_after_switch_crash_preserves_linked_branch() {
        let dir = TempDir::new().unwrap();
        let p_dir = dir.path().join("primary");
        let r_dir = dir.path().join("replica");
        let stage_dir = dir.path().join("stage");
        let opts = StoreOptions {
            history_max_generations: 6,
            ..StoreOptions::default()
        };

        let primary = Store::open(&p_dir, opts.clone()).unwrap();
        materialize_test_capture(&primary, &r_dir);
        let replica = Store::open(&r_dir, opts.clone()).unwrap();

        // Primary commits 1 & 2, compacts (capture base = 2), then commits 3.
        insert_test_quad(&primary, &make_quad("s1", "p", "primary-1"), Some("p1"));
        insert_test_quad(&primary, &make_quad("s2", "p", "primary-2"), Some("p2"));
        primary.compact().unwrap();
        insert_test_quad(&primary, &make_quad("s3", "p", "primary-3"), Some("p3"));

        // Existing primary-turned-replica has commits 1..=3 and a linked branch referencing gen-0001.
        insert_test_quad(&replica, &make_quad("s1", "p", "local-1"), Some("l1"));
        replica
            .create_branch("feature", &crate::branch::BranchOptions::default())
            .unwrap();
        {
            let b = replica.branch("feature").unwrap();
            insert_test_quad(&b, &make_quad("sb", "p", "branch-only"), Some("b1"));
        }
        insert_test_quad(&replica, &make_quad("s2", "p", "local-2"), Some("l2"));
        insert_test_quad(&replica, &make_quad("s3", "p", "local-3"), Some("l3"));
        replica
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();

        materialize_test_capture(&primary, &stage_dir);

        // Inject a crash right after `CURRENT` switches to `gen-0002`, before finalizing
        // `replication.json` or running `collect_history`.
        let epoch_before = replica.history_epoch();
        assert!(epoch_before.is_stable());
        set_adopt_crash_point(Some("after-switch"));
        let err = replica
            .adopt_generation_with_cut(&stage_dir, Some(3), Some([0xBBu8; 32]))
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
        assert!(
            !replica.history_epoch().is_stable(),
            "incomplete cutover after switch must keep the cascade epoch fence closed"
        );
        assert!(
            !replica.check_history_epoch(epoch_before),
            "prior stable epoch must no longer validate after incomplete cutover"
        );
        drop(replica);

        // Reopen must finalize same-head adoption, keep superseded `gen-0001` excluded from
        // main history reads, AND preserve `gen-0001` on disk so linked branch `feature` opens!
        let recovered = Store::open(&r_dir, opts).unwrap();
        assert_eq!(recovered.head_commit().seq, 3);
        assert_eq!(recovered.replication_file().min_history_generation, Some(2));
        assert_eq!(
            recovered.replication_file().last_hash_bytes().unwrap(),
            Some([0xBBu8; 32])
        );
        assert!(
            r_dir.join("gen-0001").is_dir(),
            "superseded gen-0001 must remain on disk while held by linked branch"
        );
        assert!(matches!(
            recovered.snapshot_at(&At::Commit(1), &Default::default()),
            Err(Error::HistoryGone(_))
        ));
        assert!(matches!(
            recovered.commit_next_bnode(1),
            Err(Error::HistoryGone(_))
        ));

        let branch = recovered
            .branch("feature")
            .expect("linked branch must still open cleanly after post-switch crash recovery");
        let mut buf = Vec::new();
        branch.dump_nquads(&mut buf).unwrap();
        let dumped = String::from_utf8(buf).unwrap();
        assert!(
            dumped.contains("local-1") && dumped.contains("branch-only"),
            "linked branch data must remain intact: {dumped}"
        );
    }

    #[test]
    fn post_promotion_prefork_commit_digests_replay_cleanly() {
        let dir = TempDir::new().unwrap();
        let p1_dir = dir.path().join("primary1");
        let r1_dir = dir.path().join("replica1");
        let r2_dir = dir.path().join("replica2");
        let opts = StoreOptions {
            commit_digests: true,
            ..StoreOptions::default()
        };

        let p1 = Store::open(&p1_dir, opts.clone()).unwrap();
        let u1 = p1.dataset_id();
        materialize_test_capture(&p1, &r1_dir);
        materialize_test_capture(&p1, &r2_dir);

        let r1 = Store::open(&r1_dir, opts.clone()).unwrap();
        let r2 = Store::open(&r2_dir, opts).unwrap();
        for r in [&r1, &r2] {
            r.set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();
        }

        // Write pre-fork commits 1..=4 on original primary P1.
        for seq in 1..=4u64 {
            insert_test_quad(
                &p1,
                &make_quad(&format!("s{seq}"), "p", &format!("v{seq}")),
                Some(&format!("pre-{seq}")),
            );
        }

        let build_envelope =
            |src: &Store, seq: u64, parent_hash: [u8; 32]| -> ReplicationEnvelope {
                let c = src.commit(seq).unwrap();
                let diff = src
                    .diff(
                        &At::Commit(seq - 1),
                        &At::Commit(seq),
                        &DiffOptions::default(),
                    )
                    .unwrap();
                let ann = src.annotation(seq);
                let digest = ann.as_ref().and_then(|a| a.digest);
                assert!(
                    digest.is_some(),
                    "commit {seq} must carry an F06 change digest"
                );
                ReplicationEnvelope::data_commit(
                    src.origin_dataset_id(seq),
                    seq,
                    parent_hash,
                    ReplicatedCommit {
                        commit: c,
                        next_bnode: src.commit_next_bnode(seq).unwrap(),
                        message: ann.as_ref().and_then(|a| a.message.clone()),
                        digest,
                        changes: diff.iter().collect(),
                    },
                )
            };

        // Replicate commits 1..=4 to R1 and only 1..=2 to lagging R2.
        let mut pre_envelopes = Vec::new();
        let mut prev_hash = [0u8; 32];
        for seq in 1..=4u64 {
            let env = build_envelope(&p1, seq, prev_hash);
            prev_hash = env.record_hash;
            pre_envelopes.push(env);
        }
        assert_eq!(r1.apply_replicated_envelopes(&pre_envelopes).unwrap(), 4);
        assert_eq!(
            r2.apply_replicated_envelopes(&pre_envelopes[..2]).unwrap(),
            2
        );

        // Promote R1 at fork_seq = 4, then write post-fork commits 5 and 6 on promoted R1.
        let (u2, entry) = r1.promote().unwrap();
        assert_ne!(u2, u1);
        assert_eq!(entry.id, u1);
        assert_eq!(entry.end, 4);
        insert_test_quad(&r1, &make_quad("s5", "p", "v5"), Some("post-5"));
        insert_test_quad(&r1, &make_quad("s6", "p", "v6"), Some("post-6"));

        // Lagging R2 adopts R1's new identity and lineage while still behind fork_seq.
        r2.adopt_lineage(u2, &r1.lineage()).unwrap();
        assert_eq!(r2.dataset_id(), u2);
        assert_eq!(r2.head_commit().seq, 2);

        // Build replay envelopes 3..=6 from promoted R1: 3..=4 have origin U1, 5..=6 have origin U2.
        let mut catchup_envelopes = Vec::new();
        let mut chain_hash = pre_envelopes[1].record_hash;
        for seq in 3..=6u64 {
            let env = build_envelope(&r1, seq, chain_hash);
            if seq <= 4 {
                assert_eq!(env.dataset_id, u1);
            } else {
                assert_eq!(env.dataset_id, u2);
            }
            chain_hash = env.record_hash;
            catchup_envelopes.push(env);
        }

        // First check that a tampered pre-fork F06 digest is still rejected as Diverged.
        let mut tampered_rc = match &catchup_envelopes[0].variant {
            EnvelopeVariant::DataCommit(rc) => rc.clone(),
            _ => unreachable!(),
        };
        let mut bad_digest = tampered_rc.digest.unwrap();
        bad_digest[0] ^= 0xFF;
        tampered_rc.digest = Some(bad_digest);
        let tampered_env =
            ReplicationEnvelope::data_commit(u1, 3, pre_envelopes[1].record_hash, tampered_rc);
        let err = r2
            .apply_replicated_envelopes(std::slice::from_ref(&tampered_env))
            .expect_err("tampered pre-fork F06 digest must be rejected");
        assert!(matches!(err, Error::Diverged(_)), "got {err:?}");

        // Replay valid pre-fork (3..=4) and post-fork (5..=6) envelopes cleanly.
        assert_eq!(
            r2.apply_replicated_envelopes(&catchup_envelopes).unwrap(),
            6
        );
        assert_eq!(r2.head_commit().seq, 6);
        for seq in 1..=6u64 {
            let expected = r1.annotation(seq).and_then(|a| a.digest);
            let actual = r2.annotation(seq).and_then(|a| a.digest);
            assert!(expected.is_some());
            assert_eq!(
                actual, expected,
                "F06 digest mismatch on replica at commit {seq}"
            );
        }
    }

    #[test]
    fn new_identity_restore_preserves_origin_dataset_id_and_lagging_follower_replay() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("src");
        let restored_dir = dir.path().join("restored");
        let follower_dir = dir.path().join("follower");
        let opts = StoreOptions {
            commit_digests: true,
            ..StoreOptions::default()
        };

        let src = Store::open(&src_dir, opts.clone()).unwrap();
        let id_a = src.dataset_id();
        materialize_test_capture(&src, &follower_dir);
        let follower = Store::open(&follower_dir, opts.clone()).unwrap();
        follower
            .set_role(Role::Replica {
                primary: test_primary_ref(),
            })
            .unwrap();

        insert_test_quad(&src, &make_quad("s1", "p", "v1"), Some("c1"));
        insert_test_quad(&src, &make_quad("s2", "p", "v2"), Some("c2"));

        let build_envelope =
            |store: &Store, seq: u64, parent_hash: [u8; 32]| -> ReplicationEnvelope {
                let c = store.commit(seq).unwrap();
                let diff = store
                    .diff(
                        &At::Commit(seq - 1),
                        &At::Commit(seq),
                        &DiffOptions::default(),
                    )
                    .unwrap();
                let ann = store.annotation(seq);
                ReplicationEnvelope::data_commit(
                    store.origin_dataset_id(seq),
                    seq,
                    parent_hash,
                    ReplicatedCommit {
                        commit: c,
                        next_bnode: store.commit_next_bnode(seq).unwrap(),
                        message: ann.as_ref().and_then(|a| a.message.clone()),
                        digest: ann.as_ref().and_then(|a| a.digest),
                        changes: diff.iter().collect(),
                    },
                )
            };

        // Follower applies commit 1 only, lagging behind the restore cut at seq 2.
        let env1 = build_envelope(&src, 1, [0u8; 32]);
        assert_eq!(
            follower
                .apply_replicated_envelopes(std::slice::from_ref(&env1))
                .unwrap(),
            1
        );

        // Capture source at seq 2 and run legacy new-identity restore (`commit::reidentify`).
        materialize_test_capture(&src, &restored_dir);
        drop(src);
        let id_b = uuid::Uuid::new_v4();
        commit::reidentify(&restored_dir, id_b, ForkedFrom { id: id_a, seq: 2 }).unwrap();

        let restored = Store::open(&restored_dir, opts).unwrap();
        assert_eq!(restored.dataset_id(), id_b);
        assert_eq!(restored.origin_dataset_id(1), id_a);
        assert_eq!(restored.origin_dataset_id(2), id_a);
        insert_test_quad(&restored, &make_quad("s3", "p", "v3"), Some("c3"));
        assert_eq!(restored.origin_dataset_id(3), id_b);

        // Lagging follower adopts the restored lineage and replays pre-restore seq 2 and post-restore seq 3.
        follower.adopt_lineage(id_b, &restored.lineage()).unwrap();
        let env2 = build_envelope(&restored, 2, env1.record_hash);
        assert_eq!(env2.dataset_id, id_a);
        let env3 = build_envelope(&restored, 3, env2.record_hash);
        assert_eq!(env3.dataset_id, id_b);
        assert_eq!(
            follower.apply_replicated_envelopes(&[env2, env3]).unwrap(),
            3
        );
        for seq in 1..=3u64 {
            assert_eq!(
                follower.annotation(seq).and_then(|a| a.digest),
                restored.annotation(seq).and_then(|a| a.digest),
                "F06 digest mismatch after restore replay at commit {seq}"
            );
        }
    }

    /// Commit `n` one-quad transactions, allocating a blank node in every other one so the
    /// historical `next_bnode` counters differ between commits.
    fn commit_bnode_txns(store: &Store, from: usize, n: usize) {
        for i in from..from + n {
            let mut tx = store.write_with(CommitKind::Update, Default::default());
            let s = if i % 2 == 0 {
                tx.new_bnode()
            } else {
                tx.intern(
                    &NamedNode::new(format!("http://example.org/s{i}"))
                        .unwrap()
                        .into(),
                )
                .unwrap()
            };
            let p = tx
                .intern(&NamedNode::new("http://example.org/p").unwrap().into())
                .unwrap();
            let o = tx
                .intern(&Literal::new_simple_literal(format!("v{i}")).into())
                .unwrap();
            tx.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
            tx.commit().unwrap();
        }
    }

    /// Commit one non-bulk transaction of `quads` quads, each with a fresh blank node.
    fn commit_large_txn(store: &Store, quads: usize) {
        let mut tx = store.write_with(CommitKind::Update, Default::default());
        let p = tx
            .intern(&NamedNode::new("http://example.org/big").unwrap().into())
            .unwrap();
        for i in 0..quads {
            let s = tx.new_bnode();
            let o = tx
                .intern(&Literal::new_simple_literal(format!("big-{i}")).into())
                .unwrap();
            tx.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
        }
        tx.commit().unwrap();
    }

    fn live_wal(store: &Store) -> (PathBuf, u64) {
        let dir = store
            .root
            .as_deref()
            .unwrap()
            .join(&store.current.load().generation.name);
        let base = commit::read_gen_commit(&dir)
            .unwrap()
            .map_or(0, |(_, b, _)| b.seq);
        (dir.join("wal.log"), base)
    }

    /// Every commit of `wal_path` the streaming walk returns, in order.
    fn walk_all(wal_path: &Path, base: u64) -> Vec<(u64, u64)> {
        let mut w = wal::WalNextBnodes::open(wal_path, base).unwrap();
        let mut out = Vec::new();
        while let Some(c) = w.next().unwrap() {
            assert_eq!(w.buffer_bytes(), wal::NEXT_BNODES_BUFFER);
            out.push(c);
        }
        out
    }

    /// A transaction far larger than the walk's buffer streams through it: the walk holds
    /// 64 KiB however large a transaction is, verifies every checksum and answers what
    /// the whole-log scan answers, with damage anywhere in the log as well.
    #[test]
    fn next_bnode_walk_streams_large_transactions_through_a_fixed_buffer() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        commit_bnode_txns(&store, 0, 4);
        // 20,000 quads: a transaction of 660,000 bytes, ten times the walk's buffer.
        commit_large_txn(&store, 20_000);
        let big = store.head_commit().seq;
        assert!(!store.commit(big).unwrap().bulk);
        commit_bnode_txns(&store, 4, 4);
        let head = store.head_commit().seq;
        let (wal_path, base) = live_wal(&store);
        let len = std::fs::metadata(&wal_path).unwrap().len();
        assert!(len > 10 * wal::NEXT_BNODES_BUFFER as u64, "{len}");

        let legacy: Vec<_> = (base + 1..=head)
            .map(|s| (s, scan_wal_next_bnode(&wal_path, s).unwrap().unwrap()))
            .collect();
        assert_eq!(walk_all(&wal_path, base), legacy);

        // Through the reader: one walk, no whole-log scan, and only the fixed buffer.
        next_bnode_stats::reset();
        let mut reader = store.commit_next_bnodes();
        let mut walked = Vec::new();
        for s in base + 1..=head {
            walked.push((s, reader.get(s).unwrap()));
        }
        drop(reader);
        let stats = next_bnode_stats::get();
        assert_eq!(walked, legacy);
        assert_eq!(stats.whole_log_scans, 0, "{stats:?}");
        assert_eq!(stats.walks_opened, 1, "{stats:?}");
        assert_eq!(stats.walk_buffer_bytes, wal::NEXT_BNODES_BUFFER as u64);

        // Damage: a byte flipped in each record of the first transactions, and in the
        // large transaction's first, middle and last records and its commit record. The
        // walk answers exactly the commits the scan still answers.
        let bytes = std::fs::read(&wal_path).unwrap();
        let rec = WAL_REC as u64;
        let big_end = walk_all(&wal_path, base)
            .iter()
            .position(|&(s, _)| s == big)
            .unwrap();
        let mut positions: Vec<u64> = (1..12).map(|r| r * rec).collect();
        let mut at = wal::HEADER_BYTES;
        let mut commit_ends = Vec::new();
        for chunk in bytes[wal::HEADER_BYTES as usize..].as_chunks::<WAL_REC>().0 {
            at += rec;
            if chunk[0] == WAL_COMMIT {
                commit_ends.push(at);
            }
        }
        let big_start = commit_ends[big_end - 1];
        let big_commit = commit_ends[big_end] - rec;
        positions.extend([
            big_start,
            big_start + (big_commit - big_start) / rec / 2 * rec,
            big_commit - rec,
            big_commit,
        ]);
        let damaged = dir.path().join("damaged.log");
        for record in positions {
            for byte in [0u64, 1, 9, 26, 30] {
                let mut copy = bytes.clone();
                copy[(record + byte) as usize] ^= 0xff;
                std::fs::write(&damaged, &copy).unwrap();
                let walked: std::collections::BTreeMap<u64, u64> =
                    walk_all(&damaged, base).into_iter().collect();
                for s in base + 1..=head {
                    assert_eq!(
                        walked.get(&s).copied(),
                        scan_wal_next_bnode(&damaged, s).unwrap(),
                        "commit {s} with byte {byte} of the record at {record} flipped"
                    );
                }
            }
        }
        // A torn last transaction ends both readers before it. The live log is
        // preallocated, so the tear is inside the last commit record, not at the file end.
        let last_end = *commit_ends.last().unwrap() as usize;
        std::fs::write(&damaged, &bytes[..last_end - 7]).unwrap();
        let walked = walk_all(&damaged, base);
        assert_eq!(walked, legacy[..legacy.len() - 1]);
        assert_eq!(scan_wal_next_bnode(&damaged, head).unwrap(), None);
    }

    /// Damage to a sealed log's first transaction after a historical read loaded the
    /// generation's sparse index: the index knows where the later commits end, but the
    /// reader still verifies the prefix before it, and gives `HistoryGone` as the
    /// per-commit lookup does.
    #[test]
    fn next_bnode_walk_verifies_the_prefix_a_warm_sealed_index_would_skip() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        // Keep every generation.
        store
            .record_follower("keep-history", 0, 0, None, None, 3_600_000)
            .unwrap();
        commit_bnode_txns(&store, 0, 6);
        store.compact().unwrap();
        commit_bnode_txns(&store, 6, 2);
        let head = store.head_commit().seq;

        // Every commit before damage: both readers agree.
        let legacy: Vec<_> = (1..=head)
            .map(|s| store.commit_next_bnode(s).unwrap())
            .collect();
        let mut reader = store.commit_next_bnodes();
        let walked: Vec<_> = (1..=head).map(|s| reader.get(s).unwrap()).collect();
        drop(reader);
        assert_eq!(walked, legacy);

        // A historical read inside the sealed generation loads its index.
        store
            .diff(&At::Commit(3), &At::Commit(4), &DiffOptions::default())
            .unwrap();
        let (sealed_dir, sealed_end) = {
            let h = store.history.as_ref().unwrap().lock();
            let (&no, entry) = h
                .gens
                .iter()
                .find(|(_, g)| g.base.seq < 4 && 4 <= g.end)
                .expect("a sealed generation covers commit 4");
            let (_, g) = h
                .open
                .iter()
                .find(|(n, _)| *n == no)
                .expect("the historical read opened the generation");
            let ix = g.wal_index.lock();
            let floor = ix.as_ref().expect("a loaded index").floor(3);
            assert_eq!(floor.seq, 3, "the index knows where commit 3 ends");
            assert!(floor.offset > 2 * WAL_REC as u64, "{floor:?}");
            (entry.dir.clone(), entry.end)
        };
        assert!(sealed_end < head);

        // Flip a byte of transaction 1's data record, with the store still open.
        let wal_path = sealed_dir.join("wal.log");
        let mut bytes = std::fs::read(&wal_path).unwrap();
        let at = wal::HEADER_BYTES as usize + 5;
        assert_eq!(bytes[wal::HEADER_BYTES as usize], WAL_INSERT);
        bytes[at] ^= 0xff;
        std::fs::write(&wal_path, &bytes).unwrap();

        // Only the sealed log holds the commits before the live generation's base.
        let (_, live_base) = live_wal(&store);
        let gone = |r: &Result<u64>| matches!(r, Err(Error::HistoryGone(_)));
        for s in 1..live_base.min(sealed_end + 1) {
            assert!(gone(&store.commit_next_bnode(s)), "commit {s}");
        }
        let mut reader = store.commit_next_bnodes();
        assert!(gone(&reader.get(4)), "a fresh lookup of commit 4");
        drop(reader);
        for start in 1..=head {
            let mut reader = store.commit_next_bnodes();
            for s in start..=head {
                let walked = reader.get(s);
                let legacy = store.commit_next_bnode(s);
                assert_eq!(
                    walked.as_ref().map_err(|_| gone(&walked)),
                    legacy.as_ref().map_err(|_| gone(&legacy)),
                    "commit {s} from {start}"
                );
            }
        }
    }
}
