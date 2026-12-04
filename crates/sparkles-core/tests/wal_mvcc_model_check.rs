//! Bounded BFS State-Space Model Checker & Concrete Fault-Injection Suite for
//! WAL Crash-Recovery (Durability, Atomicity, F06 Digest Chain) and MVCC Snapshot
//! Isolation / Compaction GC (Triage 3 Part B — Model Checking Wave 2).
//!
//! Structure:
//! 1. **Part 1 — Bounded BFS Model Checker for WAL Crash-Recovery & Group Commit:**
//!    Exhaustively enumerates header creation, solo/group-commit staging, out-of-order
//!    page-cache flushes across `wal.log`, `delta.vocab`, and `annotations.bin`,
//!    torn frames (partial header, partial data, incomplete commit, missing metadata,
//!    CRC mismatch, group-commit partial batch write), sync fences, manifest/catalog
//!    updates (`commits.bin` lag), and crash + recovery + post-recovery writes.
//!    Also includes a post-sync bit-rot BFS check and negative mutation self-checks
//!    verifying that the model checker catches injected protocol bugs with minimal traces.
//!
//! 2. **Part 2 — Bounded BFS Model Checker for MVCC Snapshot Isolation & Compaction GC:**
//!    Exhaustively interleaves writers, live pinned readers (`Arc<Snapshot>`),
//!    named snapshot pins / holds (`history.json`), multi-phase background compaction
//!    (`Start -> Build -> CatchUp -> Switch`), generation GC (`HistoryState::needed`),
//!    and crashes during compaction, plus negative mutation self-checks.
//!
//! 3. **Part 3 — Concrete `Store` Fault-Injection, WAL Recovery & MVCC Compaction Tests:**
//!    Exercises the real `sparkles_core::store::Store` on disk across exhaustive
//!    byte-by-byte WAL truncation, CRC/header/durable-prefix corruption, group-commit
//!    partial batch writes, cross-file `delta.vocab`/`annotations.bin`/`commits.bin`
//!    desync, compaction failpoint crash images, snapshot-pin GC protection, and
//!    concurrent multi-threaded reader/writer/compaction stress.

use oxrdf::{GraphName, Literal, NamedNode, Quad};
use sparkles_core::annotations::{change_digest, nquads_line};
use sparkles_core::branch::CommitRef;
use sparkles_core::check::{CheckOptions, Status, check};
use sparkles_core::commit::{CommitKind, CommitRange};
use sparkles_core::error::Error;
use sparkles_core::guard::WriteOptions;
use sparkles_core::history::{At, HistoryOptions, Retention};
use sparkles_core::id::Id;
use sparkles_core::managed::OwnerKind;
use sparkles_core::store::{
    CompactOptions, PartialMode, Snapshot, Store, StoreOptions, dump_snapshot,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use tempfile::TempDir;

// ============================================================================
// PART 1: BOUNDED BFS STATE-SPACE MODEL CHECKER — WAL CRASH-RECOVERY & F06
// ============================================================================

mod wal_bfs {
    use super::*;

    /// On-disk state of the WAL header record (byte 0..33).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum HeaderState {
        Missing,
        PartialBytes,
        AllZero,
        Valid,
    }

    /// Disk visibility of an individual transaction frame inside `wal.log`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum FrameDisk {
        /// Only staged in memory; zero bytes reached disk.
        Staged,
        /// Preallocated zero bytes on disk where an unwritten earlier frame sits before a later written page.
        ZeroHole,
        /// Partial data record bytes (non-multiple of 33 bytes).
        PartialData,
        /// Whole data records written, but `WAL_COMMIT` record not yet written.
        DataOnlyNoCommit,
        /// `WAL_COMMIT` record torn mid-record (partial bytes).
        TornCommitBytes,
        /// `WAL_COMMIT` written without v2 metadata tag (sector tear).
        MissingMetadata,
        /// `WAL_COMMIT` written with mismatched CRC (partial/corrupted page).
        BadCrc,
        /// Complete, valid CRC-sealed transaction frame on disk.
        Complete,
    }

    /// A transaction frame in the abstract WAL.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct WalFrame {
        pub seq: u8,
        /// Number of preceding commits that may not have been durable when sealed.
        pub unfenced: u8,
        /// Deterministic payload identifier for commit `seq`.
        pub payload: u8,
        /// Required `delta.vocab` term watermark for this commit.
        pub needs_vocab: u8,
        /// Whether `WAL_FLAG_ANNOTATED` is set (always true when `commit_digests = true`).
        pub annotated: bool,
        /// Current disk visibility in page cache / disk image.
        pub disk: FrameDisk,
        /// True once a sync fence covering this commit has completed.
        pub durable: bool,
    }

    /// Fault-injection mode for negative self-check tests of the model checker.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WalBugInjection {
        /// Faithful model of Sparkles's WAL + group commit + F06 protocol.
        None,
        /// Bug: acknowledge commits BEFORE syncing `wal.log` / `delta.vocab` / `annotations.bin`.
        AckBeforeSync,
        /// Bug: recovery ignores `WAL_FLAG_ANNOTATED` when `annotations.bin` is missing a record.
        IgnoreMissingAnnotation,
        /// Bug: group commit hardcodes `unfenced = 0` on multi-commit fences.
        ZeroUnfencedInGroup,
    }

    /// Bounded abstract state of Sparkles's multi-file WAL storage engine.
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct WalModelState {
        pub header: HeaderState,
        pub header_durable: bool,
        pub frames: Vec<WalFrame>,
        /// `delta.vocab` watermarks: staged in memory, visible in disk image, durable.
        pub vocab_staged: u8,
        pub vocab_disk: u8,
        pub vocab_durable: u8,
        /// `annotations.bin` watermarks (with chained F06 digests): staged, disk, durable.
        pub ann_staged: u8,
        pub ann_disk: u8,
        pub ann_durable: u8,
        /// Trailing torn/incomplete annotation record past `ann_disk`.
        pub ann_torn_tail: bool,
        /// Durable `commits.bin` catalog watermark (can lag behind `ack_seq`).
        pub manifest_seq: u8,
        /// Highest commit sequence acknowledged to clients.
        pub ack_seq: u8,
        /// Next commit sequence to assign.
        pub next_seq: u8,
        /// Whether this trace has already undergone one crash-recovery cycle
        /// (allows verifying post-recovery commits + monotonic sequence + F06 chain).
        pub recovered_once: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub enum WalAction {
        CreateHeader(HeaderState),
        SyncHeader,
        StageCommit { grouped: bool },
        FlushVocab,
        FlushAnnotation,
        WriteAnnotationTornTail,
        WriteWalFrame { idx: usize, disk: FrameDisk },
        SyncFence,
        UpdateManifest,
        CrashAndRecover(CrashCut),
    }

    /// Distinct power-loss cut models applied at any state.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum CrashCut {
        /// Keep all dirty writes currently on disk (including torn frames/headers),
        /// drop purely staged in-memory entries.
        KeepDirtyOnDisk,
        /// Drop all unsynced page-cache writes across every file; keep only durable bytes.
        DropAllUnsynced,
        /// Cross-file reordering: keep dirty WAL writes, drop unsynced `delta.vocab`.
        WalAheadOfVocab,
        /// Cross-file reordering: keep dirty WAL writes, drop unsynced `annotations.bin`.
        WalAheadOfAnnotations,
        /// Cross-file reordering: keep dirty `annotations.bin` + torn tail, drop unsynced WAL.
        AnnotationsAheadOfWal,
    }

    /// Deterministic chained F06 digest matching `change_digest(dataset_id, seq, parent, payload)`.
    pub fn model_f06_digest(seq: u8, parent: u64, payload: u8) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325 ^ 0x5350_4b4c_4630_3601;
        for b in [
            seq,
            payload,
            (parent & 0xff) as u8,
            ((parent >> 8) & 0xff) as u8,
            ((parent >> 16) & 0xff) as u8,
            ((parent >> 24) & 0xff) as u8,
            ((parent >> 32) & 0xff) as u8,
            ((parent >> 40) & 0xff) as u8,
            ((parent >> 48) & 0xff) as u8,
            ((parent >> 56) & 0xff) as u8,
        ] {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    pub fn canonical_payload(seq: u8) -> u8 {
        seq.wrapping_mul(17).wrapping_add(3)
    }

    pub fn canonical_digest_chain(upto: u8) -> Vec<u64> {
        let mut out = Vec::with_capacity(upto as usize);
        let mut prev = 0u64;
        for seq in 1..=upto {
            let d = model_f06_digest(seq, prev, canonical_payload(seq));
            out.push(d);
            prev = d;
        }
        out
    }

    /// Concrete disk image materialized by a power-loss cut.
    #[derive(Clone, Debug)]
    pub struct DiskImage {
        pub header: HeaderState,
        pub frames: Vec<WalFrame>,
        pub vocab_len: u8,
        pub ann_seqs: BTreeSet<u8>,
        pub ann_digests: BTreeMap<u8, u64>,
        pub manifest_seq: u8,
    }

    /// Outcome of Sparkles's recovery algorithm on a `DiskImage`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum RecoveryOutcome {
        Ok {
            head: u8,
            payloads: Vec<u8>,
            digests: Vec<u64>,
            reconciled_manifest: u8,
            truncated_wal: bool,
        },
        Corrupt(String),
    }

    /// Exact abstract counterpart of `Store::wal_torn_from` (`store.rs:12301`).
    /// Returns `true` iff no later checksummed `Complete` commit record proves `seq` durable.
    fn model_wal_torn_from(frames: &[WalFrame], at: usize, seq: u8) -> bool {
        for frame in frames.iter().skip(at + 1) {
            if frame.disk == FrameDisk::Complete {
                let durable = frame.seq.checked_sub(1 + frame.unfenced);
                if durable.is_some_and(|d| d >= seq) {
                    return false;
                }
            }
        }
        true
    }

    /// Materialize the on-disk image left behind by a power-loss `cut` at state `s`.
    pub fn apply_crash_cut(s: &WalModelState, cut: CrashCut) -> DiskImage {
        let header = match cut {
            CrashCut::DropAllUnsynced | CrashCut::AnnotationsAheadOfWal => {
                if s.header_durable {
                    HeaderState::Valid
                } else {
                    HeaderState::Missing
                }
            }
            CrashCut::KeepDirtyOnDisk
            | CrashCut::WalAheadOfVocab
            | CrashCut::WalAheadOfAnnotations => {
                if s.header_durable {
                    HeaderState::Valid
                } else {
                    s.header
                }
            }
        };

        let mut frames: Vec<WalFrame> = Vec::with_capacity(s.frames.len());
        for f in &s.frames {
            if f.durable {
                frames.push(*f);
            } else {
                match cut {
                    CrashCut::DropAllUnsynced | CrashCut::AnnotationsAheadOfWal => {}
                    CrashCut::KeepDirtyOnDisk
                    | CrashCut::WalAheadOfVocab
                    | CrashCut::WalAheadOfAnnotations => {
                        if f.disk == FrameDisk::Staged {
                            // Unwritten slot in preallocated space: all zeros if any later frame wrote past it.
                            let mut hole = *f;
                            hole.disk = FrameDisk::ZeroHole;
                            frames.push(hole);
                        } else {
                            frames.push(*f);
                        }
                    }
                }
            }
        }
        // Trim trailing unwritten zero-holes (preallocated zero tail after last written byte).
        while frames.last().is_some_and(|f| f.disk == FrameDisk::ZeroHole) {
            frames.pop();
        }

        let vocab_len = match cut {
            CrashCut::DropAllUnsynced
            | CrashCut::WalAheadOfVocab
            | CrashCut::AnnotationsAheadOfWal => s.vocab_durable,
            CrashCut::KeepDirtyOnDisk | CrashCut::WalAheadOfAnnotations => s.vocab_disk,
        };

        let ann_count = match cut {
            CrashCut::DropAllUnsynced | CrashCut::WalAheadOfAnnotations => s.ann_durable,
            CrashCut::KeepDirtyOnDisk
            | CrashCut::WalAheadOfVocab
            | CrashCut::AnnotationsAheadOfWal => s.ann_disk,
        };

        let mut ann_seqs = BTreeSet::new();
        let mut ann_digests = BTreeMap::new();
        let mut prev = 0u64;
        for seq in 1..=ann_count {
            let d = model_f06_digest(seq, prev, canonical_payload(seq));
            ann_seqs.insert(seq);
            ann_digests.insert(seq, d);
            prev = d;
        }

        DiskImage {
            header,
            frames,
            vocab_len,
            ann_seqs,
            ann_digests,
            manifest_seq: s.manifest_seq,
        }
    }

    /// Exact model of `Store::open` recovery:
    /// `committed_version_of` -> `replay_wal` -> `wal_torn_from` -> `Catalog::open` -> `Annotations::open`.
    pub fn recover(img: &DiskImage, bug: WalBugInjection) -> RecoveryOutcome {
        // 1. Header check (`committed_version_of` / `version_at_start`).
        match img.header {
            HeaderState::Missing | HeaderState::PartialBytes => {
                // No header => empty log; open removes/recreates wal.log.
                return RecoveryOutcome::Ok {
                    head: 0,
                    payloads: Vec::new(),
                    digests: Vec::new(),
                    reconciled_manifest: 0,
                    truncated_wal: img.header != HeaderState::Missing,
                };
            }
            HeaderState::AllZero => {
                if !img.frames.is_empty() {
                    return RecoveryOutcome::Corrupt(
                        "header record is zeros but trailing records exist".into(),
                    );
                }
                return RecoveryOutcome::Ok {
                    head: 0,
                    payloads: Vec::new(),
                    digests: Vec::new(),
                    reconciled_manifest: 0,
                    truncated_wal: true,
                };
            }
            HeaderState::Valid => {}
        }

        // 2. WAL replay (`replay_wal`).
        let mut head = 0u8;
        let mut payloads = Vec::new();
        let mut truncated_wal = false;
        for (i, frame) in img.frames.iter().enumerate() {
            let expected_seq = head + 1;
            match frame.disk {
                FrameDisk::Staged => unreachable!("staged frames are excluded from disk image"),
                FrameDisk::ZeroHole
                | FrameDisk::PartialData
                | FrameDisk::DataOnlyNoCommit
                | FrameDisk::TornCommitBytes => {
                    // Partial or uncommitted trailing bytes without a complete WAL_COMMIT.
                    if model_wal_torn_from(&img.frames, i, expected_seq) {
                        truncated_wal = true;
                        break;
                    }
                    return RecoveryOutcome::Corrupt(format!(
                        "torn frame at idx {i} (expected seq {expected_seq}) before durable commit"
                    ));
                }
                FrameDisk::MissingMetadata | FrameDisk::BadCrc => {
                    if model_wal_torn_from(&img.frames, i, expected_seq) {
                        truncated_wal = true;
                        break;
                    }
                    return RecoveryOutcome::Corrupt(format!(
                        "corrupt commit record ({:?}) at idx {i} before durable commit",
                        frame.disk
                    ));
                }
                FrameDisk::Complete => {
                    if frame.needs_vocab > img.vocab_len {
                        if model_wal_torn_from(&img.frames, i, expected_seq) {
                            truncated_wal = true;
                            break;
                        }
                        return RecoveryOutcome::Corrupt(format!(
                            "durable commit {} names delta term {} beyond vocab {}",
                            frame.seq, frame.needs_vocab, img.vocab_len
                        ));
                    }
                    if bug != WalBugInjection::IgnoreMissingAnnotation
                        && frame.annotated
                        && !img.ann_seqs.contains(&frame.seq)
                        && model_wal_torn_from(&img.frames, i, expected_seq)
                    {
                        truncated_wal = true;
                        break;
                    }
                    // If `wal_torn_from` was false, the commit was proven durable and its
                    // annotation was lost post-sync: Sparkles warns and keeps the commit.
                    if frame.seq != expected_seq {
                        return RecoveryOutcome::Corrupt(format!(
                            "non-monotonic sequence: commit {} follows {}",
                            frame.seq, head
                        ));
                    }
                    head = frame.seq;
                    payloads.push(frame.payload);
                }
            }
        }

        // 3. `Catalog::open`: drop records > head, then append missing replayed commits through head.
        let retained_manifest = img.manifest_seq.min(head);
        let reconciled_manifest = retained_manifest.max(head);

        // 4. `Annotations::open`: decode records `<= head` and truncate trailing/torn records.
        let mut digests = Vec::with_capacity(head as usize);
        for seq in 1..=head {
            if let Some(&d) = img.ann_digests.get(&seq) {
                digests.push(d);
            }
        }

        RecoveryOutcome::Ok {
            head,
            payloads,
            digests,
            reconciled_manifest,
            truncated_wal,
        }
    }

    /// Check all WAL durability, atomicity, monotonicity, F06 digest chain, and manifest
    /// invariants across EVERY power-loss cut reachable from state `s`.
    fn check_state_invariants(
        s: &WalModelState,
        bug: WalBugInjection,
        crash_images_checked: &mut usize,
    ) -> Result<(), String> {
        // Basic state sanity: ack_seq never exceeds staged next_seq - 1.
        if s.ack_seq >= s.next_seq {
            return Err(format!("ack_seq {} >= next_seq {}", s.ack_seq, s.next_seq));
        }

        let cuts = [
            CrashCut::KeepDirtyOnDisk,
            CrashCut::DropAllUnsynced,
            CrashCut::WalAheadOfVocab,
            CrashCut::WalAheadOfAnnotations,
            CrashCut::AnnotationsAheadOfWal,
        ];

        for cut in cuts {
            *crash_images_checked += 1;
            let img = apply_crash_cut(s, cut);
            match recover(&img, bug) {
                RecoveryOutcome::Corrupt(reason) => {
                    return Err(format!(
                        "power-loss cut {cut:?} produced Corrupt instead of clean recovery: {reason}"
                    ));
                }
                RecoveryOutcome::Ok {
                    head,
                    payloads,
                    digests,
                    reconciled_manifest,
                    ..
                } => {
                    // I1 (Durability): Every acknowledged commit survives crash + recovery.
                    if head < s.ack_seq {
                        return Err(format!(
                            "DURABILITY VIOLATION on {cut:?}: recovered head {head} < ack_seq {}",
                            s.ack_seq
                        ));
                    }

                    // I2 (Atomicity / No Torn Visibility): Never recover past staged commits,
                    // and every recovered commit must have valid complete payload + vocab + annotation.
                    if head >= s.next_seq {
                        return Err(format!(
                            "ATOMICITY VIOLATION on {cut:?}: recovered head {head} >= next_seq {}",
                            s.next_seq
                        ));
                    }
                    if payloads.len() != head as usize {
                        return Err(format!(
                            "ATOMICITY VIOLATION on {cut:?}: payload count {} != head {head}",
                            payloads.len()
                        ));
                    }
                    for (idx, &p) in payloads.iter().enumerate() {
                        let seq = (idx + 1) as u8;
                        if p != canonical_payload(seq) {
                            return Err(format!(
                                "ATOMICITY VIOLATION on {cut:?}: commit {seq} payload {p} != expected {}",
                                canonical_payload(seq)
                            ));
                        }
                    }

                    // I3 & I4 (Monotonic sequence + intact F06 digest chain across recovery).
                    let expected_digests = canonical_digest_chain(head);
                    if digests != expected_digests {
                        return Err(format!(
                            "F06 DIGEST CHAIN VIOLATION on {cut:?}: recovered digests {digests:?} != expected {expected_digests:?} (head={head})"
                        ));
                    }

                    // I5 (Manifest / catalog reconciliation).
                    if reconciled_manifest != head {
                        return Err(format!(
                            "MANIFEST VIOLATION on {cut:?}: reconciled_manifest {reconciled_manifest} != head {head}"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    #[derive(Debug)]
    pub struct BfsReport {
        pub states_explored: usize,
        pub transitions_checked: usize,
        pub crash_images_verified: usize,
        pub max_depth: usize,
    }

    pub struct BfsCounterexample {
        pub violation: String,
        pub trace: Vec<WalAction>,
    }

    fn reconstruct_trace(
        mut state: WalModelState,
        parent: &HashMap<WalModelState, (WalModelState, WalAction)>,
    ) -> Vec<WalAction> {
        let mut trace = Vec::new();
        while let Some((prev, act)) = parent.get(&state) {
            trace.push(act.clone());
            state = prev.clone();
        }
        trace.reverse();
        trace
    }

    /// Run bounded BFS over the WAL state space.
    pub fn run_bfs(
        max_commits: u8,
        max_group: usize,
        bug: WalBugInjection,
    ) -> Result<BfsReport, BfsCounterexample> {
        let init = WalModelState {
            header: HeaderState::Missing,
            header_durable: false,
            frames: Vec::new(),
            vocab_staged: 0,
            vocab_disk: 0,
            vocab_durable: 0,
            ann_staged: 0,
            ann_disk: 0,
            ann_durable: 0,
            ann_torn_tail: false,
            manifest_seq: 0,
            ack_seq: 0,
            next_seq: 1,
            recovered_once: false,
        };

        let mut visited: HashSet<WalModelState> = HashSet::new();
        let mut parent: HashMap<WalModelState, (WalModelState, WalAction)> = HashMap::new();
        let mut queue: VecDeque<(WalModelState, usize)> = VecDeque::new();

        visited.insert(init.clone());
        queue.push_back((init, 0));

        let mut transitions_checked = 0usize;
        let mut crash_images_verified = 0usize;
        let mut max_depth = 0usize;

        while let Some((s, depth)) = queue.pop_front() {
            max_depth = max_depth.max(depth);
            if let Err(violation) = check_state_invariants(&s, bug, &mut crash_images_verified) {
                return Err(BfsCounterexample {
                    violation,
                    trace: reconstruct_trace(s, &parent),
                });
            }

            let mut next_actions: Vec<(WalAction, WalModelState)> = Vec::new();

            // 1. Header creation & sync phase (when header is not yet durable).
            if !s.header_durable {
                match s.header {
                    HeaderState::Missing => {
                        for h in [
                            HeaderState::PartialBytes,
                            HeaderState::AllZero,
                            HeaderState::Valid,
                        ] {
                            let mut n = s.clone();
                            n.header = h;
                            next_actions.push((WalAction::CreateHeader(h), n));
                        }
                    }
                    HeaderState::PartialBytes | HeaderState::AllZero => {
                        // Recovery cleans these up; no commits can stage before valid synced header.
                    }
                    HeaderState::Valid => {
                        let mut n = s.clone();
                        n.header_durable = true;
                        next_actions.push((WalAction::SyncHeader, n));
                    }
                }
            } else {
                // Header is valid & durable.
                let unacked_count = s.frames.iter().filter(|f| !f.durable).count();

                // 2. Stage a new commit (solo or grouped).
                if s.next_seq <= max_commits && unacked_count < max_group {
                    // Solo commit: only when no unacked commits are pending (drained).
                    if unacked_count == 0 {
                        let mut n = s.clone();
                        let seq = n.next_seq;
                        n.frames.push(WalFrame {
                            seq,
                            unfenced: 0,
                            payload: canonical_payload(seq),
                            needs_vocab: seq,
                            annotated: true,
                            disk: FrameDisk::Staged,
                            durable: false,
                        });
                        n.vocab_staged = seq;
                        n.ann_staged = seq;
                        n.next_seq += 1;
                        next_actions.push((WalAction::StageCommit { grouped: false }, n));
                    } else {
                        // Grouped commit joining the active fence.
                        let mut n = s.clone();
                        let seq = n.next_seq;
                        let unfenced = if bug == WalBugInjection::ZeroUnfencedInGroup {
                            0
                        } else {
                            unacked_count as u8
                        };
                        n.frames.push(WalFrame {
                            seq,
                            unfenced,
                            payload: canonical_payload(seq),
                            needs_vocab: seq,
                            annotated: true,
                            disk: FrameDisk::Staged,
                            durable: false,
                        });
                        n.vocab_staged = seq;
                        n.ann_staged = seq;
                        n.next_seq += 1;
                        next_actions.push((WalAction::StageCommit { grouped: true }, n));
                    }
                }

                // 3. Flush `delta.vocab` independently (modeling OS page-cache writeback).
                if s.vocab_disk < s.vocab_staged {
                    let mut n = s.clone();
                    n.vocab_disk += 1;
                    next_actions.push((WalAction::FlushVocab, n));
                }

                // 4. Flush `annotations.bin` independently (or leave a torn tail record).
                if s.ann_disk < s.ann_staged {
                    if !s.ann_torn_tail {
                        let mut n = s.clone();
                        n.ann_torn_tail = true;
                        next_actions.push((WalAction::WriteAnnotationTornTail, n));
                    }
                    let mut n = s.clone();
                    n.ann_disk += 1;
                    n.ann_torn_tail = false;
                    next_actions.push((WalAction::FlushAnnotation, n));
                }

                // 5. Write any unsynced WAL frame to disk in torn or complete form.
                // Allows out-of-order writes within a group-commit fence!
                for (idx, f) in s.frames.iter().enumerate() {
                    if f.durable || f.disk == FrameDisk::Complete {
                        continue;
                    }
                    let targets: &[FrameDisk] = match f.disk {
                        FrameDisk::Staged => &[
                            FrameDisk::PartialData,
                            FrameDisk::DataOnlyNoCommit,
                            FrameDisk::TornCommitBytes,
                            FrameDisk::MissingMetadata,
                            FrameDisk::BadCrc,
                            FrameDisk::Complete,
                        ],
                        _ => &[FrameDisk::Complete],
                    };
                    for &d in targets {
                        let mut n = s.clone();
                        n.frames[idx].disk = d;
                        next_actions.push((WalAction::WriteWalFrame { idx, disk: d }, n));
                    }
                }

                // 6. Sync fence: persists WAL + delta.vocab + annotations.bin and acknowledges!
                let all_complete = !s.frames.is_empty()
                    && unacked_count > 0
                    && s.frames.iter().all(|f| f.disk == FrameDisk::Complete)
                    && s.vocab_disk == s.vocab_staged
                    && s.ann_disk == s.ann_staged
                    && !s.ann_torn_tail;
                if all_complete {
                    let mut n = s.clone();
                    for f in &mut n.frames {
                        f.durable = true;
                    }
                    n.vocab_durable = n.vocab_staged;
                    n.ann_durable = n.ann_staged;
                    n.ack_seq = n.next_seq - 1;
                    next_actions.push((WalAction::SyncFence, n));
                } else if bug == WalBugInjection::AckBeforeSync && unacked_count > 0 {
                    // Injected bug: acknowledge before sync completes!
                    let mut n = s.clone();
                    n.ack_seq = n.next_seq - 1;
                    next_actions.push((WalAction::SyncFence, n));
                }

                // 7. Update `commits.bin` manifest independently after ack (post-commit manifest lag).
                if s.manifest_seq < s.ack_seq {
                    let mut n = s.clone();
                    n.manifest_seq = n.ack_seq;
                    next_actions.push((WalAction::UpdateManifest, n));
                }
            }

            // 8. Explicit crash + recovery transition (once per trace) so we also explore
            // post-recovery commits, monotonicity, and F06 chain continuation!
            if !s.recovered_once && (s.header != HeaderState::Missing || !s.frames.is_empty()) {
                for cut in [
                    CrashCut::KeepDirtyOnDisk,
                    CrashCut::DropAllUnsynced,
                    CrashCut::WalAheadOfVocab,
                    CrashCut::WalAheadOfAnnotations,
                ] {
                    let img = apply_crash_cut(&s, cut);
                    if let RecoveryOutcome::Ok {
                        head,
                        reconciled_manifest,
                        ..
                    } = recover(&img, bug)
                    {
                        let mut recovered_frames = Vec::with_capacity(head as usize);
                        for seq in 1..=head {
                            recovered_frames.push(WalFrame {
                                seq,
                                unfenced: 0,
                                payload: canonical_payload(seq),
                                needs_vocab: seq,
                                annotated: true,
                                disk: FrameDisk::Complete,
                                durable: true,
                            });
                        }
                        let n = WalModelState {
                            header: HeaderState::Valid,
                            header_durable: true,
                            frames: recovered_frames,
                            vocab_staged: head,
                            vocab_disk: head,
                            vocab_durable: head,
                            ann_staged: head,
                            ann_disk: head,
                            ann_durable: head,
                            ann_torn_tail: false,
                            manifest_seq: reconciled_manifest,
                            ack_seq: head,
                            next_seq: head + 1,
                            recovered_once: true,
                        };
                        next_actions.push((WalAction::CrashAndRecover(cut), n));
                    }
                }
            }

            for (act, next) in next_actions {
                transitions_checked += 1;
                if visited.insert(next.clone()) {
                    parent.insert(next.clone(), (s.clone(), act));
                    queue.push_back((next, depth + 1));
                }
            }
        }

        Ok(BfsReport {
            states_explored: visited.len(),
            transitions_checked,
            crash_images_verified,
            max_depth,
        })
    }

    /// Exhaustive BFS/enumeration over all fence groupings of `1..=max_commits` verifying
    /// `wal_torn_from` classifies every damage point strictly according to durability evidence:
    /// - Damage to a commit proven durable by a later intact commit (`s - 1 - unfenced >= seq`)
    ///   MUST return `RecoveryOutcome::Corrupt` (never silently truncate durable history).
    /// - Damage strictly within the final unsynced fence MUST recover cleanly as a torn tail.
    pub fn check_durable_vs_unsynced_classification(max_commits: u8) -> (usize, usize) {
        let mut cases_checked = 0usize;
        let mut corrupt_refusals = 0usize;

        // Enumerate all bitmasks of fence boundaries between commits 1..=n.
        // Bit k set => a sync fence completed right after commit k+1.
        for n in 1..=max_commits {
            let fence_masks = 1usize << (n - 1);
            for mask in 0..fence_masks {
                let mut frames = Vec::with_capacity(n as usize);
                let mut last_durable = 0u8;
                for seq in 1..=n {
                    let unfenced = seq - 1 - last_durable;
                    frames.push(WalFrame {
                        seq,
                        unfenced,
                        payload: canonical_payload(seq),
                        needs_vocab: seq,
                        annotated: true,
                        disk: FrameDisk::Complete,
                        durable: true,
                    });
                    if seq < n && ((mask >> (seq - 1)) & 1) == 1 {
                        last_durable = seq;
                    }
                }

                // Inject every single damage mode at every frame index 0..n.
                for damage_idx in 0..n as usize {
                    for damage in [
                        FrameDisk::PartialData,
                        FrameDisk::DataOnlyNoCommit,
                        FrameDisk::TornCommitBytes,
                        FrameDisk::MissingMetadata,
                        FrameDisk::BadCrc,
                    ] {
                        cases_checked += 1;
                        let mut mutated = frames.clone();
                        mutated[damage_idx].disk = damage;
                        let damaged_seq = (damage_idx + 1) as u8;
                        let proven_durable_by_later = mutated[damage_idx + 1..].iter().any(|f| {
                            f.disk == FrameDisk::Complete
                                && f.seq
                                    .checked_sub(1 + f.unfenced)
                                    .is_some_and(|d| d >= damaged_seq)
                        });
                        let mut ann_seqs = BTreeSet::new();
                        let mut ann_digests = BTreeMap::new();
                        let mut prev = 0u64;
                        for seq in 1..=n {
                            let d = model_f06_digest(seq, prev, canonical_payload(seq));
                            ann_seqs.insert(seq);
                            ann_digests.insert(seq, d);
                            prev = d;
                        }
                        let img = DiskImage {
                            header: HeaderState::Valid,
                            frames: mutated,
                            vocab_len: n,
                            ann_seqs,
                            ann_digests,
                            manifest_seq: n,
                        };
                        match recover(&img, WalBugInjection::None) {
                            RecoveryOutcome::Corrupt(_) => {
                                assert!(
                                    proven_durable_by_later,
                                    "false Corrupt on unsynced damage: n={n} mask={mask:#b} idx={damage_idx} damage={damage:?}"
                                );
                                corrupt_refusals += 1;
                            }
                            RecoveryOutcome::Ok { head, .. } => {
                                assert!(
                                    !proven_durable_by_later,
                                    "SILENT TRUNCATION of proven-durable commit: n={n} mask={mask:#b} idx={damage_idx} damage={damage:?} head={head}"
                                );
                                assert_eq!(head, damaged_seq - 1);
                            }
                        }
                    }
                }
            }
        }
        (cases_checked, corrupt_refusals)
    }
}

#[test]
fn bfs_wal_crash_recovery_solo_and_group_commit_invariants() {
    // Run 1: 2-commit group fences, up to 3 commits (exhaustive header + torn + cross-file + post-recovery).
    let r1 = wal_bfs::run_bfs(3, 2, wal_bfs::WalBugInjection::None).unwrap_or_else(|ce| {
        panic!(
            "WAL BFS (commits=3, group=2) found counterexample:\n  violation: {}\n  trace ({} steps): {:#?}",
            ce.violation,
            ce.trace.len(),
            ce.trace
        );
    });
    assert!(
        r1.states_explored >= 1_000,
        "expected substantial WAL state space, got {}",
        r1.states_explored
    );
    assert!(r1.crash_images_verified >= 5_000);

    // Run 2: 3-commit group fences (exercises unfenced = 0, 1, 2 and mid-group partial writes).
    let r2 = wal_bfs::run_bfs(3, 3, wal_bfs::WalBugInjection::None).unwrap_or_else(|ce| {
        panic!(
            "WAL BFS (commits=3, group=3) found counterexample:\n  violation: {}\n  trace ({} steps): {:#?}",
            ce.violation,
            ce.trace.len(),
            ce.trace
        );
    });
    assert!(r2.states_explored >= 2_000);

    // Run 3: Exhaustive durable-vs-unsynced classification across all fence groupings up to 5 commits.
    let (cases, refusals) = wal_bfs::check_durable_vs_unsynced_classification(5);
    assert!(cases >= 500 && refusals > 0);

    eprintln!(
        "[WAL BFS] run1: {} states, {} transitions, {} crash images, depth {}; \
         run2(group=3): {} states, {} transitions, {} crash images, depth {}; \
         durable-vs-torn sweep: {} cases ({} corrupt refusals)",
        r1.states_explored,
        r1.transitions_checked,
        r1.crash_images_verified,
        r1.max_depth,
        r2.states_explored,
        r2.transitions_checked,
        r2.crash_images_verified,
        r2.max_depth,
        cases,
        refusals
    );
}

#[test]
fn bfs_wal_model_checker_catches_injected_protocol_bugs() {
    // Bug 1: Acknowledging before sync MUST violate Durability.
    let ce1 = wal_bfs::run_bfs(2, 2, wal_bfs::WalBugInjection::AckBeforeSync)
        .expect_err("model checker must catch AckBeforeSync");
    assert!(
        ce1.violation.contains("DURABILITY VIOLATION"),
        "unexpected violation: {}",
        ce1.violation
    );

    // Bug 2: Ignoring WAL_FLAG_ANNOTATED MUST violate F06 digest chain on WalAheadOfAnnotations cut.
    let ce2 = wal_bfs::run_bfs(2, 2, wal_bfs::WalBugInjection::IgnoreMissingAnnotation)
        .expect_err("model checker must catch IgnoreMissingAnnotation");
    assert!(
        ce2.violation.contains("F06 DIGEST CHAIN VIOLATION"),
        "unexpected violation: {}",
        ce2.violation
    );

    // Bug 3: Hardcoding unfenced = 0 in a multi-commit group fence MUST trigger false Corrupt
    // on an out-of-order group-commit partial write!
    let ce3 = wal_bfs::run_bfs(2, 2, wal_bfs::WalBugInjection::ZeroUnfencedInGroup)
        .expect_err("model checker must catch ZeroUnfencedInGroup");
    assert!(
        ce3.violation.contains("Corrupt instead of clean recovery"),
        "unexpected violation: {}",
        ce3.violation
    );
}

// ============================================================================
// PART 2: BOUNDED BFS STATE-SPACE MODEL CHECKER — MVCC & COMPACTION GC
// ============================================================================

mod mvcc_bfs {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum GenStatus {
        Building,
        Current,
        Retained,
        Deleting,
        Deleted,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct GenState {
        pub id: u8,
        pub base_seq: u8,
        /// Frozen `end` commit once retired/retained; for `Current`, `head_seq` applies.
        pub end_seq: u8,
        /// Logical quad bitmask materialized into this generation's immutable base index.
        pub base_quads: u8,
        /// Highest commit sequence present in this generation's WAL.
        pub wal_end: u8,
        pub status: GenStatus,
        /// Open in-memory `Arc<Snapshot>` / FD references (POSIX unlinked-but-open semantics).
        pub live_refs: u8,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum CompactPhase {
        Started,
        Built,
        CaughtUp,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct CompactionJob {
        pub phase: CompactPhase,
        pub new_gen_id: u8,
        pub base_seq: u8,
        pub caught_up_seq: u8,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct LiveReader {
        pub pinned_seq: u8,
        pub gen_id: u8,
        pub expected_quads: u8,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MvccBugInjection {
        /// Faithful model of Sparkles's MVCC snapshot pinning + `HistoryState::needed` GC.
        None,
        /// Bug: compaction GC ignores named snapshot pins and reclaims pinned generations.
        GcIgnoresNamedPins,
        /// Bug: compaction switch forgets to drain trailing `Tap` commits made during build.
        SwitchDropsTapCommits,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct MvccModelState {
        pub head_seq: u8,
        pub current_gen: u8,
        pub gens: Vec<GenState>,
        pub compaction: Option<CompactionJob>,
        pub live_readers: Vec<LiveReader>,
        /// Sorted deduplicated list of commit sequences pinned by named snapshots / source holds.
        pub named_pins: Vec<u8>,
        pub retention_keep_commits: u8,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub enum MvccAction {
        WriterCommit,
        ReaderPinLive,
        ReaderDrop(usize),
        CreateNamedPin,
        DeleteNamedPin(usize),
        CompactStart,
        CompactBuild,
        CompactCatchUp,
        CompactSwitch,
        RunGc,
        CrashAbortCompaction,
    }

    /// Deterministic logical quad bitmask at commit `seq` (commits 0..=7):
    /// commit 0 = empty (0); commit c inserts bit (c-1) and deletes bit (c-3) if c >= 3.
    pub fn logical_quads_at(seq: u8) -> u8 {
        let mut mask = 0u8;
        for c in 1..=seq {
            mask |= 1u8 << (c - 1);
            if c >= 3 {
                mask &= !(1u8 << (c - 3));
            }
        }
        mask
    }

    /// Reconstruct logical quad bitmask at `seq` from generation `g` (base + WAL replay).
    fn reconstruct_from_gen(g: &GenState, seq: u8) -> Result<u8, String> {
        if seq < g.base_seq || seq > g.wal_end {
            return Err(format!(
                "gen {} (base={}, wal_end={}) cannot reconstruct commit {}",
                g.id, g.base_seq, g.wal_end, seq
            ));
        }
        let mut mask = g.base_quads;
        for c in (g.base_seq + 1)..=seq {
            mask |= 1u8 << (c - 1);
            if c >= 3 {
                mask &= !(1u8 << (c - 3));
            }
        }
        Ok(mask)
    }

    /// Exact mirror of `HistoryState::owner` (`history.rs:1085`): newest on-disk non-deleted
    /// generation (`Current | Retained`) whose range covers `seq`.
    fn history_owner(s: &MvccModelState, seq: u8) -> Option<usize> {
        for (idx, g) in s.gens.iter().enumerate().rev() {
            if !matches!(g.status, GenStatus::Current | GenStatus::Retained) {
                continue;
            }
            let end = if g.id == s.current_gen {
                s.head_seq
            } else {
                g.end_seq
            };
            if g.base_seq <= seq && seq <= end {
                return Some(idx);
            }
        }
        None
    }

    fn fully_covered(lo: u8, hi: u8, covered: &[(u8, u8)]) -> bool {
        let mut segs: Vec<(u8, u8)> = covered
            .iter()
            .copied()
            .filter(|&(a, b)| b >= lo && a <= hi)
            .collect();
        segs.sort_unstable();
        let mut cur = lo;
        for (a, b) in segs {
            if a > cur {
                return false;
            }
            if b >= hi {
                return true;
            }
            cur = cur.max(b + 1);
        }
        false
    }

    /// Exact mirror of `HistoryState::needed` (`history.rs:1227-1276`).
    fn history_needed(s: &MvccModelState, bug: MvccBugInjection) -> BTreeSet<u8> {
        let mut protected: Vec<(u8, u8)> = Vec::new();
        if bug != MvccBugInjection::GcIgnoresNamedPins {
            for &pin in &s.named_pins {
                protected.push((pin, pin));
            }
        }
        if s.retention_keep_commits > 0 {
            let floor = s
                .head_seq
                .saturating_sub(s.retention_keep_commits.saturating_sub(1));
            protected.push((floor, s.head_seq));
        }

        let mut covered: Vec<(u8, u8)> = Vec::new();
        for g in &s.gens {
            if g.id == s.current_gen && g.status == GenStatus::Current {
                covered.push((g.base_seq, s.head_seq));
            }
        }

        let mut needed = BTreeSet::new();
        needed.insert(s.current_gen);
        for g in s.gens.iter().rev() {
            if g.status != GenStatus::Retained || g.id == s.current_gen {
                continue;
            }
            let b = g.base_seq;
            let e = g.end_seq;
            let mut hold = false;
            for &(pb, pe) in &protected {
                let lo = pb.max(b);
                let hi = pe.min(e);
                if lo <= hi && !fully_covered(lo, hi, &covered) {
                    hold = true;
                    break;
                }
            }
            if hold {
                needed.insert(g.id);
                covered.push((b, e));
            }
        }
        needed
    }

    /// Verify all MVCC snapshot isolation, compaction equivalence, and GC safety invariants.
    fn check_mvcc_invariants(s: &MvccModelState) -> Result<(), String> {
        // M4: Current generation must be `Current`, never `Building`/`Deleting`/`Deleted`.
        let cur = s
            .gens
            .iter()
            .find(|g| g.id == s.current_gen)
            .ok_or_else(|| format!("current_gen {} missing", s.current_gen))?;
        if cur.status != GenStatus::Current {
            return Err(format!(
                "CURRENT VISIBILITY VIOLATION: current_gen {} has status {:?}",
                cur.id, cur.status
            ));
        }

        // M3 (Head / Post-Compaction Equivalence): current generation reconstructs exact head.
        let head_quads = reconstruct_from_gen(cur, s.head_seq)
            .map_err(|e| format!("POST-COMPACTION EQUIVALENCE VIOLATION: {e}"))?;
        let expected_head = logical_quads_at(s.head_seq);
        if head_quads != expected_head {
            return Err(format!(
                "POST-COMPACTION EQUIVALENCE VIOLATION: gen {} head {} has quads {head_quads:#010b} != expected {expected_head:#010b}",
                cur.id, s.head_seq
            ));
        }

        // M1 (Snapshot Isolation): Every active live reader observes exact pinned snapshot
        // and never sees a `Building` generation or future/partial commits.
        let mut expected_refs: BTreeMap<u8, u8> = BTreeMap::new();
        for (r_idx, r) in s.live_readers.iter().enumerate() {
            *expected_refs.entry(r.gen_id).or_default() += 1;
            let g = s
                .gens
                .iter()
                .find(|g| g.id == r.gen_id)
                .ok_or_else(|| format!("reader {r_idx} pinned missing gen {}", r.gen_id))?;
            if g.status == GenStatus::Building {
                return Err(format!(
                    "BUILDING VISIBILITY VIOLATION: reader {r_idx} pinned Building gen {}",
                    g.id
                ));
            }
            // Note: even if g.status == Deleted on disk, POSIX open FD / mmap (`Arc<Generation>`)
            // keeps `g` readable while `live_refs > 0`!
            let observed = reconstruct_from_gen(g, r.pinned_seq)
                .map_err(|e| format!("SNAPSHOT ISOLATION VIOLATION (reader {r_idx}): {e}"))?;
            let canonical = logical_quads_at(r.pinned_seq);
            if observed != r.expected_quads || observed != canonical {
                return Err(format!(
                    "SNAPSHOT ISOLATION VIOLATION: reader {r_idx} at seq {} saw {observed:#010b}, expected {canonical:#010b}",
                    r.pinned_seq
                ));
            }
        }
        for g in &s.gens {
            let want = expected_refs.get(&g.id).copied().unwrap_or(0);
            if g.live_refs != want {
                return Err(format!(
                    "REFCOUNT MISMATCH: gen {} has live_refs={} != {want}",
                    g.id, g.live_refs
                ));
            }
        }

        // M2 (Pin-Reachability & GC Safety): Every named snapshot pin MUST resolve to an
        // intact on-disk (`Current | Retained`) generation whose reconstruction matches identically.
        for &pin_seq in &s.named_pins {
            let Some(owner_idx) = history_owner(s, pin_seq) else {
                return Err(format!(
                    "GC PIN-SAFETY VIOLATION: named pin at commit {pin_seq} lost its backing generation!"
                ));
            };
            let g = &s.gens[owner_idx];
            if !matches!(g.status, GenStatus::Current | GenStatus::Retained) {
                return Err(format!(
                    "GC PIN-SAFETY VIOLATION: pin {pin_seq} resolved to {:?} gen {}",
                    g.status, g.id
                ));
            }
            let observed = reconstruct_from_gen(g, pin_seq)
                .map_err(|e| format!("HISTORICAL READ VIOLATION (pin {pin_seq}): {e}"))?;
            let canonical = logical_quads_at(pin_seq);
            if observed != canonical {
                return Err(format!(
                    "HISTORICAL READ VIOLATION: pin {pin_seq} on gen {} saw {observed:#010b} != {canonical:#010b}",
                    g.id
                ));
            }
        }

        // Retention-window reachability check (every commit in the retention window is readable).
        if s.retention_keep_commits > 0 {
            let floor = s
                .head_seq
                .saturating_sub(s.retention_keep_commits.saturating_sub(1));
            for seq in floor..=s.head_seq {
                let Some(owner_idx) = history_owner(s, seq) else {
                    return Err(format!(
                        "RETENTION WINDOW VIOLATION: commit {seq} in window [{floor}..={}] has no backing generation",
                        s.head_seq
                    ));
                };
                let observed = reconstruct_from_gen(&s.gens[owner_idx], seq)
                    .map_err(|e| format!("RETENTION READ VIOLATION: {e}"))?;
                if observed != logical_quads_at(seq) {
                    return Err(format!("RETENTION READ MISMATCH at commit {seq}"));
                }
            }
        }

        // M5: Exactly one generation has status `Current`.
        let current_count = s
            .gens
            .iter()
            .filter(|g| g.status == GenStatus::Current)
            .count();
        if current_count != 1 {
            return Err(format!(
                "expected 1 Current generation, found {current_count}"
            ));
        }

        Ok(())
    }

    #[derive(Debug)]
    pub struct MvccBfsReport {
        pub states_explored: usize,
        pub transitions_checked: usize,
        pub gc_reclamations: usize,
        pub compaction_switches: usize,
        pub max_depth: usize,
    }

    pub struct MvccCounterexample {
        pub violation: String,
        pub trace: Vec<MvccAction>,
    }

    fn reconstruct_trace(
        mut state: MvccModelState,
        parent: &HashMap<MvccModelState, (MvccModelState, MvccAction)>,
    ) -> Vec<MvccAction> {
        let mut trace = Vec::new();
        while let Some((prev, act)) = parent.get(&state) {
            trace.push(act.clone());
            state = prev.clone();
        }
        trace.reverse();
        trace
    }

    pub fn run_bfs(
        max_commits: u8,
        max_gens: usize,
        max_readers: usize,
        max_pins: usize,
        retention_keep_commits: u8,
        bug: MvccBugInjection,
    ) -> Result<MvccBfsReport, MvccCounterexample> {
        let init = MvccModelState {
            head_seq: 0,
            current_gen: 1,
            gens: vec![GenState {
                id: 1,
                base_seq: 0,
                end_seq: 0,
                base_quads: logical_quads_at(0),
                wal_end: 0,
                status: GenStatus::Current,
                live_refs: 0,
            }],
            compaction: None,
            live_readers: Vec::new(),
            named_pins: Vec::new(),
            retention_keep_commits,
        };

        let mut visited: HashSet<MvccModelState> = HashSet::new();
        let mut parent: HashMap<MvccModelState, (MvccModelState, MvccAction)> = HashMap::new();
        let mut queue: VecDeque<(MvccModelState, usize)> = VecDeque::new();

        visited.insert(init.clone());
        queue.push_back((init, 0));

        let mut transitions_checked = 0usize;
        let mut gc_reclamations = 0usize;
        let mut compaction_switches = 0usize;
        let mut max_depth = 0usize;

        while let Some((s, depth)) = queue.pop_front() {
            max_depth = max_depth.max(depth);
            if let Err(violation) = check_mvcc_invariants(&s) {
                return Err(MvccCounterexample {
                    violation,
                    trace: reconstruct_trace(s, &parent),
                });
            }

            let mut next_actions: Vec<(MvccAction, MvccModelState)> = Vec::new();

            // 1. WriterCommit: advance head on current_gen (interleaves freely with compaction & readers).
            if s.head_seq < max_commits {
                let mut n = s.clone();
                n.head_seq += 1;
                if let Some(cur) = n.gens.iter_mut().find(|g| g.id == n.current_gen) {
                    cur.wal_end = n.head_seq;
                    cur.end_seq = n.head_seq;
                }
                next_actions.push((MvccAction::WriterCommit, n));
            }

            // 2. ReaderPinLive: pin current live snapshot (can read across writes & compactions).
            if s.live_readers.len() < max_readers {
                let mut n = s.clone();
                let pinned = LiveReader {
                    pinned_seq: n.head_seq,
                    gen_id: n.current_gen,
                    expected_quads: logical_quads_at(n.head_seq),
                };
                if let Some(cur) = n.gens.iter_mut().find(|g| g.id == n.current_gen) {
                    cur.live_refs += 1;
                }
                n.live_readers.push(pinned);
                // Canonicalize reader order to reduce symmetric state-space explosion.
                n.live_readers
                    .sort_by_key(|r| (r.gen_id, r.pinned_seq, r.expected_quads));
                next_actions.push((MvccAction::ReaderPinLive, n));
            }

            // 3. ReaderDrop(idx): verify & drop a live pinned snapshot.
            for idx in 0..s.live_readers.len() {
                let mut n = s.clone();
                let dropped = n.live_readers.remove(idx);
                if let Some(g) = n.gens.iter_mut().find(|g| g.id == dropped.gen_id) {
                    g.live_refs -= 1;
                }
                next_actions.push((MvccAction::ReaderDrop(idx), n));
            }

            // 4. CreateNamedPin: pin current head in `history.json`.
            if s.named_pins.len() < max_pins && !s.named_pins.contains(&s.head_seq) {
                let mut n = s.clone();
                n.named_pins.push(n.head_seq);
                n.named_pins.sort_unstable();
                next_actions.push((MvccAction::CreateNamedPin, n));
            }

            // 5. DeleteNamedPin(idx): remove a named pin (enables later GC reclamation).
            for idx in 0..s.named_pins.len() {
                let mut n = s.clone();
                n.named_pins.remove(idx);
                next_actions.push((MvccAction::DeleteNamedPin(idx), n));
            }

            // 6. Multi-step Background Compaction:
            match s.compaction {
                None => {
                    // Start compaction if we haven't hit max_gens and current gen has delta WAL.
                    let cur = s.gens.iter().find(|g| g.id == s.current_gen).unwrap();
                    if s.gens.len() < max_gens && cur.wal_end > cur.base_seq {
                        let mut n = s.clone();
                        let new_id = (n.gens.len() + 1) as u8;
                        n.gens.push(GenState {
                            id: new_id,
                            base_seq: n.head_seq,
                            end_seq: n.head_seq,
                            base_quads: logical_quads_at(n.head_seq),
                            wal_end: n.head_seq,
                            status: GenStatus::Building,
                            live_refs: 0,
                        });
                        n.compaction = Some(CompactionJob {
                            phase: CompactPhase::Started,
                            new_gen_id: new_id,
                            base_seq: n.head_seq,
                            caught_up_seq: n.head_seq,
                        });
                        next_actions.push((MvccAction::CompactStart, n));
                    }
                }
                Some(job) => {
                    match job.phase {
                        CompactPhase::Started => {
                            let mut n = s.clone();
                            n.compaction.as_mut().unwrap().phase = CompactPhase::Built;
                            next_actions.push((MvccAction::CompactBuild, n));
                        }
                        CompactPhase::Built => {
                            let mut n = s.clone();
                            let head = n.head_seq;
                            let j = n.compaction.as_mut().unwrap();
                            j.phase = CompactPhase::CaughtUp;
                            j.caught_up_seq = head;
                            if let Some(ng) = n.gens.iter_mut().find(|g| g.id == j.new_gen_id) {
                                ng.wal_end = head;
                                ng.end_seq = head;
                            }
                            next_actions.push((MvccAction::CompactCatchUp, n));
                        }
                        CompactPhase::CaughtUp => {
                            let mut n = s.clone();
                            let old_id = n.current_gen;
                            let head = n.head_seq;
                            let new_id = job.new_gen_id;
                            // Final tap drain under writer lock (unless bug is injected).
                            let final_wal_end = if bug == MvccBugInjection::SwitchDropsTapCommits {
                                job.caught_up_seq
                            } else {
                                head
                            };
                            if let Some(old_g) = n.gens.iter_mut().find(|g| g.id == old_id) {
                                old_g.status = GenStatus::Retained;
                                old_g.end_seq = head;
                            }
                            if let Some(new_g) = n.gens.iter_mut().find(|g| g.id == new_id) {
                                new_g.status = GenStatus::Current;
                                new_g.wal_end = final_wal_end;
                                new_g.end_seq = head;
                            }
                            n.current_gen = new_id;
                            n.compaction = None;
                            compaction_switches += 1;
                            next_actions.push((MvccAction::CompactSwitch, n));
                        }
                    }

                    // Crash / abort compaction before `CURRENT` switch: discard Building gen.
                    let mut aborted = s.clone();
                    if let Some(pos) = aborted.gens.iter().position(|g| g.id == job.new_gen_id) {
                        aborted.gens.remove(pos);
                    }
                    aborted.compaction = None;
                    next_actions.push((MvccAction::CrashAbortCompaction, aborted));
                }
            }

            // 7. RunGc: retire any unneeded `Retained` generation (`Retained -> Deleting -> Deleted`).
            let has_retireable = {
                let needed = history_needed(&s, bug);
                s.gens.iter().any(|g| {
                    (g.status == GenStatus::Retained && !needed.contains(&g.id))
                        || g.status == GenStatus::Deleting
                })
            };
            if has_retireable {
                let mut n = s.clone();
                let needed = history_needed(&n, bug);
                for g in &mut n.gens {
                    match g.status {
                        GenStatus::Retained if !needed.contains(&g.id) => {
                            g.status = GenStatus::Deleting;
                        }
                        GenStatus::Deleting => {
                            g.status = GenStatus::Deleted;
                            gc_reclamations += 1;
                        }
                        _ => {}
                    }
                }
                next_actions.push((MvccAction::RunGc, n));
            }

            for (act, next) in next_actions {
                transitions_checked += 1;
                if visited.insert(next.clone()) {
                    parent.insert(next.clone(), (s.clone(), act));
                    queue.push_back((next, depth + 1));
                }
            }
        }

        Ok(MvccBfsReport {
            states_explored: visited.len(),
            transitions_checked,
            gc_reclamations,
            compaction_switches,
            max_depth,
        })
    }
}

#[test]
fn bfs_mvcc_snapshot_isolation_and_compaction_gc_invariants() {
    // Run 1: Retention off (only named pins & live readers hold old generations).
    let r_no_ret = mvcc_bfs::run_bfs(4, 3, 2, 2, 0, mvcc_bfs::MvccBugInjection::None)
        .unwrap_or_else(|ce| {
            panic!(
                "MVCC BFS (retention=0) found counterexample:\n  violation: {}\n  trace ({} steps): {:#?}",
                ce.violation,
                ce.trace.len(),
                ce.trace
            );
        });
    assert!(r_no_ret.states_explored >= 1_000);
    assert!(r_no_ret.compaction_switches > 0);
    assert!(r_no_ret.gc_reclamations > 0);

    // Run 2: Retention window active (`keep_commits = 2`) alongside named pins & live readers.
    let r_ret = mvcc_bfs::run_bfs(4, 3, 2, 1, 2, mvcc_bfs::MvccBugInjection::None).unwrap_or_else(
        |ce| {
            panic!(
                "MVCC BFS (retention=2) found counterexample:\n  violation: {}\n  trace ({} steps): {:#?}",
                ce.violation,
                ce.trace.len(),
                ce.trace
            );
        },
    );
    assert!(r_ret.states_explored >= 1_000);
    assert!(r_ret.compaction_switches > 0);
    assert!(r_ret.gc_reclamations > 0);

    eprintln!(
        "[MVCC BFS] retention=0: {} states, {} transitions, {} switches, {} GC reclamations, depth {}; \
         retention=2: {} states, {} transitions, {} switches, {} GC reclamations, depth {}",
        r_no_ret.states_explored,
        r_no_ret.transitions_checked,
        r_no_ret.compaction_switches,
        r_no_ret.gc_reclamations,
        r_no_ret.max_depth,
        r_ret.states_explored,
        r_ret.transitions_checked,
        r_ret.compaction_switches,
        r_ret.gc_reclamations,
        r_ret.max_depth
    );
}

#[test]
fn bfs_mvcc_model_checker_catches_injected_protocol_bugs() {
    // Bug 1: GC ignoring named snapshot pins MUST violate pin-reachability / GC safety.
    let ce1 = mvcc_bfs::run_bfs(
        3,
        2,
        1,
        1,
        0,
        mvcc_bfs::MvccBugInjection::GcIgnoresNamedPins,
    )
    .expect_err("model checker must catch GcIgnoresNamedPins");
    assert!(
        ce1.violation.contains("GC PIN-SAFETY VIOLATION"),
        "unexpected violation: {}",
        ce1.violation
    );

    // Bug 2: Compaction switch dropping trailing Tap commits written during build MUST
    // violate post-compaction equivalence.
    let ce2 = mvcc_bfs::run_bfs(
        3,
        2,
        1,
        1,
        0,
        mvcc_bfs::MvccBugInjection::SwitchDropsTapCommits,
    )
    .expect_err("model checker must catch SwitchDropsTapCommits");
    assert!(
        ce2.violation
            .contains("POST-COMPACTION EQUIVALENCE VIOLATION"),
        "unexpected violation: {}",
        ce2.violation
    );
}

// ============================================================================
// PART 3: CONCRETE `Store` FAULT-INJECTION, WAL CRASH-RECOVERY & MVCC TESTS
// ============================================================================

const WAL_REC: usize = 33;
const WAL_INSERT: u8 = 1;
const WAL_COMMIT: u8 = 3;
const WAL_COMMIT_V2: u8 = 2;

fn make_quad(s: &str, p: &str, o: &str) -> Quad {
    Quad::new(
        NamedNode::new(s).unwrap(),
        NamedNode::new(p).unwrap(),
        Literal::new_simple_literal(o),
        GraphName::DefaultGraph,
    )
}

fn commit_quads(store: &Store, quads: &[Quad], msg: &str) -> u64 {
    let mut w = store.write_with(
        CommitKind::Update,
        WriteOptions {
            message: Some(msg.into()),
            ..Default::default()
        },
    );
    for q in quads {
        let ids = w.encode_quad(q, &mut Default::default()).unwrap();
        w.insert(ids).unwrap();
    }
    w.commit().unwrap().commit.seq
}

fn sorted_dump(snap: &Snapshot) -> Vec<String> {
    let mut buf = Vec::new();
    dump_snapshot(snap, &mut buf).unwrap();
    let mut lines: Vec<String> = String::from_utf8(buf)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    lines.sort();
    lines
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&from, &to);
        } else if ty.is_file() {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

fn current_gen_dir(root: &Path) -> PathBuf {
    let cur = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    root.join(cur.trim())
}

fn store_opts(group_commit: bool, commit_digests: bool) -> StoreOptions {
    StoreOptions {
        group_commit,
        wal_direct_writes: false,
        commit_digests,
        ..Default::default()
    }
}

/// Format an inserted `Quad` identically to `change_digest`'s canonical N-Quads line.
fn nquad_line(q: &Quad) -> String {
    nquads_line(q)
}

/// Verify monotonic commit sequences `1..=head` AND full F06 digest chain against
/// expected per-commit inserted N-Quads lines.
fn verify_monotonic_and_f06_chain(
    store: &Store,
    expected_inserts: &BTreeMap<u64, Vec<String>>,
) -> u64 {
    let head = store.head_commit().seq;
    let page = store.commits(CommitRange::Latest, (head as usize) + 16);
    assert!(
        !page.commits.is_empty(),
        "catalog must contain at least base commit 0"
    );
    // Commits are returned newest-first or oldest-first; check strictly contiguous 0..=head.
    let mut seqs: Vec<u64> = page.commits.iter().map(|c| c.seq).collect();
    seqs.sort_unstable();
    let expected_seqs: Vec<u64> = (0..=head).collect();
    assert_eq!(
        seqs, expected_seqs,
        "commit sequence must be strictly monotonic 0..={head}"
    );

    let by_seq: BTreeMap<u64, _> = page.commits.iter().map(|c| (c.seq, *c)).collect();
    let dataset_id = store.dataset_id();
    let mut parent: Option<[u8; 32]> = store.annotation(0).and_then(|a| a.digest);
    if let Some(d0) = parent {
        let expected_d0 = change_digest(dataset_id, &by_seq[&0], None, Vec::new(), Vec::new());
        assert_eq!(d0, expected_d0, "F06 genesis digest mismatch at commit 0");
    }
    for seq in 1..=head {
        let info = by_seq[&seq];
        let ann = store
            .annotation(seq)
            .unwrap_or_else(|| panic!("missing annotation for commit {seq}"));
        let stored_digest = ann
            .digest
            .unwrap_or_else(|| panic!("missing F06 digest for commit {seq}"));
        if let Some(inserted) = expected_inserts.get(&seq) {
            let expected = change_digest(
                dataset_id,
                &info,
                parent.as_ref(),
                Vec::new(),
                inserted.clone(),
            );
            assert_eq!(
                stored_digest, expected,
                "F06 change_digest mismatch at commit {seq}"
            );
        }
        parent = Some(stored_digest);
    }
    head
}

/// Compute CRC32 matching `sparkles-core`'s `commit::seal_wal_commit_unfenced`.
fn reseal_wal_commit_unfenced(
    buf: &mut [u8],
    data_range: std::ops::Range<usize>,
    commit_pos: usize,
    unfenced: u8,
) {
    buf[commit_pos + 28] = unfenced;
    let mut crc = flate2::Crc::new();
    crc.update(&buf[data_range]);
    crc.update(&buf[commit_pos..commit_pos + 29]);
    buf[commit_pos + 29..commit_pos + 33].copy_from_slice(&crc.sum().to_le_bytes());
}

/// Find `(data_range, commit_offset, seq)` for every commit record in a valid `wal.log`.
fn parse_wal_commits(buf: &[u8]) -> Vec<(std::ops::Range<usize>, usize, u64)> {
    let mut out = Vec::new();
    let mut pos = WAL_REC; // skip header
    let mut txn_start = WAL_REC;
    while pos + WAL_REC <= buf.len() {
        let rec = &buf[pos..pos + WAL_REC];
        if rec[0] == WAL_COMMIT && rec[26] == WAL_COMMIT_V2 {
            let seq = u64::from_le_bytes(rec[9..17].try_into().unwrap());
            out.push((txn_start..pos, pos, seq));
            txn_start = pos + WAL_REC;
        } else if rec.iter().all(|&b| b == 0) {
            break;
        }
        pos += WAL_REC;
    }
    out
}

#[test]
fn concrete_wal_exhaustive_byte_truncation_and_f06_chain() {
    for group_commit in [false, true] {
        let base_dir = TempDir::new().unwrap();
        let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        let commit_bundles: Vec<Vec<Quad>> = (1..=3)
            .map(|k| {
                vec![
                    make_quad(&format!("urn:s:{k}"), "urn:p:a", &format!("va-{k}")),
                    make_quad(&format!("urn:s:{k}"), "urn:p:b", &format!("vb-{k}")),
                ]
            })
            .collect();

        {
            let store = Store::open(base_dir.path(), store_opts(group_commit, true)).unwrap();
            for (i, bundle) in commit_bundles.iter().enumerate() {
                let seq = commit_quads(&store, bundle, &format!("commit-{}", i + 1));
                assert_eq!(seq, (i + 1) as u64);
                expected_inserts.insert(seq, bundle.iter().map(nquad_line).collect());
            }
        }

        let wal_path = current_gen_dir(base_dir.path()).join("wal.log");
        let full_wal = std::fs::read(&wal_path).unwrap();
        let commits = parse_wal_commits(&full_wal);
        assert_eq!(commits.len(), 3, "expected 3 WAL commits");
        let logical_end = commits.last().unwrap().1 + WAL_REC;

        // Test EVERY byte truncation offset from 0..=logical_end (covers partial header 0..33,
        // partial data records, complete data without WAL_COMMIT, partial WAL_COMMIT, and exact boundaries),
        // plus all-zero header and trailing preallocated zero padding.
        let mut tested_offsets = 0usize;
        for cut_len in 0..=logical_end {
            let scratch = TempDir::new().unwrap();
            copy_dir_recursive(base_dir.path(), scratch.path());
            let scratch_wal = current_gen_dir(scratch.path()).join("wal.log");
            std::fs::write(&scratch_wal, &full_wal[..cut_len]).unwrap();

            let expected_head = commits
                .iter()
                .filter(|(_, cpos, _)| *cpos + WAL_REC <= cut_len)
                .count() as u64;

            let reopened = Store::open(scratch.path(), store_opts(group_commit, true))
                .unwrap_or_else(|e| {
                    panic!("group={group_commit} cut_len={cut_len}: reopen failed: {e}")
                });
            let head = verify_monotonic_and_f06_chain(&reopened, &expected_inserts);
            assert_eq!(
                head, expected_head,
                "group={group_commit} cut_len={cut_len}: unexpected recovered head"
            );

            // Atomicity check: for each commit k, either ALL quads of bundle k are visible
            // (k <= head) or ZERO quads of bundle k are visible (k > head).
            let snap = reopened.snapshot();
            for (i, bundle) in commit_bundles.iter().enumerate() {
                let k = (i + 1) as u64;
                let present_count = bundle
                    .iter()
                    .filter(|q| {
                        let (Some(s), Some(p), Some(o)) = (
                            snap.lookup_term(&q.subject.clone().into()),
                            snap.lookup_iri(q.predicate.as_str()),
                            snap.lookup_term(&q.object),
                        ) else {
                            return false;
                        };
                        snap.contains(&[s, p, o, Id::DEFAULT_GRAPH]).unwrap()
                    })
                    .count();
                if k <= head {
                    assert_eq!(present_count, bundle.len(), "commit {k} missing quads");
                } else {
                    assert_eq!(
                        present_count, 0,
                        "uncommitted commit {k} partially visible!"
                    );
                }
            }

            // Post-recovery write continues monotonically with unbroken F06 chain.
            if cut_len == 0
                || cut_len == 17
                || cut_len == WAL_REC
                || cut_len == commits[0].1 + WAL_REC
                || cut_len == commits[1].1 + 15
                || cut_len == logical_end
            {
                let next_q = vec![make_quad("urn:s:post", "urn:p:post", "after-crash")];
                let new_seq = commit_quads(&reopened, &next_q, "post-recovery");
                assert_eq!(new_seq, head + 1);
                let mut post_expected = expected_inserts
                    .range(..=head)
                    .map(|(&k, v)| (k, v.clone()))
                    .collect::<BTreeMap<_, _>>();
                post_expected.insert(new_seq, next_q.iter().map(nquad_line).collect());
                verify_monotonic_and_f06_chain(&reopened, &post_expected);
                drop(reopened);

                let report = check(scratch.path(), &CheckOptions::default()).unwrap();
                assert_eq!(
                    report.status,
                    Status::Ok,
                    "check failed at group={group_commit} cut_len={cut_len}: {report:?}"
                );
            }
            tested_offsets += 1;
        }

        // Also test all-zero header (torn header at creation) and trailing preallocated zeros.
        {
            let scratch = TempDir::new().unwrap();
            copy_dir_recursive(base_dir.path(), scratch.path());
            let scratch_wal = current_gen_dir(scratch.path()).join("wal.log");
            std::fs::write(&scratch_wal, [0u8; WAL_REC]).unwrap();
            let reopened = Store::open(scratch.path(), store_opts(group_commit, true)).unwrap();
            assert_eq!(reopened.head_commit().seq, 0);
            drop(reopened);
            assert_eq!(
                check(scratch.path(), &CheckOptions::default())
                    .unwrap()
                    .status,
                Status::Ok
            );
        }
        {
            let scratch = TempDir::new().unwrap();
            copy_dir_recursive(base_dir.path(), scratch.path());
            let scratch_wal = current_gen_dir(scratch.path()).join("wal.log");
            let mut padded = full_wal[..logical_end].to_vec();
            padded.extend_from_slice(&vec![0u8; 4096]);
            std::fs::write(&scratch_wal, &padded).unwrap();
            let reopened = Store::open(scratch.path(), store_opts(group_commit, true)).unwrap();
            assert_eq!(
                verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
                3
            );
            drop(reopened);
            assert_eq!(
                check(scratch.path(), &CheckOptions::default())
                    .unwrap()
                    .status,
                Status::Ok
            );
        }

        eprintln!(
            "[Concrete WAL Truncation] group_commit={group_commit}: verified {tested_offsets} byte offsets (0..={logical_end}) + zero-header + prealloc-zeros"
        );
    }
}

#[test]
fn concrete_wal_crc_mismatch_and_durable_corruption_refusal() {
    let base_dir = TempDir::new().unwrap();
    let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    {
        let store = Store::open(base_dir.path(), store_opts(false, true)).unwrap();
        for k in 1..=3u64 {
            let qs = vec![make_quad(&format!("urn:c:{k}"), "urn:p", &format!("v-{k}"))];
            let seq = commit_quads(&store, &qs, &format!("c-{k}"));
            expected_inserts.insert(seq, qs.iter().map(nquad_line).collect());
        }
    }

    let wal_path = current_gen_dir(base_dir.path()).join("wal.log");
    let full_wal = std::fs::read(&wal_path).unwrap();
    let commits = parse_wal_commits(&full_wal);
    assert_eq!(commits.len(), 3);

    // Case 1: CRC mismatch on the FINAL unsynced tail commit (commit 3) -> torn-tail recovery to commit 2.
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = full_wal.clone();
        let c3_pos = commits[2].1;
        damaged[c3_pos + 30] ^= 0xff; // corrupt CRC byte of commit 3
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let reopened = Store::open(scratch.path(), store_opts(false, true)).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
            2
        );
        drop(reopened);
        assert_eq!(
            check(scratch.path(), &CheckOptions::default())
                .unwrap()
                .status,
            Status::Ok
        );
    }

    // Case 2: CRC mismatch on an EARLIER DURABLE commit (commit 1, proven durable by commit 2 & 3
    // which have unfenced == 0) -> MUST be refused with Error::Corrupt (no silent truncation!).
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = full_wal.clone();
        let c1_pos = commits[0].1;
        damaged[c1_pos + 30] ^= 0xff; // corrupt CRC of commit 1
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let err = Store::open(scratch.path(), store_opts(false, true))
            .err()
            .expect("corrupted durable commit 1 must not open");
        assert!(
            matches!(err, Error::Corrupt(_)),
            "expected Error::Corrupt, got {err:?}"
        );
    }

    // Case 3: Missing v2 metadata on an EARLIER DURABLE commit (commit 2, before durable commit 3)
    // -> MUST be refused with Error::Corrupt.
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = full_wal.clone();
        let c2_pos = commits[1].1;
        damaged[c2_pos + 26] = 0; // wipe WAL_COMMIT_V2 version tag
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let err = Store::open(scratch.path(), store_opts(false, true))
            .err()
            .expect("missing metadata on durable commit 2 must not open");
        assert!(
            matches!(err, Error::Corrupt(_)),
            "expected Error::Corrupt, got {err:?}"
        );
    }

    // Case 4: Corrupted WAL header magic -> MUST be refused with Error::Corrupt without modifying file.
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = full_wal.clone();
        damaged[4] ^= 0xff; // corrupt magic byte while keeping WAL_HEADER byte 0
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let err = Store::open(scratch.path(), store_opts(false, true))
            .err()
            .expect("corrupted WAL header must not open");
        assert!(
            matches!(err, Error::Corrupt(_)),
            "expected Error::Corrupt, got {err:?}"
        );
    }

    // Case 5 (A7a counterexample check): Flipping WAL_COMMIT tag of durable commit N-1 (commit 2)
    // to WAL_INSERT when commit N (commit 3, unfenced == 0) is the FINAL commit.
    // Commit 3's own CRC-sealed record proves commit 2 was durable before commit 3 was written,
    // so open MUST refuse with Error::Corrupt instead of silently truncating both commits 2 and 3!
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = full_wal.clone();
        let c2_pos = commits[1].1;
        damaged[c2_pos] = WAL_INSERT; // flip commit 2's WAL_COMMIT tag -> WAL_INSERT
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let err = Store::open(scratch.path(), store_opts(false, true))
            .err()
            .expect("flipping WAL_COMMIT -> WAL_INSERT on durable commit 2 before unfenced=0 commit 3 must return Error::Corrupt, not silently truncate");
        assert!(
            matches!(err, Error::Corrupt(_)),
            "expected Error::Corrupt, got {err:?}"
        );
    }
}

#[test]
fn concrete_wal_group_commit_partial_batch_write() {
    // Build a 5-commit store where commits 1..=2 are durable (unfenced = 0) and commits 3..=5
    // form a single unsynced group-commit fence (unfenced = 0, 1, 2 on commits 3, 4, 5).
    // Then inject out-of-order / partial writes inside commits 3..=5 and verify that
    // `Store::open` cleanly truncates the unsynced group fence back to durable commit 2!
    let base_dir = TempDir::new().unwrap();
    let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    {
        let store = Store::open(base_dir.path(), store_opts(true, true)).unwrap();
        for k in 1..=5u64 {
            let qs = vec![make_quad(
                &format!("urn:gc:{k}"),
                "urn:p",
                &format!("v-{k}"),
            )];
            let seq = commit_quads(&store, &qs, &format!("gc-{k}"));
            expected_inserts.insert(seq, qs.iter().map(nquad_line).collect());
        }
    }

    let wal_path = current_gen_dir(base_dir.path()).join("wal.log");
    let mut group_wal = std::fs::read(&wal_path).unwrap();
    let commits = parse_wal_commits(&group_wal);
    assert_eq!(commits.len(), 5);

    // Reseal commits 3, 4, 5 as one group fence: unfenced = 0, 1, 2.
    reseal_wal_commit_unfenced(&mut group_wal, commits[2].0.clone(), commits[2].1, 0);
    reseal_wal_commit_unfenced(&mut group_wal, commits[3].0.clone(), commits[3].1, 1);
    reseal_wal_commit_unfenced(&mut group_wal, commits[4].0.clone(), commits[4].1, 2);

    // Fault A: Commit 3's data record is zeroed out while commits 4 & 5 reached disk intact
    // (out-of-order dirty page writeback in an unsynced group fence).
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = group_wal.clone();
        for b in &mut damaged[commits[2].0.clone()] {
            *b = 0;
        }
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let reopened = Store::open(scratch.path(), store_opts(true, true)).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
            2,
            "torn commit 3 in unsynced group fence must cleanly recover to durable commit 2"
        );
        // Post-recovery commit continues at seq 3 cleanly.
        let q3 = vec![make_quad("urn:gc:new3", "urn:p", "recovered")];
        assert_eq!(commit_quads(&reopened, &q3, "new-3"), 3);
        drop(reopened);
        assert_eq!(
            check(scratch.path(), &CheckOptions::default())
                .unwrap()
                .status,
            Status::Ok
        );
    }

    // Fault B: Commit 4's CRC is corrupted while commit 5 (unfenced = 2) is intact -> recovers to 3.
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = group_wal.clone();
        damaged[commits[3].1 + 31] ^= 0x55;
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let reopened = Store::open(scratch.path(), store_opts(true, true)).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
            3,
            "torn commit 4 in unsynced group fence must cleanly recover to commit 3"
        );
        drop(reopened);
        assert_eq!(
            check(scratch.path(), &CheckOptions::default())
                .unwrap()
                .status,
            Status::Ok
        );
    }

    // Fault C: Commit 3's WAL_COMMIT tag is flipped to WAL_INSERT while commit 4 (unfenced=1)
    // and commit 5 (unfenced=2) are in the SAME unsynced group fence!
    // Because 4 - 1 - 1 = 2 < 3 and 5 - 1 - 2 = 2 < 3, neither commit 4 nor commit 5 proves
    // commit 3 durable — MUST STILL recover cleanly as a torn tail to commit 2 (no false Corrupt)!
    {
        let scratch = TempDir::new().unwrap();
        copy_dir_recursive(base_dir.path(), scratch.path());
        let mut damaged = group_wal.clone();
        damaged[commits[2].1] = WAL_INSERT;
        std::fs::write(current_gen_dir(scratch.path()).join("wal.log"), &damaged).unwrap();

        let reopened = Store::open(scratch.path(), store_opts(true, true)).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
            2,
            "flipped WAL_COMMIT inside an unsynced group fence must still recover as torn tail"
        );
    }
}

#[test]
fn concrete_wal_cross_file_desync_vocab_annotations_and_catalog() {
    // 1. Post-commit pre-manifest-update (`commits.bin` fails to update after WAL sync):
    {
        let dir = TempDir::new().unwrap();
        let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        {
            let store = Store::open(dir.path(), store_opts(false, true)).unwrap();
            let q1 = vec![make_quad("urn:cat:1", "urn:p", "v1")];
            let s1 = commit_quads(&store, &q1, "c1");
            expected_inserts.insert(s1, q1.iter().map(nquad_line).collect());

            // Simulate crash before `commits.bin` catches up on commits 2 and 3.
            store.fail_catalog_writes(true);
            for k in 2..=3u64 {
                let qk = vec![make_quad(
                    &format!("urn:cat:{k}"),
                    "urn:p",
                    &format!("v{k}"),
                )];
                let sk = commit_quads(&store, &qk, &format!("c{k}"));
                expected_inserts.insert(sk, qk.iter().map(nquad_line).collect());
            }
        }
        let reopened = Store::open(dir.path(), store_opts(false, true)).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
            3,
            "all acknowledged commits must survive commits.bin lag"
        );
        drop(reopened);
        assert_eq!(
            check(dir.path(), &CheckOptions::default()).unwrap().status,
            Status::Ok
        );
    }

    // 2. Cross-file desync: `annotations.bin` lags behind `wal.log` on tail commit (missing
    // annotation for WAL_FLAG_ANNOTATED tail commit) -> cleanly truncated to prior commit,
    // preserving intact F06 chain!
    {
        let dir = TempDir::new().unwrap();
        let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        let ann_after_c2: Vec<u8>;
        {
            let store = Store::open(dir.path(), store_opts(false, true)).unwrap();
            for k in 1..=2u64 {
                let qk = vec![make_quad(
                    &format!("urn:ann:{k}"),
                    "urn:p",
                    &format!("v{k}"),
                )];
                let sk = commit_quads(&store, &qk, &format!("ann-{k}"));
                expected_inserts.insert(sk, qk.iter().map(nquad_line).collect());
            }
            ann_after_c2 = std::fs::read(dir.path().join("annotations.bin")).unwrap();
            let q3 = vec![make_quad("urn:ann:3", "urn:p", "v3")];
            let s3 = commit_quads(&store, &q3, "ann-3");
            expected_inserts.insert(s3, q3.iter().map(nquad_line).collect());
        }
        // Revert annotations.bin to post-c2 state while wal.log has c3 (WAL_FLAG_ANNOTATED).
        std::fs::write(dir.path().join("annotations.bin"), &ann_after_c2).unwrap();

        let reopened = Store::open(dir.path(), store_opts(false, true)).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
            2,
            "unsynced tail commit missing its annotation must be treated as torn tail"
        );
        drop(reopened);
        assert_eq!(
            check(dir.path(), &CheckOptions::default()).unwrap().status,
            Status::Ok
        );
    }

    // 3. Cross-file desync: `annotations.bin` ahead of `wal.log` + torn trailing annotation bytes
    // -> `Annotations::open` cleanly truncates back to recovered WAL head!
    {
        let dir = TempDir::new().unwrap();
        let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        let wal_after_c2: Vec<u8>;
        {
            let store = Store::open(dir.path(), store_opts(false, true)).unwrap();
            for k in 1..=2u64 {
                let qk = vec![make_quad(
                    &format!("urn:ann2:{k}"),
                    "urn:p",
                    &format!("v{k}"),
                )];
                let sk = commit_quads(&store, &qk, &format!("ann2-{k}"));
                expected_inserts.insert(sk, qk.iter().map(nquad_line).collect());
            }
            wal_after_c2 = std::fs::read(current_gen_dir(dir.path()).join("wal.log")).unwrap();
            let q3 = vec![make_quad("urn:ann2:3", "urn:p", "v3")];
            commit_quads(&store, &q3, "ann2-3");
        }
        // Revert wal.log to post-c2 while annotations.bin still has c3 + torn trailing junk.
        std::fs::write(current_gen_dir(dir.path()).join("wal.log"), &wal_after_c2).unwrap();
        let mut ann = std::fs::read(dir.path().join("annotations.bin")).unwrap();
        ann.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef, 0x42]);
        std::fs::write(dir.path().join("annotations.bin"), &ann).unwrap();

        let reopened = Store::open(dir.path(), store_opts(false, true)).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
            2
        );
        assert!(reopened.annotation(3).is_none());
        drop(reopened);
        assert_eq!(
            check(dir.path(), &CheckOptions::default()).unwrap().status,
            Status::Ok
        );
    }

    // 4. Cross-file desync: `delta.vocab` lags behind `wal.log` on tail commit -> torn tail;
    // `delta.vocab` missing term referenced by durable commit 1 (before commit 2) -> Error::Corrupt!
    {
        let dir = TempDir::new().unwrap();
        let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        let dvocab_after_c1: Vec<u8>;
        let dvocab_after_c2: Vec<u8>;
        {
            let store = Store::open(dir.path(), store_opts(false, true)).unwrap();
            let q1 = vec![make_quad("urn:dv:unique-1", "urn:p", "v1")];
            let s1 = commit_quads(&store, &q1, "dv-1");
            expected_inserts.insert(s1, q1.iter().map(nquad_line).collect());
            dvocab_after_c1 =
                std::fs::read(current_gen_dir(dir.path()).join("delta.vocab")).unwrap();

            let q2 = vec![make_quad("urn:dv:unique-2", "urn:p", "v2")];
            let s2 = commit_quads(&store, &q2, "dv-2");
            expected_inserts.insert(s2, q2.iter().map(nquad_line).collect());
            dvocab_after_c2 =
                std::fs::read(current_gen_dir(dir.path()).join("delta.vocab")).unwrap();

            let q3 = vec![make_quad("urn:dv:unique-3", "urn:p", "v3")];
            commit_quads(&store, &q3, "dv-3");
        }

        // Tail commit 3 missing its delta.vocab term -> cleanly truncated to commit 2.
        {
            let scratch = TempDir::new().unwrap();
            copy_dir_recursive(dir.path(), scratch.path());
            std::fs::write(
                current_gen_dir(scratch.path()).join("delta.vocab"),
                &dvocab_after_c2,
            )
            .unwrap();
            let reopened = Store::open(scratch.path(), store_opts(false, true)).unwrap();
            assert_eq!(
                verify_monotonic_and_f06_chain(&reopened, &expected_inserts),
                2
            );
            drop(reopened);
            assert_eq!(
                check(scratch.path(), &CheckOptions::default())
                    .unwrap()
                    .status,
                Status::Ok
            );
        }

        // Durable commit 2 (proven durable by commit 3 with unfenced=0) missing its delta.vocab term
        // -> MUST be refused with Error::Corrupt!
        {
            let scratch = TempDir::new().unwrap();
            copy_dir_recursive(dir.path(), scratch.path());
            std::fs::write(
                current_gen_dir(scratch.path()).join("delta.vocab"),
                &dvocab_after_c1,
            )
            .unwrap();
            let err = Store::open(scratch.path(), store_opts(false, true))
                .err()
                .expect("missing delta.vocab term for durable commit 2 must be refused");
            assert!(
                matches!(err, Error::Corrupt(_)),
                "expected Error::Corrupt, got {err:?}"
            );
        }
    }
}

#[test]
fn concrete_compaction_crash_boundaries_and_f06_chain() {
    // Capture on-disk crash images at EVERY compaction failpoint while concurrent commits
    // land during compaction build & catch-up, then verify every crash image recovers cleanly!
    let failpoints = [
        "compact-started",
        "compact-built",
        "compact-indexed",
        "compact-catching-up",
        "compact-before-current",
    ];

    for fp in failpoints {
        let dir = TempDir::new().unwrap();
        let crash_dir = TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path(), store_opts(false, true)).unwrap());

        let mut expected_inserts: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        for k in 1..=3u64 {
            let qs = vec![make_quad(
                &format!("urn:cc:{k}"),
                "urn:p",
                &format!("v-{k}"),
            )];
            let seq = commit_quads(&store, &qs, &format!("pre-{k}"));
            expected_inserts.insert(seq, qs.iter().map(nquad_line).collect());
        }

        let captured = Arc::new(AtomicBool::new(false));
        let ack_at_crash = Arc::new(Mutex::new(3u64));
        let inserts_at_crash = Arc::new(Mutex::new(expected_inserts.clone()));

        let root_path = dir.path().to_path_buf();
        let crash_path = crash_dir.path().to_path_buf();
        let cap_flag = captured.clone();
        let ack_slot = ack_at_crash.clone();
        let ins_slot = inserts_at_crash.clone();

        store.set_failpoint(
            fp,
            Some(Arc::new(move |s: &Store| {
                if cap_flag.swap(true, Ordering::SeqCst) {
                    return;
                }
                // For unlocked compaction phases, make a concurrent commit before snapping the crash image!
                if fp != "compact-before-current" {
                    let q = vec![make_quad("urn:cc:during", "urn:p", fp)];
                    let seq = commit_quads(s, &q, "during-compact");
                    *ack_slot.lock().unwrap() = seq;
                    ins_slot
                        .lock()
                        .unwrap()
                        .insert(seq, q.iter().map(nquad_line).collect());
                }
                copy_dir_recursive(&root_path, &crash_path);
            })),
        );

        let report = store.compact_with(&CompactOptions::default()).unwrap();
        assert!(report.abandoned.is_none());
        assert!(
            captured.load(Ordering::SeqCst),
            "failpoint {fp} did not fire"
        );

        // Reopen the captured crash image (removing any leftover lock file copied from live dir).
        let _ = std::fs::remove_file(crash_dir.path().join(".lock"));
        let expected_seq = *ack_at_crash.lock().unwrap();
        let expected_map = inserts_at_crash.lock().unwrap().clone();

        let recovered = Store::open(crash_dir.path(), store_opts(false, true))
            .unwrap_or_else(|e| panic!("failpoint {fp}: reopen failed: {e}"));
        let head = verify_monotonic_and_f06_chain(&recovered, &expected_map);
        assert_eq!(
            head, expected_seq,
            "failpoint {fp}: every acknowledged commit must survive crash"
        );
        // Verify post-crash writes work cleanly.
        let post_q = vec![make_quad("urn:cc:post", "urn:p", fp)];
        let post_seq = commit_quads(&recovered, &post_q, "post-crash");
        assert_eq!(post_seq, expected_seq + 1);
        let mut post_map = expected_map;
        post_map.insert(post_seq, post_q.iter().map(nquad_line).collect());
        verify_monotonic_and_f06_chain(&recovered, &post_map);
        drop(recovered);

        let chk = check(crash_dir.path(), &CheckOptions::default()).unwrap();
        assert_eq!(
            chk.status,
            Status::Ok,
            "failpoint {fp}: check failed: {chk:?}"
        );
    }
}

#[test]
fn concrete_mvcc_snapshot_isolation_and_pin_gc_safety() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path(), store_opts(false, true)).unwrap();
    // Ensure retention window is off so ONLY named pins / holds protect old generations.
    store.set_retention(Retention::default()).unwrap();

    // Commit 1, 2, 3 and capture live `Arc<Snapshot>` + expected quad dumps at each commit.
    let q1 = vec![make_quad("urn:mvcc:1", "urn:p", "v1")];
    let s1 = commit_quads(&store, &q1, "c1");
    let live_snap_1 = store.snapshot();
    let dump_1 = sorted_dump(&live_snap_1);

    let q2 = vec![make_quad("urn:mvcc:2", "urn:p", "v2")];
    let s2 = commit_quads(&store, &q2, "c2");
    let live_snap_2 = store.snapshot();
    let dump_2 = sorted_dump(&live_snap_2);

    // Pin commit 2 with a named snapshot AND commit 1 with a durable source hold.
    store
        .create_snapshot("pin-c2", &At::Commit(s2), None)
        .unwrap();
    let hold_id = uuid::Uuid::new_v4();
    store
        .acquire_hold(
            OwnerKind::Evidence,
            hold_id,
            &[CommitRef {
                branch_id: store.dataset_id(),
                seq: s1,
            }],
        )
        .unwrap();

    let q3 = vec![make_quad("urn:mvcc:3", "urn:p", "v3")];
    let s3 = commit_quads(&store, &q3, "c3");
    let live_snap_3 = store.snapshot();
    let dump_3 = sorted_dump(&live_snap_3);

    let gen1_dir = live_snap_1.generation.dir.clone().unwrap();
    assert!(gen1_dir.exists(), "gen-0001 must exist before compaction");

    // Compaction 1 (full), with a concurrent commit injected during `compact-built` so the
    // compaction Tap catch-up path is exercised!
    let injected = Arc::new(AtomicBool::new(false));
    let inj_flag = injected.clone();
    store.set_failpoint(
        "compact-built",
        Some(Arc::new(move |s: &Store| {
            if !inj_flag.swap(true, Ordering::SeqCst) {
                let q4 = vec![make_quad("urn:mvcc:4", "urn:p", "during-compact-1")];
                commit_quads(s, &q4, "c4-during-compact");
            }
        })),
    );
    let rep1 = store
        .compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
    store.set_failpoint("compact-built", None);
    assert!(rep1.abandoned.is_none());
    assert_eq!(rep1.caught_up_commits, 1);

    // M2: Because `pin-c2` and `hold_id` (commit 1) still point into `gen-0001`, compaction
    // MUST NOT have deleted `gen-0001`!
    assert!(
        gen1_dir.exists(),
        "compaction MUST NOT reclaim gen-0001 while named pin and source hold depend on it"
    );

    // Verify historical reads through both named snapshot and held commit match pre-compaction reads identically.
    let (pin_snap, _) = store
        .snapshot_at(&At::Snapshot("pin-c2".into()), &HistoryOptions::default())
        .unwrap();
    assert_eq!(sorted_dump(&pin_snap), dump_2);
    let (hold_snap, _) = store
        .snapshot_at(&At::Commit(s1), &HistoryOptions::default())
        .unwrap();
    assert_eq!(sorted_dump(&hold_snap), dump_1);

    // Verify post-compaction head includes c1..c4 identically.
    let dump_4_expected: Vec<String> = {
        let mut all = dump_3.clone();
        all.push(nquad_line(&make_quad(
            "urn:mvcc:4",
            "urn:p",
            "during-compact-1",
        )));
        all.sort();
        all
    };
    assert_eq!(sorted_dump(&store.snapshot()), dump_4_expected);

    // Now delete `pin-c2` only — `hold_id` on commit 1 MUST STILL keep `gen-0001` alive!
    assert!(store.delete_snapshot("pin-c2").unwrap());
    assert!(
        gen1_dir.exists(),
        "gen-0001 must remain alive while source hold on commit 1 is still active"
    );

    // Release the source hold -> `gen-0001` should now be reclaimable by GC!
    store
        .release_holds(OwnerKind::Evidence, &[hold_id])
        .unwrap();
    // Write one more commit and compact again to ensure GC collects `gen-0001`.
    let q5 = vec![make_quad("urn:mvcc:5", "urn:p", "v5")];
    commit_quads(&store, &q5, "c5");
    let pre_compact_2 = sorted_dump(&store.snapshot());
    let rep2 = store.compact_with(&CompactOptions::default()).unwrap();
    assert!(rep2.abandoned.is_none());
    assert_eq!(
        sorted_dump(&store.snapshot()),
        pre_compact_2,
        "post-compaction head read must match pre-compaction read identically"
    );

    assert!(
        !gen1_dir.exists(),
        "gen-0001 should be reclaimed once all named pins and source holds are released"
    );

    // M1 (Live Snapshot Isolation): Even AFTER `gen-0001` has been deleted from disk and
    // two compactions + commits 4 & 5 have occurred, the pre-existing pinned `Arc<Snapshot>`
    // handles (`live_snap_1`, `live_snap_2`, `live_snap_3`) MUST still return their exact
    // original quad sets without errors or future-commit leakage!
    assert_eq!(live_snap_1.commit, s1);
    assert_eq!(live_snap_2.commit, s2);
    assert_eq!(live_snap_3.commit, s3);
    assert_eq!(sorted_dump(&live_snap_1), dump_1);
    assert_eq!(sorted_dump(&live_snap_2), dump_2);
    assert_eq!(sorted_dump(&live_snap_3), dump_3);

    drop((
        live_snap_1,
        live_snap_2,
        live_snap_3,
        pin_snap,
        hold_snap,
        store,
    ));
    let chk = check(dir.path(), &CheckOptions::default()).unwrap();
    assert_eq!(chk.status, Status::Ok, "store check failed: {chk:?}");
}

#[test]
fn concrete_mvcc_concurrent_readers_writers_compaction_stress() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::open(dir.path(), store_opts(true, true)).unwrap());

    const WRITERS: usize = 3;
    const COMMITS_PER_WRITER: usize = 12;
    const READERS: usize = 3;

    let done = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(WRITERS + READERS + 1));
    let total_reads = Arc::new(AtomicUsize::new(0));
    let compactions_done = Arc::new(AtomicUsize::new(0));

    std::thread::scope(|sc| {
        // Spawn writer threads: each commit atomically inserts a 3-quad bundle.
        for w in 0..WRITERS {
            let s = store.clone();
            let b = barrier.clone();
            sc.spawn(move || {
                b.wait();
                for k in 0..COMMITS_PER_WRITER {
                    let qs = vec![
                        make_quad(&format!("urn:stress:{w}:{k}"), "urn:part", "1"),
                        make_quad(&format!("urn:stress:{w}:{k}"), "urn:part", "2"),
                        make_quad(&format!("urn:stress:{w}:{k}"), "urn:part", "3"),
                    ];
                    commit_quads(&s, &qs, &format!("w{w}-k{k}"));
                }
            });
        }

        // Spawn reader threads: continuously pin snapshots, assert atomic all-or-nothing
        // visibility of every 3-quad bundle, monotonic commit numbers, and snapshot immutability
        // across concurrent writes + compactions.
        for _ in 0..READERS {
            let s = store.clone();
            let b = barrier.clone();
            let d = done.clone();
            let reads = total_reads.clone();
            sc.spawn(move || {
                b.wait();
                let mut prev_commit = 0u64;
                let mut held_snaps: Vec<(Arc<Snapshot>, Vec<String>)> = Vec::new();
                while !d.load(Ordering::Acquire) {
                    let snap = s.snapshot();
                    assert!(
                        snap.commit >= prev_commit,
                        "snapshot commit moved backward: {} < {prev_commit}",
                        snap.commit
                    );
                    prev_commit = snap.commit;

                    let lines = sorted_dump(&snap);
                    // Every commit inserts exactly 3 quads atomically -> total count MUST be 3 * commit.
                    assert_eq!(
                        lines.len() as u64,
                        snap.commit * 3,
                        "partial/torn commit visible at commit {}: {} lines",
                        snap.commit,
                        lines.len()
                    );
                    // Every subject appearing in the snapshot must have all 3 parts.
                    let mut per_subject: BTreeMap<&str, usize> = BTreeMap::new();
                    for line in &lines {
                        if let Some(subj) = line.split_whitespace().next() {
                            *per_subject.entry(subj).or_default() += 1;
                        }
                    }
                    for (subj, count) in per_subject {
                        assert_eq!(
                            count, 3,
                            "atomicity violation: subject {subj} has {count} quads instead of 3"
                        );
                    }

                    if held_snaps.len() < 4 && (held_snaps.is_empty() || held_snaps.last().unwrap().0.commit < snap.commit) {
                        held_snaps.push((snap, lines));
                    }
                    reads.fetch_add(1, Ordering::Relaxed);
                }
                // Re-verify all pinned snapshots AFTER concurrent writes & compactions finished!
                for (snap, orig_lines) in &held_snaps {
                    assert_eq!(
                        &sorted_dump(snap),
                        orig_lines,
                        "pinned snapshot at commit {} mutated across concurrent writes/compactions!",
                        snap.commit
                    );
                }
            });
        }

        // Spawn compaction thread running repeated compactions during the write storm.
        let compact_handle = {
            let s = store.clone();
            let b = barrier.clone();
            let d = done.clone();
            let comp = compactions_done.clone();
            sc.spawn(move || {
                b.wait();
                while !d.load(Ordering::Acquire) {
                    if let Ok(rep) = s.compact_with(&CompactOptions::default())
                        && rep.abandoned.is_none()
                    {
                        comp.fetch_add(1, Ordering::Relaxed);
                    }
                    std::thread::yield_now();
                }
            })
        };

        // Wait for all writer threads to finish (implicitly via scope? No, wait before setting `done`).
        // Use a small poll on head_commit reaching WRITERS * COMMITS_PER_WRITER so writers finish cleanly.
        let target = (WRITERS * COMMITS_PER_WRITER) as u64;
        while store.head_commit().seq < target {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        done.store(true, Ordering::Release);
        let _ = compact_handle.join();
    });

    let target = (WRITERS * COMMITS_PER_WRITER) as u64;
    assert_eq!(store.head_commit().seq, target);
    assert_eq!(sorted_dump(&store.snapshot()).len() as u64, target * 3);
    assert!(total_reads.load(Ordering::Relaxed) > 0);
    assert!(compactions_done.load(Ordering::Relaxed) > 0);

    // Verify monotonic sequence & unbroken F06 digest presence on every commit 1..=target.
    let head = verify_monotonic_and_f06_chain(&store, &BTreeMap::new());
    assert_eq!(head, target);

    drop(store);
    let chk = check(dir.path(), &CheckOptions::default()).unwrap();
    assert_eq!(chk.status, Status::Ok, "post-stress check failed: {chk:?}");
}
