//! The quad store: immutable base generation ⊕ persistent delta, with MVCC snapshots.
//!
//! * A **generation** (`<root>/gen-NNNN/`) is an immutable index built by the bulk
//!   [`Builder`]: sorted vocabulary + 7 permutations + stats. It also owns the append-only
//!   delta vocabulary and the write-ahead log for updates applied on top of it.
//! * The **delta** holds inserted / deleted quads per permutation in persistent
//!   (structurally shared) ordered sets, QLever `DeltaTriples`-style. Cloning a delta is
//!   O(1), so every committed write transaction publishes a new immutable [`Snapshot`];
//!   readers never block writers (Jena TDB2 MR+SW semantics).
//! * **Compaction** merges base ⊕ delta into a new generation and atomically switches
//!   `CURRENT` (TDB2 `Data-NNNN` compaction).

mod backup;
mod batch_probe;
pub(crate) mod bound_read_source;
#[cfg(test)]
mod branch_ops_tests;
#[cfg(test)]
mod branch_tests;
mod branching;
#[cfg(test)]
mod bulk_runs_tests;
pub mod caches;
#[cfg(test)]
mod change_request_tests;
mod changelog;
#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod history_flight_tests;
#[doc(hidden)]
pub mod source_manifests;
pub mod tier;
pub(crate) use changelog::HistoryPages;
mod changes;
mod clone;
#[cfg(test)]
mod close_tests;
pub(crate) mod cold;
mod commit_graph;
mod commit_stats;
mod commit_views;
pub use commit_views::{CommitCandidate, CommitViewPass, CommitViews};
mod compaction;
pub(crate) mod control_store;
pub use control_store::{ControlOwner, ControlStamp, ControlWrite};
#[cfg(test)]
mod compaction_tests;
pub(crate) mod configuration_history;
pub use crate::builder::{
    DEFAULT_MAX_BLOCK_ROWS, DEFAULT_MAX_MERGE_FAN_IN, DEFAULT_MAX_RUN_QUADS,
    DEFAULT_MERGE_IO_BUF_BYTES, QuadRunOptions, SortedKeyIter, SortedQuadIter, SortedQuadRuns,
    SortedQuadSpooler, compaction_working_set_bytes, replay_working_set_bytes,
};
pub use bound_read_source::{BoundReadSource, PreparedTxnView, ScopedQueryResult};
mod evidence_view;
pub use evidence_view::BoundEvidenceView;
mod aggregates;
pub mod definitions;
mod deltas;
mod derived;
pub use derived::{DerivedFacts, DerivedLayer};
mod describe;
mod service_cache;
pub use service_cache::{SERVICE_CACHE_FILE, ServiceCacheSettings, ServiceCacheStatus};
mod diff;
mod diff_groups;
mod embed;
pub(crate) mod family;
#[doc(hidden)]
pub mod family_log;
#[cfg(test)]
mod family_tests;
mod geo;
mod group;
#[cfg(test)]
mod group_index_tests;
#[cfg(test)]
mod group_model;
mod history_limited;
mod history_periods;
mod history_probe;
#[doc(hidden)]
pub mod import_journal;
pub(crate) use history_limited::SnapshotCharge;
#[cfg_attr(not(feature = "geo"), allow(dead_code))]
pub(crate) mod append_vec;
mod history_query;
pub(crate) mod index_health;
pub use index_health::{AuxiliaryIndex, DegradedIndex};
mod index_settings;
pub use index_settings::{INDEX_SETTINGS_FILE, IndexSettings, IndexSettingsSource};
pub(crate) use index_settings::{INDEX_SETTINGS_TEMP_FILE, read as read_index_settings};
mod holds;
#[cfg(test)]
mod holds_tests;
#[cfg(test)]
mod index_format_tests;
pub mod keyset;
#[doc(hidden)]
pub mod lifecycle;
mod link;
mod lock;
#[cfg(test)]
mod lock_tests;
mod managed;
pub(crate) mod managed_history;
pub(crate) mod pmap;
pub use holds::{Acquired, HoldPublication, PublishedWriter};
pub use managed::{ManagedRequirements, ManagedSnapshot};
#[cfg(test)]
mod control_tests;
mod load_plan;
#[cfg(test)]
mod managed_tests;
mod mem_history;
#[cfg(test)]
mod mem_history_tests;
#[cfg(test)]
mod memory_branch_tests;
mod merge;
pub mod merge_requests;
mod overlay;
#[cfg(test)]
mod par_blocks_tests;
mod partial;
mod patch_apply;
#[cfg(test)]
mod preflight_tests;
mod preparation;
mod preview;
pub mod prewarm;
mod publish;
#[cfg(test)]
mod publish_tests;
mod quota;
mod reconstruct;
mod replay;
pub(crate) mod replay_contract;
pub use replay_contract::{ControlReplayPage, PublicationBaseline, ReplayFence, ReplayPage};
mod replication;
pub(crate) use changelog::reidentify_changelog_dir;
#[cfg(any(test, feature = "failpoints"))]
pub use replication::next_bnode_stats;
pub use replication::{CommitNextBnodes, DEFAULT_APPLY_BATCH, HistoryEpoch, MAX_APPLY_BATCH_BYTES};
#[cfg(any(test, feature = "failpoints"))]
pub use replication::{
    inspect_wal_committed_head, set_adopt_crash_point, set_replication_apply_hook,
};
mod schedule;
mod simulation;
mod snapshot;
pub(crate) mod staged;
mod staged_load;
#[cfg(test)]
mod stored_nodes_tests;
#[cfg(test)]
mod test_support;
pub(crate) mod text_pins;
#[cfg(feature = "text")]
pub(crate) mod text_recovery;
#[cfg(test)]
pub(crate) use test_support::{flat_options, for_each_layout, partitioned_options};
mod vector;
pub(crate) use diff::QuadKey;
pub(crate) use embed::embed_query_text;
pub use embed::embed_texts;
use load_plan::LoadPlan;
#[cfg(test)]
use load_plan::SMALL_STREAM_BYTES;
use publish::{Committed, Publication};
use snapshot::{Shared, SnapshotBuilder};
pub(crate) mod wal;
pub use aggregates::AGGREGATE_ERRORS_FILE;
pub use backup::{
    BackupBranch, BackupCapture, CapturedFile, FileKind, FileSource, LeaseGuard,
    MEMORY_CAPTURE_PREFIX, MemoryCaptureOptions,
};
pub(crate) use branching::BRANCH_FILE as BRANCH_FILE_NAME;
pub(crate) use branching::write_initial_table;
pub use branching::{
    BRANCHES_DIR, BRANCHES_FILE, BranchCommit, BranchSet, BranchStore, ListedBranches,
    MAX_REQUIRED_SUITES, RequiredSuite, read_branch_table, recovery_branches,
};
pub use changelog::{
    CHANGE_LOG_FILE, CHANGES_DIR, ChangeCommit, ChangeLog, ChangeLogSettings, ChangeLogStatus,
    CommitChangeMeta, Unrecorded, UnrecordedReason,
};
#[cfg(feature = "failpoints")]
pub use changelog::{ChangeLogReadEvent, ChangeLogReadObserver, set_changelog_read_observer};
pub use changes::{ChangePage, ChangesOptions, ChangesReadable, CommitChanges};
pub use clone::{
    CloneMethod, CloneMode, CloneOptions, CloneReport, ClonedJobs, ControlCapture, ControlCopy,
};
pub use commit_graph::{CommitGraph, CommitGraphOptions, GraphBranch, GraphCommit, GraphCursor};
pub use commit_stats::{
    CommitMetrics, Fallback, HistogramSnapshot, SIZE_BUCKETS, SYNC_BUCKETS, SyncPath,
};
pub use compaction::{
    AutoCompactionOptions, Blocker, COMPACTION_FILE, CompactOptions, CompactReport,
    CompactionMeasures, CompactionPolicy, CompactionScheduler, CompactionSettings, REBUILD_BUCKETS,
    RELINK_CATCHING_UP, RELINK_READING, RELINK_WRITING, RebuildHistogram, RebuildReason,
    SETTING_NAMES, Trigger, TriggerKind,
};
pub use definitions::{DefinitionFile, DefinitionSource};
pub use deltas::{CommitDelta, DeltaPage, DeltaSubscription};
pub use describe::DESCRIBE_FILE;
pub use diff::{Diff, DiffMethod, DiffOp, DiffOptions, IdChange, StateMark, key_id};
pub use diff_groups::{CHANGE_BYTES, ClassGroup, ClassGroups, MAX_GROUPS, ObjectGroup};
pub use history_periods::{HistoryPeriod, HistoryPeriods};
#[doc(hidden)]
pub use history_probe::HistoryPattern;
pub use history_query::{HistoryBound, HistoryChange, HistoryQuery, HistoryResult};
#[cfg(feature = "failpoints")]
pub use history_query::{HistoryCheckObserver, HistoryCheckOutcome, set_history_check_observer};
pub use link::{Linked, read_link_file};
pub use merge::{INFERRED_GRAPH, conflict_error};
pub use partial::PartialMode;
pub use patch_apply::{PatchOptions, PatchOutcome, parse_commit_iri};
pub use quota::{QUOTA_FILE, QuotaSource, QuotaStatus};

use crate::builder::quad_runs::{CheckedKeys, RunPoll};
use crate::builder::{BuildOptions, Builder, INTERRUPT_EVERY, IndexMeta, Slot, Stats};
use crate::codec::{Codec, Level};
use crate::commit::{
    self, Catalog, CommitInfo, CommitKind, CommitPage, CommitRange, ForkedFrom, Receipt,
};
use crate::error::{Error, Result};
use crate::id::{self, Id, Tag};
use crate::index::{Block, BlockCache, Key, Perm, PermIndex, pad};
use crate::io::Source;
use crate::task::LoadPhase;
use crate::vocab::{DeltaVocab, Vocab};
use arc_swap::ArcSwap;
pub use keyset::KeySet;
use oxrdf::{BlankNode, GraphName, NamedNode, NamedOrBlankNode, Quad, Term};
use parking_lot::{Mutex, MutexGuard};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Sentinel stored in [`Generation::rdf_reifies`] for cold-opened generations so
/// `open_base_controlled` avoids touching the base vocabulary until WAL replay
/// encounters a triple-term quad.
pub(crate) const RDF_REIFIES_UNRESOLVED: u64 = u64::MAX;

/// Quads a load encodes one by one between two reports to its progress.
const TRACK_QUADS: usize = 1 << 16;

/// The ill-typed literals of a base vocabulary, and whether the scan covered all of it.
type IllTypedLiterals = (Arc<[Id]>, bool);

/// Immutable base index generation.
pub struct Generation {
    /// unique within the process: two openings of one directory differ
    pub uid: u64,
    pub name: String,
    pub dir: Option<PathBuf>,
    pub vocab: Arc<Vocab>,
    pub perms: Vec<PermIndex>,
    pub stats: Stats,
    pub meta: IndexMeta,
    pub dvocab: DeltaVocab,
    /// keeps a temporary directory alive for in-memory stores with a bulk-built base
    _tmp: Option<tempfile::TempDir>,
    /// A memory branch retains its immutable base mappings and temporary owner.
    _base: Option<Arc<Generation>>,
    /// the entries of the delta vocabulary shared with `_base`
    forked_at: u64,
    /// packed vectors of the base index, built on first search
    pub vectors: crate::vector::GenerationVectors,
    /// the spatial index's geometry column and base tree for this generation
    pub geo: crate::geo::GenerationGeo,
    /// counts from the statistics without the quads of graphs a query does not read
    pub counts: crate::sparql::stats::CountCache,
    /// the characteristic sets of the statistics by predicate, built on first use
    pub charsets: std::sync::OnceLock<crate::sparql::charsets::CharIndex>,
    /// the predicate patterns of the base index (see [`crate::patterns`])
    pub patterns: crate::patterns::Loaded,
    /// the reifier proposition-term index of the base index (see [`crate::reifiers`])
    pub reifiers: crate::reifiers::Loaded,
    /// cached id of `rdf:reifies` in this generation's vocab or delta vocab (`Id::UNDEF` when absent)
    pub(crate) rdf_reifies: AtomicU64,
    /// The ids of the base vocabulary's literals that `sparkles-reasoner`'s diagnostics
    /// found ill-typed for their own datatype, in id order, and whether the list is
    /// complete. The diagnostics fill it on first use and bound its length, and it lives
    /// as long as the generation. The lock is held while the list is built, so a second
    /// first use waits for the first instead of reading the vocabulary again.
    /// A private fork over the same base vocabulary shares it.
    pub ill_typed_literals: Arc<Mutex<Option<IllTypedLiterals>>>,
    /// where commits end in this generation's write-ahead log (`None` until built)
    pub(crate) wal_index: Mutex<Option<wal::WalIndex>>,
    /// a branch's linked generation: the upstream files it reads and its base delta
    pub(crate) link: Option<Arc<link::Linked>>,
    /// Owned cold-loader storage, excluding mapped files and globally shared caches.
    pub(crate) cold_bytes: u64,
}

impl Generation {
    fn empty(dvocab: DeltaVocab) -> Generation {
        Generation {
            uid: crate::index::next_uid(),
            name: "mem".into(),
            dir: None,
            vocab: Arc::new(Vocab::empty()),
            perms: Perm::ALL.iter().map(|&p| PermIndex::empty(p)).collect(),
            stats: Stats::default(),
            meta: IndexMeta::default(),
            dvocab,
            _tmp: None,
            _base: None,
            forked_at: 0,
            vectors: Default::default(),
            geo: Default::default(),
            counts: Default::default(),
            charsets: Default::default(),
            patterns: Default::default(),
            reifiers: crate::reifiers::Loaded::empty(),
            rdf_reifies: AtomicU64::new(Id::UNDEF.0),
            ill_typed_literals: Default::default(),
            wal_index: Mutex::new(None),
            link: None,
            cold_bytes: 0,
        }
    }

    fn memory_branch(base: &Arc<Generation>, vocab_len: u64) -> Generation {
        Self::memory_fork(base, base.dvocab.fork_memory(vocab_len), vocab_len)
    }

    /// A private generation that shares the immutable base index of `base` and names the
    /// terms added since through `dvocab`, a fork of `base`'s delta vocabulary whose
    /// first `forked_at` entries are those of `base`.
    fn memory_fork(base: &Arc<Generation>, dvocab: DeltaVocab, forked_at: u64) -> Generation {
        let raw = base.rdf_reifies.load(Ordering::Acquire);
        // The fork's own dictionary decides an id outside the base vocabulary: `base` may
        // since have given the id of a rolled-back term to another one.
        let rdf_reifies = if raw == RDF_REIFIES_UNRESOLVED || Id(raw).tag() == Tag::Vocab {
            raw
        } else {
            dvocab
                .find(crate::reifiers::RDF_REIFIES_KEY)
                .map_or(Id::UNDEF.0, |id| Id::delta(id).0)
        };
        Generation {
            uid: crate::index::next_uid(),
            name: "mem".into(),
            dir: None,
            vocab: base.vocab.clone(),
            perms: base.perms.clone(),
            stats: base.stats.clone(),
            meta: base.meta.clone(),
            dvocab,
            _tmp: None,
            _base: Some(base.clone()),
            forked_at,
            vectors: Default::default(),
            geo: Default::default(),
            counts: Default::default(),
            charsets: Default::default(),
            patterns: base.patterns.clone(),
            reifiers: base.reifiers.clone(),
            rdf_reifies: AtomicU64::new(rdf_reifies),
            ill_typed_literals: base.ill_typed_literals.clone(),
            wal_index: Mutex::new(None),
            link: None,
            cold_bytes: 0,
        }
    }

    /// A generation no longer written (not `CURRENT`), opened for reading past states.
    pub(crate) fn open_sealed(dir: &Path, name: &str) -> Result<Generation> {
        let written_by = dir.parent().and_then(commit::read_written_by);
        Ok(Self::open_sealed_with(
            dir,
            name,
            written_by.as_deref(),
            &mut crate::budgeted::Unlimited,
        )?
        .value)
    }

    fn open(dir: &Path, name: &str, persistent: bool) -> Result<Generation> {
        let dvocab = if persistent {
            DeltaVocab::open(&dir.join("delta.vocab"))?
        } else {
            DeltaVocab::in_memory()
        };
        Self::open_with(dir, name, dvocab)
    }

    /// How the generation's vocabulary stores its suffixes. A partitioned vocabulary
    /// without terms has no file that shows it, so its directory records the codec.
    pub fn vocab_codec(&self) -> crate::builder::VocabCodec {
        if let Some(d) = &self.meta.directory {
            return d.vocab_codec();
        }
        if self.vocab.is_fsst() {
            crate::builder::VocabCodec::Fsst
        } else {
            crate::builder::VocabCodec::Front
        }
    }

    fn open_with(dir: &Path, name: &str, dvocab: DeltaVocab) -> Result<Generation> {
        // the database's directory holds the generation (a branch's holds its own)
        let written_by = dir.parent().and_then(commit::read_written_by);
        Ok(Self::open_base_with(
            dir,
            name,
            written_by.as_deref(),
            Some(cold::Loaded {
                value: dvocab,
                charge: 0,
            }),
            &mut crate::budgeted::Unlimited,
        )?
        .value)
    }

    /// Whether `id` names a stored RDF 1.2 triple term, checked without reconstructing
    /// base vocabulary keys.
    pub fn is_triple_term(&self, id: Id) -> Result<bool> {
        self.is_triple_term_with(id, &crate::budgeted::Unlimited, 0)
    }

    /// Whether `id` names a stored triple term, checked cheaply without reconstructing
    /// base vocabulary keys.
    fn is_triple_term_with<C: crate::budgeted::Control>(
        &self,
        id: Id,
        limit: &C,
        held: u64,
    ) -> Result<bool> {
        match id.tag() {
            Tag::Vocab => Ok(self.vocab.is_triple(id)),
            Tag::Delta => self.dvocab.with_control(limit, held, |d| {
                Ok(d.get(id.payload())
                    .is_some_and(|key| key.first() == Some(&b'(')))
            }),
            _ => Ok(false),
        }
    }

    /// Resolve `rdf:reifies` once on a cold-opened generation, caching either its ID or
    /// `Id::UNDEF` (cold-opened generations are immutable and read-only).
    fn resolve_rdf_reifies_with<C: crate::budgeted::Control>(
        &self,
        limit: &C,
        held: u64,
    ) -> Result<u64> {
        let found = if C::CHECKS {
            if let Ok(id) = self
                .vocab
                .find_exact_controlled(crate::reifiers::RDF_REIFIES_KEY, |_| limit.check(held))?
            {
                self.vocab.id_for_rank(crate::vocab::VocabRank(id))
            } else {
                self.dvocab
                    .with_control(limit, held, |d| {
                        Ok(
                            d.find_prepared(crate::reifiers::RDF_REIFIES_KEY, d.len(), |_| {
                                limit.check(held)
                            })?
                            .map(Id::delta),
                        )
                    })?
                    .unwrap_or(Id::UNDEF)
            }
        } else {
            self.vocab
                .find_id(crate::reifiers::RDF_REIFIES_KEY)
                .or_else(|| {
                    self.dvocab
                        .find(crate::reifiers::RDF_REIFIES_KEY)
                        .map(Id::delta)
                })
                .unwrap_or(Id::UNDEF)
        };
        self.rdf_reifies.store(found.0, Ordering::Release);
        Ok(found.0)
    }

    /// When `pred` is `rdf:reifies` and `obj` is a stored triple term, return the distinct
    /// 64-bit hashes of its IRI subject and IRI object, respecting replay control `limit`
    /// with `held` bytes already committed.
    pub(crate) fn is_rdf_reifies_triple_with<C: crate::budgeted::Control>(
        &self,
        pred: Id,
        obj: Id,
        limit: &C,
        held: u64,
    ) -> Result<Option<crate::reifiers::TermHashes>> {
        let mut cached = self.rdf_reifies.load(Ordering::Acquire);
        if cached == RDF_REIFIES_UNRESOLVED {
            // Cold-opened generation: avoid touching vocab during cold open; resolve
            // `rdf:reifies` once when replay actually encounters a triple-term object.
            if !self.is_triple_term_with(obj, limit, held)? {
                return Ok(None);
            }
            cached = self.resolve_rdf_reifies_with(limit, held)?;
        }
        if cached == Id::UNDEF.0 || pred.0 != cached {
            return Ok(None);
        }
        self.triple_term_hashes_with(obj, limit, held)
    }

    /// When `pred` is `rdf:reifies` and `obj` is a stored triple term, return the distinct
    /// 64-bit hashes of its IRI subject and IRI object.
    #[inline]
    pub(crate) fn is_rdf_reifies_triple(
        &self,
        pred: Id,
        obj: Id,
    ) -> Option<crate::reifiers::TermHashes> {
        self.is_rdf_reifies_triple_with(pred, obj, &crate::budgeted::Unlimited, 0)
            .ok()
            .flatten()
    }

    /// Controlled variant of [`Self::is_rdf_reifies_triple`] governed by a
    /// [`crate::access::Preparation`].
    pub(crate) fn is_rdf_reifies_triple_prepared(
        &self,
        pred: Id,
        obj: Id,
        preparation: &crate::access::Preparation,
    ) -> Result<Option<crate::reifiers::TermHashes>> {
        preparation.check()?;
        let mut cached = self.rdf_reifies.load(Ordering::Acquire);
        if cached == RDF_REIFIES_UNRESOLVED {
            let is_triple = match obj.tag() {
                Tag::Vocab => self.vocab.is_triple(obj),
                Tag::Delta => self.dvocab.with_prepared(preparation, |d| {
                    Ok(d.get(obj.payload())
                        .is_some_and(|key| key.first() == Some(&b'(')))
                })?,
                _ => false,
            };
            if !is_triple {
                return Ok(None);
            }
            let found = if let Ok(id) = self
                .vocab
                .find_exact_controlled(crate::reifiers::RDF_REIFIES_KEY, |phase| {
                    preparation.checkpoint(phase)
                })? {
                self.vocab.id_for_rank(crate::vocab::VocabRank(id))
            } else {
                self.dvocab
                    .with_prepared(preparation, |d| {
                        Ok(
                            d.find_prepared(crate::reifiers::RDF_REIFIES_KEY, d.len(), |_| {
                                preparation.check()
                            })?
                            .map(Id::delta),
                        )
                    })?
                    .unwrap_or(Id::UNDEF)
            };
            self.rdf_reifies.store(found.0, Ordering::Release);
            cached = found.0;
        }
        if cached == Id::UNDEF.0 || pred.0 != cached {
            return Ok(None);
        }
        match obj.tag() {
            Tag::Vocab if self.vocab.is_triple(obj) => {
                let mut workspace = preparation.reserve(0)?;
                Ok(self
                    .vocab
                    .get_with_controlled(
                        self.vocab.rank_or_end(obj).0,
                        |bytes| {
                            workspace.grow_to((bytes as u64).saturating_mul(2).saturating_add(256))
                        },
                        |phase| preparation.checkpoint(phase),
                        |key| {
                            crate::reifiers::triple_key_term_hashes_controlled(key, || {
                                preparation.check()
                            })
                        },
                    )?
                    .transpose()?
                    .flatten())
            }
            Tag::Delta => self.dvocab.with_prepared(preparation, |d| {
                let Some(key) = d.get(obj.payload()) else {
                    return Ok(None);
                };
                crate::reifiers::triple_key_term_hashes_controlled(key, || preparation.check())
            }),
            _ => Ok(None),
        }
    }

    /// A bad offset during a base probe must never authorize a second id
    /// for the same term. Only an ordinary insertion point permits a delta write.
    fn base_id_for_write(&self, key: &[u8]) -> Result<Option<Id>> {
        Ok(self
            .vocab
            .find_exact_controlled(key, |_| Ok::<_, Error>(()))?
            .ok()
            .map(|i| self.vocab.id_for_rank(crate::vocab::VocabRank(i))))
    }

    fn intern_key(&self, key: &[u8]) -> Result<Id> {
        self.intern_key_with(key, || Ok(()))
    }

    fn intern_key_with(&self, key: &[u8], admit: impl FnOnce() -> Result<()>) -> Result<Id> {
        if let Some(id) = self.base_id_for_write(key)? {
            return Ok(id);
        }
        admit()?;
        self.intern_base_miss(key)
    }

    fn intern_base_miss(&self, key: &[u8]) -> Result<Id> {
        let id = Id::delta(self.dvocab.insert(key)?);
        if key == crate::reifiers::RDF_REIFIES_KEY {
            self.rdf_reifies.store(id.0, Ordering::Release);
        }
        Ok(id)
    }

    /// Roll back delta vocabulary entries added since `mark`, invalidating the cached
    /// `rdf:reifies` delta ID whenever it falls in the truncated range.
    pub(crate) fn rollback_dvocab(&self, mark: &crate::vocab::VocabMark) -> Result<()> {
        let raw = self.rdf_reifies.load(Ordering::Acquire);
        if raw != RDF_REIFIES_UNRESOLVED {
            let cached = Id(raw);
            if cached.tag() == Tag::Delta && cached.payload() >= mark.entries() {
                self.rdf_reifies.store(Id::UNDEF.0, Ordering::Release);
            }
        }
        self.dvocab.rollback(mark)
    }

    /// Extract the distinct 64-bit hashes of the IRI subject and IRI object of a stored
    /// triple-term id, returning `None` when `id` is not a triple term.
    pub(crate) fn triple_term_hashes_with<C: crate::budgeted::Control>(
        &self,
        id: Id,
        limit: &C,
        held: u64,
    ) -> Result<Option<crate::reifiers::TermHashes>> {
        match id.tag() {
            Tag::Vocab if self.vocab.is_triple(id) => {
                if C::CHECKS {
                    let scratch = std::cell::Cell::new(0u64);
                    Ok(self
                        .vocab
                        .get_with_controlled_capacity_checked(
                            self.vocab.rank_or_end(id),
                            |old, new| {
                                let peak = (old as u64).saturating_add(new as u64);
                                limit.check(held.saturating_add(peak))
                            },
                            |cap| {
                                scratch.set(cap as u64);
                                limit.check(held.saturating_add(scratch.get()))
                            },
                            |_| limit.check(held.saturating_add(scratch.get())),
                            |key| {
                                crate::reifiers::triple_key_term_hashes_controlled(key, || {
                                    limit.check(held.saturating_add(scratch.get()))
                                })
                            },
                        )?
                        .flatten())
                } else {
                    Ok(self
                        .vocab
                        .get_with_checked(
                            self.vocab.rank_or_end(id),
                            |_| Ok::<(), ()>(()),
                            crate::reifiers::triple_key_term_hashes,
                        )
                        .ok()
                        .flatten()
                        .flatten())
                }
            }
            Tag::Delta => {
                if C::CHECKS {
                    self.dvocab.with_control(limit, held, |d| {
                        let Some(key) = d.get(id.payload()) else {
                            return Ok(None);
                        };
                        crate::reifiers::triple_key_term_hashes_controlled(key, || {
                            limit.check(held)
                        })
                    })
                } else {
                    Ok(self.dvocab.with(|d| {
                        d.get(id.payload())
                            .and_then(crate::reifiers::triple_key_term_hashes)
                    }))
                }
            }
            _ => Ok(None),
        }
    }

    #[inline]
    pub fn perm(&self, p: Perm) -> &PermIndex {
        &self.perms[p.index()]
    }

    pub fn disk_bytes(&self) -> u64 {
        self.vocab.disk_bytes()
            + self.perms.iter().map(|p| p.disk_bytes()).sum::<u64>()
            + self.reifiers.disk_bytes()
    }

    /// The most bytes a rebuild of the same quads writes. A base with virtual GSPO is
    /// charged for that order as well, since the first quad of a named graph makes the
    /// rebuild write it.
    pub(crate) fn rebuilt_bytes(&self) -> u64 {
        let gspo = if self.meta.virtual_gspo() {
            self.perm(Perm::Spo).disk_bytes()
        } else {
            0
        };
        self.disk_bytes().saturating_add(gspo)
    }
}

/// Inserted / deleted quads per permutation (keys in permutation order).
#[derive(Clone, Default)]
pub struct Delta {
    pub ins: [KeySet; 7],
    pub del: [KeySet; 7],
    /// Inserted `rdf:reifies` triple-term quads indexed as `[graph, term_hash, reifier, triple_term]`.
    pub reifiers_ins: KeySet,
    /// the planner's statistics of the inserted quads, by predicate, kept up to date by
    /// each write ([`Delta::insert_quad`], [`Delta::remove_inserted`])
    predicates: pmap::PMap<u64, DeltaPredicate>,
    // Keep the private statistics nodes admitted even if every public set is replaced.
    session_hold: Option<Arc<crate::access::Reservation>>,
}

/// Statistics of the quads a delta inserted with one predicate: their number and the
/// numbers of distinct (predicate, subject) and (predicate, object) pairs among them.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DeltaPredicate {
    pub count: u64,
    pub distinct_subjects: u64,
    pub distinct_objects: u64,
}

impl Delta {
    pub(crate) fn retain_session_mask(&mut self, hold: Arc<crate::access::Reservation>) {
        for set in self
            .ins
            .iter_mut()
            .chain(&mut self.del)
            .chain(std::iter::once(&mut self.reifiers_ins))
        {
            set.session_hold = Some(hold.clone());
        }
        self.session_hold = Some(hold);
    }

    /// Call `f` with each quad whose presence differs between the views that this delta
    /// and `other` give over one base generation, until `f` returns false, and say whether
    /// `f` saw them all. A quad differs when one delta inserts it and the other does not,
    /// or one deletes it and the other does not, so a quad can come twice, once from each.
    /// The walk passes over the key-set leaves the two deltas share (see
    /// [`KeySet::symmetric_difference`]), so two snapshots of one store compare in time
    /// proportional to their deltas' leaves and the writes between them.
    pub fn changes_since(&self, other: &Delta, f: impl FnMut(&[Id; 4]) -> bool) -> bool {
        Self::changes_between(self.change_keys(), other.change_keys(), f)
    }

    pub(crate) fn change_keys(&self) -> [&KeySet; 2] {
        let i = Perm::Gspo.index();
        [&self.ins[i], &self.del[i]]
    }

    pub(crate) fn changes_between(
        [ins, del]: [&KeySet; 2],
        [other_ins, other_del]: [&KeySet; 2],
        mut f: impl FnMut(&[Id; 4]) -> bool,
    ) -> bool {
        ins.symmetric_difference(other_ins, |k| f(&Perm::Gspo.to_quad(k)))
            && del.symmetric_difference(other_del, |k| f(&Perm::Gspo.to_quad(k)))
    }

    /// Whether the inserted keys of `perm` (PSO or POS) hold one starting with `a, b`.
    fn ins_pair(&self, perm: Perm, a: u64, b: u64) -> bool {
        self.ins[perm.index()].intersects([a, b, 0, 0]..=[a, b, u64::MAX, u64::MAX])
    }

    /// Add `q`, which is not in the base, to the inserted quads. Returns whether `q` was new.
    fn insert_quad(&mut self, q: &[Id; 4]) -> bool {
        if *crate::format6::runs::WRITE {
            let (added, new_s, new_o) = keyset::insert_quad(&mut self.ins, q, &mut ());
            if added {
                let e = self.predicates.get_or_insert_with(q[1].0, Default::default);
                e.count += 1;
                e.distinct_subjects += new_s as u64;
                e.distinct_objects += new_o as u64;
            }
            return added;
        }
        // whether the (predicate, subject) and (predicate, object) pairs are new, read
        // off the keys next to the quad's in PSO and POS
        let (mut new_s, mut new_o, mut added) = (false, false, false);
        for perm in Perm::ALL {
            let k = perm.to_key(q);
            let set = &mut self.ins[perm.index()];
            match perm {
                Perm::Pso | Perm::Pos => {
                    let shares = set.insert_sharing(k, 2);
                    added |= shares.is_some();
                    let new = shares == Some(false);
                    if perm == Perm::Pso {
                        new_s = new;
                    } else {
                        new_o = new;
                    }
                }
                _ => added |= set.insert(k),
            }
        }
        if added {
            let e = self.predicates.get_or_insert_with(q[1].0, Default::default);
            e.count += 1;
            e.distinct_subjects += new_s as u64;
            e.distinct_objects += new_o as u64;
        }
        added
    }

    /// Like [`insert_quad`](Self::insert_quad), adding to `meter` the bytes of every
    /// `KeySet` node copied or created across the seven permutations.
    fn insert_quad_metered(&mut self, q: &[Id; 4], meter: &mut u64) -> bool {
        // Admitted overlays edit private leaves. They cannot extend a
        // snapshot's arena beyond the lifetime of their reservation.
        let (mut new_s, mut new_o, mut added) = (false, false, false);
        for perm in Perm::ALL {
            let k = perm.to_key(q);
            let set = &mut self.ins[perm.index()];
            match perm {
                Perm::Pso | Perm::Pos => {
                    let shares = set.insert_sharing_metered(k, 2, meter);
                    added |= shares.is_some();
                    let new = shares == Some(false);
                    if perm == Perm::Pso {
                        new_s = new;
                    } else {
                        new_o = new;
                    }
                }
                _ => added |= set.insert_metered(k, meter),
            }
        }
        if added {
            *meter = meter.saturating_add(self.predicates.mutation_cow_bound(&q[1].0, false));
            let e = self.predicates.get_or_insert_with(q[1].0, Default::default);
            e.count += 1;
            e.distinct_subjects += new_s as u64;
            e.distinct_objects += new_o as u64;
        }
        added
    }

    /// The bytes of the nodes that this delta has and `base`, the delta it was written
    /// from, has not (see [`KeySet::bytes_beside`]).
    pub(crate) fn bytes_beside(
        &self,
        base: &Delta,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<u64> {
        let mut bytes = self.predicates.bytes_beside(&base.predicates);
        let sets = self.ins.iter().zip(&base.ins);
        for (set, from) in sets
            .chain(self.del.iter().zip(&base.del))
            .chain(std::iter::once((&self.reifiers_ins, &base.reifiers_ins)))
        {
            bytes = bytes.saturating_add(set.bytes_beside(from, &mut check)?);
        }
        Ok(bytes)
    }

    /// The bytes of key-set nodes this delta alone owns, and their number: what writes
    /// to a clone of another delta copied or created (see [`KeySet::unshared_bytes`]).
    #[cfg(test)]
    pub(crate) fn unshared_bytes(
        &self,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<(u64, u64)> {
        let (mut bytes, mut nodes) = (0u64, 0u64);
        for set in self
            .ins
            .iter()
            .chain(&self.del)
            .chain(std::iter::once(&self.reifiers_ins))
        {
            let (b, n) = set.unshared_bytes(&mut check)?;
            bytes = bytes.saturating_add(b);
            nodes = nodes.saturating_add(n);
        }
        Ok((bytes, nodes))
    }

    /// An upper bound on the bytes of every node of the predicate statistics: each
    /// node holds at least one entry, and a node takes at most 8 KiB.
    pub(crate) fn predicate_bytes_bound(&self) -> u64 {
        const _: () =
            assert!(pmap::node_bound::<u64, DeltaPredicate, { pmap::LEAF_CAP }>() <= 8 << 10);
        (self.predicates.len() as u64)
            .saturating_mul(2)
            .saturating_add(2)
            .saturating_mul(8 << 10)
    }

    /// Lower the statistics of predicate `p` by `n` inserted quads taken out of every
    /// permutation, as [`remove_inserted_all_metered`](Self::remove_inserted_all_metered)
    /// does for the quads of one predicate: `subjects` and `objects` are their distinct
    /// values.
    /// `check` runs every 1024 values, and its error stops the update before the
    /// statistics change.
    pub(crate) fn forget_removed(
        &mut self,
        p: u64,
        n: u64,
        subjects: &[u64],
        objects: &[u64],
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.forget_with(p, n, subjects, objects, check)
    }

    /// Take `q`, which is not in the base, out of the inserted quads. Returns whether `q` was present.
    pub(crate) fn remove_inserted(&mut self, q: &[Id; 4]) -> bool {
        let mut removed = false;
        for perm in Perm::ALL {
            removed |= self.ins[perm.index()].remove(&perm.to_key(q));
        }
        if removed {
            let (s, p, o) = (q[0].0, q[1].0, q[2].0);
            self.forget(p, 1, &[s], &[o]);
        }
        removed
    }

    /// Like [`remove_inserted`](Self::remove_inserted), adding to `meter` the bytes of
    /// every `KeySet` node copied or grown across the seven permutations.
    fn remove_inserted_metered(&mut self, q: &[Id; 4], meter: &mut u64) -> bool {
        let mut removed = false;
        for perm in Perm::ALL {
            removed |= self.ins[perm.index()].remove_metered(&perm.to_key(q), meter);
        }
        if removed {
            let (s, p, o) = (q[0].0, q[1].0, q[2].0);
            let may_remove = self.predicates.get(&p).is_some_and(|dp| dp.count <= 1);
            *meter = meter.saturating_add(self.predicates.mutation_cow_bound(&p, may_remove));
            self.forget(p, 1, &[s], &[o]);
        }
        removed
    }

    /// Lower the statistics of predicate `p` by `n` removed quads, and by those of the
    /// `subjects` and `objects` of the removed quads that no inserted quad with `p` holds
    /// any longer.
    fn forget(&mut self, p: u64, n: u64, subjects: &[u64], objects: &[u64]) {
        self.forget_with(p, n, subjects, objects, &mut || Ok(()))
            .expect("an unchecked update cannot fail");
    }

    fn forget_with(
        &mut self,
        p: u64,
        n: u64,
        subjects: &[u64],
        objects: &[u64],
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut gone = |perm: Perm, values: &[u64]| -> Result<u64> {
            let mut count = 0u64;
            for (at, &value) in values.iter().enumerate() {
                if at.is_multiple_of(1024) {
                    check()?;
                }
                count += !self.ins_pair(perm, p, value) as u64;
            }
            Ok(count)
        };
        let gone_s = gone(Perm::Pso, subjects)?;
        let gone_o = gone(Perm::Pos, objects)?;
        if let Some(e) = self.predicates.get_mut(&p) {
            e.count = e.count.saturating_sub(n);
            e.distinct_subjects = e.distinct_subjects.saturating_sub(gone_s);
            e.distinct_objects = e.distinct_objects.saturating_sub(gone_o);
            if e.count == 0 {
                self.predicates.remove(&p);
            }
        }
        Ok(())
    }

    /// Take the inserted quads `qs` out of the delta at once (a triple-level access
    /// view's hidden quads). Every one of them is an inserted quad.
    /// Returns the bytes of the key-set nodes the removals copied or grew.
    pub(crate) fn remove_inserted_all_metered(&mut self, qs: &[[Id; 4]]) -> u64 {
        use rayon::prelude::*;
        let sets: Vec<(KeySet, u64)> = Perm::ALL
            .par_iter()
            .map(|&perm| {
                let mut set = self.ins[perm.index()].clone();
                let mut allocated = 0u64;
                for q in qs {
                    set.remove_metered(&perm.to_key(q), &mut allocated);
                }
                (set, allocated)
            })
            .collect();
        let mut allocated = 0u64;
        for (i, (set, bytes)) in sets.into_iter().enumerate() {
            self.ins[i] = set;
            allocated = allocated.saturating_add(bytes);
        }
        // by predicate: the quads removed, and the distinct subjects and objects
        let mut by_p: BTreeMap<u64, (u64, Vec<u64>, Vec<u64>)> = BTreeMap::new();
        for q in qs {
            let e = by_p.entry(q[1].0).or_default();
            e.0 += 1;
            e.1.push(q[0].0);
            e.2.push(q[2].0);
        }
        for (p, (n, mut ss, mut os)) in by_p {
            ss.sort_unstable();
            ss.dedup();
            os.sort_unstable();
            os.dedup();
            self.forget(p, n, &ss, &os);
        }
        allocated
    }

    /// The statistics of the inserted quads with predicate `p`.
    pub fn predicate(&self, p: u64) -> Option<&DeltaPredicate> {
        self.predicates.get(&p)
    }

    /// The statistics of the inserted quads of every predicate, in id order.
    pub fn predicate_stats(&self) -> impl Iterator<Item = (u64, &DeltaPredicate)> + '_ {
        self.predicates.iter().map(|(p, s)| (*p, s))
    }

    /// The statistics by predicate worked out from the inserted keys (what
    /// [`predicate`](Self::predicate) keeps up to date), for checks.
    pub fn predicates_from_keys(&self) -> BTreeMap<u64, DeltaPredicate> {
        let mut m: BTreeMap<u64, DeltaPredicate> = BTreeMap::new();
        let mut prev: Option<Key> = None;
        for k in self.ins[Perm::Pso.index()].values([0; 4], [u64::MAX; 4]) {
            let e = m.entry(k[0]).or_default();
            e.count += 1;
            if prev.is_none_or(|q| q[0] != k[0] || q[1] != k[1]) {
                e.distinct_subjects += 1;
            }
            prev = Some(k);
        }
        prev = None;
        for k in self.ins[Perm::Pos.index()].values([0; 4], [u64::MAX; 4]) {
            if prev.is_none_or(|q| q[0] != k[0] || q[1] != k[1])
                && let Some(e) = m.get_mut(&k[0])
            {
                e.distinct_objects += 1;
            }
            prev = Some(k);
        }
        m
    }

    /// Whether the kept statistics agree with the inserted keys.
    pub fn predicates_consistent(&self) -> bool {
        let kept: BTreeMap<u64, DeltaPredicate> =
            self.predicates.iter().map(|(p, s)| (*p, *s)).collect();
        kept == self.predicates_from_keys()
    }

    pub fn inserts(&self) -> usize {
        self.ins[0].len()
    }
    pub fn deletes(&self) -> usize {
        self.del[0].len()
    }
    pub fn is_empty(&self) -> bool {
        self.ins[0].is_empty() && self.del[0].is_empty()
    }
    /// The keys of `set` that start with `prefix`, in order.
    pub(crate) fn range<'a>(set: &'a KeySet, prefix: &[u64]) -> impl Iterator<Item = &'a Key> + 'a {
        Self::key_range(set, pad(prefix, 0), pad(prefix, u64::MAX))
    }
    pub(crate) fn key_range(set: &KeySet, lo: Key, hi: Key) -> crate::store::keyset::Iter<'_> {
        set.range(lo..=hi)
    }
    /// The number of keys of `set` that start with `prefix` (two tree descents).
    pub(crate) fn count_prefix(set: &KeySet, prefix: &[u64]) -> u64 {
        set.count_between(&pad(prefix, 0), &pad(prefix, u64::MAX)) as u64
    }
}

/// A consistent, immutable view of the store.
///
/// Retaining a `Snapshot` (or cloning its `generation` or `delta` fields) pins the
/// generation and delta storage it references until dropped. Internal count caches and
/// triple-level access masks are crate-private so callers cannot retain them apart from
/// the snapshot or forge an uncredited mask:
///
/// ```compile_fail
/// use sparkles_core::store::Snapshot;
/// fn escape_mask(snap: &Snapshot) {
///     let _ = snap.mask.clone();
/// }
/// ```
///
/// ```compile_fail
/// use sparkles_core::store::Snapshot;
/// fn escape_counts(snap: &Snapshot) {
///     let _ = snap.counts.clone();
/// }
/// ```
#[derive(Clone)]
pub struct Snapshot {
    pub(crate) derived: Option<Arc<DerivedLayer>>,
    /// Dataset family identity (shared by its branches and derived views).
    pub dataset_id: uuid::Uuid,
    /// Logical branch identity (dataset id for `main`, branch UUID for a branch).
    pub branch_id: uuid::Uuid,
    /// The branch identity set when this snapshot was constructed, for provenance:
    /// `holds_state` checks it so that cloning a sibling's snapshot and overwriting
    /// its public `branch_id` is rejected.
    pub(crate) origin_branch_id: uuid::Uuid,
    pub generation: Arc<Generation>,
    pub delta: Delta,
    pub version: u64,
    pub cache: Arc<BlockCache>,
    /// query result cache shared by all snapshots of the store
    pub results: Arc<crate::sparql::cache::ResultCache>,
    /// Whether committed-view identity safely keys result and projection caches.
    /// Uncommitted and synthetic views must not read or populate those caches.
    /// This does not control the block cache.
    pub cacheable: bool,
    /// delta-vocabulary size visible to this snapshot
    pub dvocab_len: u64,
    /// the commit (`seq`) this snapshot reflects
    pub commit: u64,
    pub(crate) index_failures: Option<Arc<Vec<DegradedIndex>>>,
    /// full-text search state at this commit (datasets with full-text search)
    pub text: Option<Arc<crate::text::TextView>>,
    /// the spatial index as of this commit (datasets with a spatial index)
    pub geo: Option<Arc<crate::geo::GeoView>>,
    pub union_default_graph: bool,
    /// How aggregates treat errors for queries on this snapshot that do not choose
    /// ([`StoreOptions::aggregate_errors`])
    pub aggregate_errors: crate::sparql::AggregateErrors,
    /// largest sum of input vertices of one geometry operation in queries on this
    /// snapshot ([`StoreOptions::geo_op_vertices`])
    pub geo_op_vertices: u64,
    /// a past state (see [`Store::snapshot_at`]), not the live one
    pub historical: bool,
    /// exact counts from the statistics corrected for this snapshot's delta, worked out
    /// once per snapshot
    pub(crate) counts: Arc<crate::sparql::stats::CountCache>,
    /// the quads a triple-level access view hides, when this snapshot is such a view's
    /// (they are in the delta as deletions; see [`crate::access::triples`])
    pub(crate) mask: Option<Arc<crate::access::Mask>>,
    /// shared history-cache budget hold carried by a cached historical snapshot and
    /// any derived masked snapshot sharing its persistent delta nodes
    pub(crate) history_charge: Option<Arc<caches::BudgetHold>>,
    /// the store's change log, which history queries read (see [`ChangeLog`])
    pub change_log: Option<Arc<ChangeLog>>,
    /// Live family managed-graph registry, shared without holding `Family` or its lock.
    pub(crate) managed: Option<Arc<family::ManagedSlot>>,
    /// Pinned historical evidence visibility config resolved from configuration history.
    pub(crate) pinned_evidence: Option<crate::access::triples::evidence::EvidenceConfig>,
    /// Managed publication generation paired with `pinned_evidence` when pinned from live head.
    pub(crate) pinned_managed_generation: Option<u64>,
    /// Non-owning handle to the originating branch's retained history for exact
    /// same-branch `ev:StoredFact` verification without retaining `Family`.
    pub(crate) history_origin: Option<evidence_view::HistoryOriginHandle>,
    /// Opaque ownership handles pinning cached shared overlays attached to this snapshot
    /// so cache accounting observes live readers until the snapshot drops.
    pub(crate) overlay_holds: Option<Arc<Vec<Arc<dyn std::any::Any + Send + Sync>>>>,
    /// True once an overlay restored a base quad by removing it from `delta.del`, so
    /// later overlays on the same view must probe the base index even if `absent` is true.
    pub(crate) restored_base: bool,
}

/// An immutable, store-stable overlay of derived default-graph triples, pre-indexed as a
/// persistent [`Delta`] so queries hitting the derived-table cache can attach it without
/// copying every fact or rebuilding all seven permutation trees per query.
#[derive(Clone)]
pub struct SharedOverlay {
    /// Sorted, deduplicated `[s, p, o]` triples in POS order `(p, o, s)`.
    pub facts: Arc<Vec<[u64; 3]>>,
    /// Pre-built persistent `Delta` containing `facts` in `Id::DEFAULT_GRAPH`.
    pub(crate) delta: Delta,
    /// Estimated retained heap bytes of `delta` (excluding `facts`).
    pub delta_bytes: u64,
}

impl std::fmt::Debug for SharedOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedOverlay")
            .field("facts_len", &self.facts.len())
            .field("delta_bytes", &self.delta_bytes)
            .finish()
    }
}

impl SharedOverlay {
    /// Build a [`SharedOverlay`] from strictly ascending, deduplicated POS-ordered
    /// `[s, p, o]` triples (ordered by `(t[1], t[2], t[0])`) whose IDs are store-stable.
    ///
    /// Returns `Ok(None)` when any triple has predicate `rdf:reifies`, so optional cache
    /// indexing never decodes stored RDF-star triple terms outside a query's ledger.
    pub fn try_from_sorted_pos_triples(
        generation: &Generation,
        facts: Arc<Vec<[u64; 3]>>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<SharedOverlay>> {
        check()?;
        if facts.is_empty() {
            return Ok(Some(SharedOverlay {
                facts,
                delta: Delta::default(),
                delta_bytes: 0,
            }));
        }
        debug_assert!(
            facts
                .windows(2)
                .all(|w| (w[0][1], w[0][2], w[0][0]) < (w[1][1], w[1][2], w[1][0]))
        );
        // Skip optional SharedOverlay when any fact uses `rdf:reifies` so we never decode
        // stored RDF-star triple terms during cache construction.
        let mut reifies_id = generation.rdf_reifies.load(Ordering::Acquire);
        if reifies_id == RDF_REIFIES_UNRESOLVED {
            reifies_id = generation.resolve_rdf_reifies_with(&crate::budgeted::Unlimited, 0)?;
        }
        if reifies_id != Id::UNDEF.0 && facts.binary_search_by_key(&reifies_id, |t| t[1]).is_ok() {
            return Ok(None);
        }
        let g = Id::DEFAULT_GRAPH.0;
        let mut buf: Vec<Key> = Vec::with_capacity(facts.len());
        let mut ins: [KeySet; 7] = std::array::from_fn(|_| KeySet::new());
        let mut delta_bytes = 0u64;

        // 1. POS: `facts` is already sorted by (p, o, s); collect distinct_objects per p.
        let mut preds: Vec<(u64, DeltaPredicate)> = Vec::new();
        let mut prev_po: Option<(u64, u64)> = None;
        for (i, t) in facts.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            buf.push([t[1], t[2], t[0], g]);
            let po = (t[1], t[2]);
            if prev_po.is_none_or(|prev| prev.0 != po.0) {
                preds.push((
                    po.0,
                    DeltaPredicate {
                        count: 1,
                        distinct_subjects: 0,
                        distinct_objects: 1,
                    },
                ));
            } else {
                let last = preds.last_mut().expect("predicate pushed");
                last.1.count += 1;
                if prev_po.is_none_or(|prev| prev != po) {
                    last.1.distinct_objects += 1;
                }
            }
            prev_po = Some(po);
        }
        let (ks, b) = KeySet::from_sorted_dedup_checked(&buf, check)?;
        ins[Perm::Pos.index()] = ks;
        delta_bytes = delta_bytes.saturating_add(b);

        // 2. PSO: sort by (p, s, o) and count distinct_subjects per p.
        check()?;
        buf.clear();
        for (i, t) in facts.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            buf.push([t[1], t[0], t[2], g]);
        }
        check()?;
        buf.sort_unstable();
        let mut pi = 0usize;
        let mut prev_ps: Option<(u64, u64)> = None;
        for (i, k) in buf.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            let ps = (k[0], k[1]);
            while pi < preds.len() && preds[pi].0 < ps.0 {
                pi += 1;
            }
            if prev_ps.is_none_or(|prev| prev != ps) && pi < preds.len() && preds[pi].0 == ps.0 {
                preds[pi].1.distinct_subjects += 1;
            }
            prev_ps = Some(ps);
        }
        let (ks, b) = KeySet::from_sorted_dedup_checked(&buf, check)?;
        ins[Perm::Pso.index()] = ks;
        delta_bytes = delta_bytes.saturating_add(b);

        // 3. SPO, then 4. GSPO (same order since graph is constant Id::DEFAULT_GRAPH).
        check()?;
        buf.clear();
        for (i, t) in facts.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            buf.push([t[0], t[1], t[2], g]);
        }
        check()?;
        buf.sort_unstable();
        let (ks, b) = KeySet::from_sorted_dedup_checked(&buf, check)?;
        ins[Perm::Spo.index()] = ks;
        delta_bytes = delta_bytes.saturating_add(b);

        check()?;
        for (i, k) in buf.iter_mut().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            *k = [g, k[0], k[1], k[2]];
        }
        let (ks, b) = KeySet::from_sorted_dedup_checked(&buf, check)?;
        ins[Perm::Gspo.index()] = ks;
        delta_bytes = delta_bytes.saturating_add(b);

        // 5. SOP
        check()?;
        buf.clear();
        for (i, t) in facts.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            buf.push([t[0], t[2], t[1], g]);
        }
        check()?;
        buf.sort_unstable();
        let (ks, b) = KeySet::from_sorted_dedup_checked(&buf, check)?;
        ins[Perm::Sop.index()] = ks;
        delta_bytes = delta_bytes.saturating_add(b);

        // 6. OSP
        check()?;
        buf.clear();
        for (i, t) in facts.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            buf.push([t[2], t[0], t[1], g]);
        }
        check()?;
        buf.sort_unstable();
        let (ks, b) = KeySet::from_sorted_dedup_checked(&buf, check)?;
        ins[Perm::Osp.index()] = ks;
        delta_bytes = delta_bytes.saturating_add(b);

        // 7. OPS
        check()?;
        buf.clear();
        for (i, t) in facts.iter().enumerate() {
            if i.is_multiple_of(4096) {
                check()?;
            }
            buf.push([t[2], t[1], t[0], g]);
        }
        check()?;
        buf.sort_unstable();
        let (ks, b) = KeySet::from_sorted_dedup_checked(&buf, check)?;
        ins[Perm::Ops.index()] = ks;
        delta_bytes = delta_bytes.saturating_add(b);

        // `preds` ascends strictly, as `facts` is ordered by predicate first
        let predicates = pmap::PMap::try_from_sorted_iter(preds, &mut *check)?;
        delta_bytes = delta_bytes.saturating_add(predicates.retained_bytes());

        Ok(Some(SharedOverlay {
            facts,
            delta: Delta {
                ins,
                del: Default::default(),
                reifiers_ins: KeySet::new(),
                predicates,
                session_hold: None,
            },
            delta_bytes,
        }))
    }

    /// Build a [`SharedOverlay`] from strictly ascending, deduplicated POS-ordered
    /// `[s, p, o]` triples without `rdf:reifies` facts (convenience wrapper for tests).
    pub fn from_sorted_pos_triples(
        generation: &Generation,
        facts: Arc<Vec<[u64; 3]>>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<SharedOverlay> {
        Ok(Self::try_from_sorted_pos_triples(generation, facts, check)?
            .expect("from_sorted_pos_triples called without rdf:reifies facts"))
    }

    pub fn len(&self) -> usize {
        self.facts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.facts.is_empty()
    }

    pub fn delta_bytes(&self) -> u64 {
        self.delta_bytes
    }
}

/// The kind of term an id stands for (see [`Snapshot::term_kind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TermKind {
    Iri,
    BNode,
    Literal,
    /// an RDF 1.2 triple term
    Triple,
    /// not a term of the store (UNDEF, specials, local ids)
    Other,
}

impl TermKind {
    /// The kind of a vocabulary key, from its first byte.
    fn of_key_byte(b: u8) -> TermKind {
        match b {
            b'<' => TermKind::Iri,
            b'"' => TermKind::Literal,
            b'(' => TermKind::Triple,
            b'_' => TermKind::BNode,
            _ => TermKind::Other,
        }
    }
}

/// The most delta keys that [`Snapshot::par_blocks_in_ranges`] merges into the blocks of
/// one read. At this bound the lists of keys per block take 2 MiB, and the copies of the
/// changed blocks hold at most these rows beyond the rows of the blocks themselves.
pub const MAX_PAR_DELTA_KEYS: usize = 1 << 16;

/// The first row in `[s, e)` of a block with every column decoded whose key is not less
/// than `k`.
fn first_row_from(b: &Block, s: usize, e: usize, k: &Key) -> usize {
    let (mut lo, mut hi) = (s, e);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if b.key(mid) < *k {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// A contiguous run of rows produced by a scan.
pub enum Chunk<'a> {
    /// rows `[start, end)` of a base block (no delta changes in between)
    Block(&'a Block, usize, usize),
    /// a single row from a merge with the delta
    Row(Key),
}

impl Snapshot {
    /// Active evidence review-policy configuration governing support-aware visibility of
    /// accepted projections on this snapshot, or [`EvidenceConfig::Unavailable`] when the
    /// governing registry or historical configuration cannot be verified.
    pub(crate) fn evidence_projection_config(
        &self,
    ) -> crate::access::triples::evidence::EvidenceConfig {
        if let Some(pinned) = &self.pinned_evidence {
            return pinned.clone();
        }
        let state = self.managed.as_ref().and_then(|m| m.load_full());
        Self::evidence_config_of_state(state.as_deref())
    }

    pub(crate) fn evidence_config_of_state(
        state: Option<&crate::managed::ManagedState>,
    ) -> crate::access::triples::evidence::EvidenceConfig {
        use crate::access::triples::evidence::EvidenceConfig;
        match state {
            None => EvidenceConfig::None,
            Some(crate::managed::ManagedState::Installed(installed)) => {
                installed.evidence_visibility()
            }
            Some(crate::managed::ManagedState::Unavailable { reason, .. }) => {
                EvidenceConfig::Unavailable(reason.clone())
            }
        }
    }

    pub(crate) fn evidence_key_of_config(
        cfg: &crate::access::triples::evidence::EvidenceConfig,
    ) -> Option<String> {
        use crate::access::triples::evidence::EvidenceConfig;
        match cfg {
            EvidenceConfig::None => None,
            EvidenceConfig::Active(cfg) => Some(cfg.fingerprint.clone()),
            EvidenceConfig::Unavailable(_) => Some("unavailable".to_string()),
        }
    }

    /// Freeze this snapshot's live evidence projection visibility configuration and its
    /// paired managed publication generation into `pinned_evidence` /
    /// `pinned_managed_generation` from a single atomic registry load so subsequent reads
    /// and disclosure captures observe the exact coherent configuration governing the read.
    pub fn pin_live_evidence(self: &Arc<Self>) -> Arc<Self> {
        if self.pinned_evidence.is_some() {
            return Arc::clone(self);
        }
        let (generation, config) = match self.managed.as_ref().map(|m| m.load_version()) {
            Some(version) => (
                version.generation,
                Self::evidence_config_of_state(version.state.as_deref()),
            ),
            None => (0, crate::access::triples::evidence::EvidenceConfig::None),
        };
        Arc::new(Snapshot {
            pinned_evidence: Some(config),
            pinned_managed_generation: Some(generation),
            ..(**self).clone()
        })
    }

    /// Managed publication generation pinned on this snapshot, or the live family's current
    /// managed generation when unpinned.
    pub fn managed_generation(&self) -> u64 {
        if let Some(generation) = self.pinned_managed_generation {
            return generation;
        }
        self.managed.as_ref().map_or(0, |m| m.generation())
    }

    /// Atomically sample `(managed_generation, evidence_visibility_key)` from this
    /// snapshot's pinned configuration or a single live `ManagedVersion` load.
    pub fn evidence_visibility_stamp(&self) -> (u64, Option<String>) {
        if let Some(pinned) = &self.pinned_evidence {
            let generation = self
                .pinned_managed_generation
                .unwrap_or_else(|| self.managed.as_ref().map_or(0, |m| m.generation()));
            return (generation, Self::evidence_key_of_config(pinned));
        }
        let Some(version) = self.managed.as_ref().map(|m| m.load_version()) else {
            return (0, None);
        };
        let cfg = Self::evidence_config_of_state(version.state.as_deref());
        (version.generation, Self::evidence_key_of_config(&cfg))
    }

    /// Stable cache-key suffix capturing this snapshot's active support-aware projection
    /// visibility configuration, if any (or `"unavailable"` when fail-closed).
    pub fn evidence_visibility_key(&self) -> Option<String> {
        Self::evidence_key_of_config(&self.evidence_projection_config())
    }

    /// Whether support-aware projection visibility is active or unavailable (requiring
    /// masking or fail-closed refusal for restricted callers).
    pub fn has_evidence_projection_or_unavailable(&self) -> bool {
        !self.evidence_projection_config().is_none()
    }

    /// Whether `graph_iri` is a review-policy projection output graph on this snapshot or
    /// the snapshot's managed evidence configuration is unavailable (fail closed).
    pub fn is_evidence_output_or_unavailable(&self, graph_iri: &str) -> bool {
        use crate::access::triples::evidence::EvidenceConfig;
        match self.evidence_projection_config() {
            EvidenceConfig::None => false,
            EvidenceConfig::Active(cfg) => cfg.is_output_graph(graph_iri),
            EvidenceConfig::Unavailable(_) => true,
        }
    }

    /// Whether support-aware projection visibility restricts a caller with `access` on
    /// this snapshot or across the history range reachable from its dataset family.
    pub(crate) fn has_evidence_visibility_for_access(
        &self,
        access: &crate::access::GraphAccess,
    ) -> bool {
        use crate::access::triples::evidence::EvidenceConfig;
        if access.reads_everything() {
            return false;
        }
        let policy_matches = |cfg: &crate::access::triples::evidence::ProjectionConfig| {
            cfg.settings.policies.values().any(|p| {
                oxrdf::NamedNode::new(&p.output).map_or(true, |n| {
                    access.read.may_allow(Some(&oxrdf::Term::NamedNode(n)))
                })
            })
        };
        if let Some(pinned) = &self.pinned_evidence {
            match pinned {
                EvidenceConfig::Unavailable(_) => return true,
                EvidenceConfig::Active(cfg) if policy_matches(cfg) => return true,
                EvidenceConfig::Active(_) | EvidenceConfig::None => {}
            }
        }
        let Some(state) = self.managed.as_ref().and_then(|m| m.load_full()) else {
            return false;
        };
        match state.as_ref() {
            crate::managed::ManagedState::Unavailable { .. } => true,
            crate::managed::ManagedState::Installed(installed) => {
                if installed.may_have_evidence_history() {
                    return true;
                }
                match installed.evidence_visibility() {
                    EvidenceConfig::Unavailable(_) => true,
                    EvidenceConfig::Active(cfg) => policy_matches(&cfg),
                    EvidenceConfig::None => false,
                }
            }
        }
    }
    /// Whether this snapshot carries a triple-level access mask.
    pub fn has_mask(&self) -> bool {
        self.mask.is_some()
    }

    /// Process-unique identifier of this snapshot's triple-level access mask, if masked.
    pub fn mask_id(&self) -> Option<u64> {
        self.mask.as_ref().map(|m| m.id)
    }

    /// View key of this snapshot's triple-level access mask, if masked.
    pub fn mask_key(&self) -> Option<&str> {
        self.mask.as_ref().map(|m| m.key.as_str())
    }

    /// Number of quads hidden by this snapshot's triple-level access mask.
    pub fn hidden_quad_count(&self) -> usize {
        self.mask.as_ref().map_or(0, |m| m.hidden.len())
    }

    /// The same snapshot, reading through the block cache without filling it: for full
    /// scans such as exports, which would evict the blocks queries use.
    pub fn without_cache_fill(&self) -> Snapshot {
        Snapshot {
            cache: Arc::new(self.cache.read_through()),
            ..self.clone()
        }
    }

    #[inline]
    pub fn perm(&self, p: Perm) -> &PermIndex {
        self.generation.perm(p)
    }

    /// Planner statistics for a predicate: base-index statistics combined with the
    /// inserted quads of the delta (deleted quads are ignored — estimates only).
    pub fn predicate_stat(&self, p: u64) -> Option<crate::builder::PredicateStat> {
        let base = self.generation.stats.predicate(p).cloned();
        match (base, self.delta.predicate(p)) {
            (b, None) => b,
            (None, Some(d)) => Some(crate::builder::PredicateStat {
                p,
                count: d.count,
                distinct_subjects: d.distinct_subjects,
                distinct_objects: d.distinct_objects,
            }),
            (Some(mut b), Some(d)) => {
                b.count += d.count;
                b.distinct_subjects += d.distinct_subjects;
                b.distinct_objects += d.distinct_objects;
                Some(b)
            }
        }
    }

    /// Approximate number of quads (exact unless the delta is inconsistent).
    pub fn len(&self) -> u64 {
        self.generation.meta.quads + self.delta.inserts() as u64 - self.delta.deletes() as u64
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    // ---------------------------------------------------------------- terms ------

    /// Id of a term if it exists in this snapshot (inline, base vocab or delta vocab).
    pub fn lookup_term(&self, t: &Term) -> Option<Id> {
        match t {
            Term::BlankNode(b) => parse_bnode_label(b.as_str()),
            _ => {
                if let Some(id) = id::inline_id(t) {
                    return Some(id);
                }
                self.lookup_key(&id::term_key(t))
            }
        }
    }

    /// Id of a term if it exists in this snapshot, checking live controls and admitting
    /// the probe before allocating.
    pub fn lookup_term_controlled(
        &self,
        t: &Term,
        admit: &mut dyn FnMut(usize) -> Result<()>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Id>> {
        check()?;
        match t {
            Term::BlankNode(b) => Ok(parse_bnode_label(b.as_str())),
            _ => {
                if let Some(id) = id::inline_id(t) {
                    return Ok(Some(id));
                }
                let Some(len) = id::term_key_len(t.as_ref()) else {
                    admit(usize::MAX)?;
                    return Err(Error::invalid("term key length overflow"));
                };
                admit(len)?;
                check()?;
                let mut key = Vec::with_capacity(len);
                if key.capacity() > len {
                    admit(key.capacity())?;
                }
                id::write_term_ref_key(t.as_ref(), &mut key);
                debug_assert_eq!(key.len(), len);
                self.find_key_controlled(&key, check)
            }
        }
    }

    /// Id of an IRI if it exists in this snapshot, checking live controls and admitting
    /// the probe before allocating.
    pub fn lookup_iri_controlled(
        &self,
        iri: &str,
        admit: &mut dyn FnMut(usize) -> Result<()>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Id>> {
        check()?;
        let Some(len) = iri.len().checked_add(1) else {
            admit(usize::MAX)?;
            return Err(Error::invalid("IRI key length overflow"));
        };
        admit(len)?;
        check()?;
        let mut key = Vec::with_capacity(len);
        if key.capacity() > len {
            admit(key.capacity())?;
        }
        key.push(b'<');
        key.extend_from_slice(iri.as_bytes());
        debug_assert_eq!(key.len(), len);
        self.find_key_controlled(&key, check)
    }

    /// Id of a vocabulary key if it exists in this snapshot, checking live controls.
    /// The allocation callbacks are retained for callers of this API. The search
    /// compares directly against the supplied key and needs no reconstruction buffer.
    pub fn lookup_key_controlled<E: From<Error>>(
        &self,
        key: &[u8],
        _grow: impl FnMut(usize, usize) -> std::result::Result<(), E>,
        _settled: impl FnMut(usize) -> std::result::Result<(), E>,
        check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Option<Id>, E> {
        self.find_key_controlled(key, check)
    }

    fn find_key_controlled<E: From<Error>>(
        &self,
        key: &[u8],
        mut check: impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<Option<Id>, E> {
        check()?;
        let found = match self
            .generation
            .vocab
            .find_exact_controlled(key, |_| check())?
        {
            Ok(i) => Some(
                self.generation
                    .vocab
                    .id_for_rank(crate::vocab::VocabRank(i)),
            ),
            Err(_) => self
                .generation
                .dvocab
                .find_prepared(key, self.dvocab_len, &mut check)?
                .map(Id::delta),
        };
        check()?;
        Ok(found)
    }

    pub fn runs_namespace(&self) -> Option<uuid::Uuid> {
        self.managed.as_ref()?.runs.get().copied()
    }

    pub fn lookup_iri(&self, iri: &str) -> Option<Id> {
        self.lookup_key(&id::iri_key(iri))
    }

    pub fn lookup_key(&self, key: &[u8]) -> Option<Id> {
        if let Some(id) = self.generation.vocab.find_id(key) {
            return Some(id);
        }
        if self.dvocab_len == 0 {
            return None;
        }
        self.generation
            .dvocab
            .find(key)
            .filter(|&i| i < self.dvocab_len)
            .map(Id::delta)
    }

    /// Vocabulary key of a non-inline id.
    pub fn key(&self, id: Id) -> Option<Cow<'_, [u8]>> {
        match id.tag() {
            Tag::Vocab => self
                .generation
                .vocab
                .get(self.generation.vocab.rank_or_end(id))
                .map(Cow::Owned),
            Tag::Delta => self.generation.dvocab.get(id.payload()).map(Cow::Owned),
            _ => None,
        }
    }

    /// Decode a stored id into an RDF term (`None` for UNDEF, specials and local ids).
    pub fn term(&self, id: Id) -> Option<Term> {
        match id.tag() {
            Tag::Bool | Tag::Int | Tag::Double | Tag::Decimal | Tag::DateTime | Tag::Date => {
                id::inline_to_literal(id).map(Term::Literal)
            }
            Tag::BNode => Some(Term::BlankNode(bnode_for(id))),
            Tag::Vocab => self
                .generation
                .vocab
                .get_with(self.generation.vocab.rank_or_end(id).0, id::key_to_term),
            Tag::Delta => self.key(id).map(|k| id::key_to_term(&k)),
            _ => None,
        }
    }

    /// Decode a stored id into an RDF term under explicit memory and control callbacks,
    /// propagating any refusal with its original error instead of returning `None`.
    pub fn term_controlled(
        &self,
        id: Id,
        reserve: &mut dyn FnMut(usize) -> Result<()>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Term>> {
        check()?;
        match id.tag() {
            Tag::Bool | Tag::Int | Tag::Double | Tag::Decimal | Tag::DateTime | Tag::Date => {
                Ok(id::inline_to_literal(id).map(Term::Literal))
            }
            Tag::BNode => Ok(Some(Term::BlankNode(bnode_for(id)))),
            Tag::Vocab => self.generation.vocab.get_with_controlled(
                self.generation.vocab.rank_or_end(id).0,
                reserve,
                |_| check(),
                id::key_to_term,
            ),
            Tag::Delta => {
                let len = self
                    .generation
                    .dvocab
                    .with(|v| v.get(id.payload()).map(<[u8]>::len));
                let Some(len) = len else {
                    return Ok(None);
                };
                reserve(len)?;
                check()?;
                Ok(self
                    .generation
                    .dvocab
                    .with(|v| v.get(id.payload()).map(id::key_to_term)))
            }
            _ => Ok(None),
        }
    }

    /// Decode a stored id into an RDF term with explicit callbacks for vocabulary
    /// scratch growth (`old_cap`, `new_cap`), settled scratch capacity (`cap`),
    /// coexisting scratch and decoded-output bytes (`scratch_cap`, `key_len`), and
    /// live request-control checkpoints.
    pub fn term_controlled_owned(
        &self,
        id: Id,
        grow: &mut dyn FnMut(usize, usize) -> Result<()>,
        settled: &mut dyn FnMut(usize) -> Result<()>,
        output: &mut dyn FnMut(usize, usize) -> Result<()>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Term>> {
        check()?;
        match id.tag() {
            Tag::Bool | Tag::Int | Tag::Double | Tag::Decimal | Tag::DateTime | Tag::Date => {
                output(0, 0)?;
                Ok(id::inline_to_literal(id).map(Term::Literal))
            }
            Tag::BNode => {
                output(0, 0)?;
                Ok(Some(Term::BlankNode(bnode_for(id))))
            }
            Tag::Vocab => {
                let key = self.generation.vocab.get_owned_with_controlled(
                    self.generation.vocab.rank_or_end(id).0,
                    grow,
                    &mut *settled,
                    |_| check(),
                    Ok,
                );
                let Some(key) = (match key {
                    Ok(key) => key,
                    Err(err) => {
                        let _ = settled(0);
                        return Err(err);
                    }
                }) else {
                    settled(0)?;
                    return Ok(None);
                };
                let cap = key.capacity();
                if let Err(err) = output(cap, key.len()).and_then(|()| check()) {
                    drop(key);
                    let _ = settled(0);
                    return Err(err);
                }
                let term = id::key_to_term(&key);
                drop(key);
                settled(0)?;
                Ok(Some(term))
            }
            Tag::Delta => {
                let len = self
                    .generation
                    .dvocab
                    .with(|v| v.get(id.payload()).map(<[u8]>::len));
                let Some(len) = len else {
                    return Ok(None);
                };
                output(0, len)?;
                check()?;
                Ok(self
                    .generation
                    .dvocab
                    .with(|v| v.get(id.payload()).map(id::key_to_term)))
            }
            _ => Ok(None),
        }
    }

    /// The kind of term an id stands for, without decoding the term: from the tag of
    /// inline ids, the sort order of the base vocabulary, and the first byte of a delta
    /// key. [`TermKind::Other`] for UNDEF, specials, local ids and unknown ids.
    pub fn term_kind(&self, id: Id) -> TermKind {
        match id.tag() {
            Tag::Bool | Tag::Int | Tag::Double | Tag::Decimal | Tag::DateTime | Tag::Date => {
                TermKind::Literal
            }
            Tag::BNode => TermKind::BNode,
            Tag::Vocab => {
                let v = &self.generation.vocab;
                match v.rank(id) {
                    None => TermKind::Other,
                    Some(rank) if rank.0 >= v.first_iri() => TermKind::Iri,
                    Some(rank) if rank.0 >= v.first_triple() => TermKind::Triple,
                    _ => TermKind::Literal,
                }
            }
            Tag::Delta if id.payload() < self.dvocab_len => self
                .generation
                .dvocab
                .with(|d| d.get(id.payload()).and_then(|k| k.first().copied()))
                .map_or(TermKind::Other, TermKind::of_key_byte),
            _ => TermKind::Other,
        }
    }

    /// The base-vocabulary ids `[lo, hi)` of the IRIs that start with `prefix`. IRIs
    /// added since the last rebuild have delta ids, outside this range: test those by
    /// their string.
    pub fn iri_prefix_range(&self, prefix: &str) -> (Id, Id) {
        let (lo, hi) = self.generation.vocab.prefix_range(&id::iri_key(prefix));
        (
            self.generation.vocab.bound(crate::vocab::VocabRank(lo)),
            self.generation.vocab.bound(crate::vocab::VocabRank(hi)),
        )
    }

    // ---------------------------------------------------------------- scans ------

    /// Visit all quads whose permuted key starts with `prefix`, in key order, merging
    /// the base index with the delta. The callback returns `false` to stop early.
    pub fn scan(
        &self,
        perm: Perm,
        prefix: &[u64],
        f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.scan_between(perm, pad(prefix, 0), pad(prefix, u64::MAX), f)
    }

    /// Like [`scan`](Self::scan), with a fallible control before index reads and
    /// during the delta merge, including rows removed by deletions. A consumer
    /// that iterates a visible block slice can invoke the same control within
    /// its own row loop.
    pub fn scan_checked(
        &self,
        perm: Perm,
        prefix: &[u64],
        check: impl Fn() -> Result<()>,
        f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.scan_between_cols_checked(
            perm,
            pad(prefix, 0),
            pad(prefix, u64::MAX),
            crate::index::ALL_COLS,
            check,
            f,
        )
    }

    /// Visit all quads whose permuted key lies in `[lo, hi]`, in key order, merging the
    /// base index with the delta (see [`scan`](Self::scan)).
    pub fn scan_between(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.scan_between_cols(perm, lo, hi, crate::index::ALL_COLS, f)
    }

    /// Like [`scan_between`](Self::scan_between), with a fallible control before index
    /// reads and during the delta merge, including rows removed by deletions.
    pub fn scan_between_checked(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        check: impl Fn() -> Result<()>,
        f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.scan_between_cols_checked(perm, lo, hi, crate::index::ALL_COLS, check, f)
    }

    /// [`scan_between`](Self::scan_between) for a reader that only looks at the key
    /// columns in `mask` of base blocks: the others may be left undecoded (and read as
    /// 0). A block with delta changes in it, or between it and the block before, has
    /// every column decoded, because the merge compares full keys.
    pub fn scan_between_cols(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        mask: crate::index::ColMask,
        f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.scan_between_cols_with(perm, lo, hi, mask, &crate::budgeted::Unlimited, f)
    }

    pub(crate) fn scan_between_cols_checked(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        mask: crate::index::ColMask,
        check: impl Fn() -> Result<()>,
        f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.scan_between_cols_with(perm, lo, hi, mask, &crate::budgeted::FnControl(check), f)
    }

    pub(crate) fn scan_between_cols_with<C: crate::budgeted::Control>(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        mask: crate::index::ColMask,
        control: &C,
        f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        if self.derived_layer().is_some() {
            return self.scan_layer(perm, lo, hi, control, f);
        }
        self.scan_asserted(perm, lo, hi, mask, control, f)
    }

    fn scan_asserted<C: crate::budgeted::Control>(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        mask: crate::index::ColMask,
        control: &C,
        mut f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        control.check(0)?;
        let pi = perm.index();
        let (ins_set, del_set) = (&self.delta.ins[pi], &self.delta.del[pi]);
        let mut ins = ins_set.values(lo, hi).peekable();
        let mut del = del_set.values(lo, hi).peekable();
        let changed = ins.peek().is_some() || del.peek().is_some();
        let base = self.perm(perm);
        // the delta keys a block's rows are merged with lie after the block before it
        let mask_of = |b: usize| {
            if !changed {
                return mask;
            }
            let from = match b.checked_sub(1) {
                Some(p) => Bound::Excluded(base.blocks[p].last),
                None => Bound::Unbounded,
            };
            let to = Bound::Included(base.blocks[b].last);
            if ins_set.intersects((from, to)) || del_set.intersects((from, to)) {
                crate::index::ALL_COLS
            } else {
                mask
            }
        };
        let mut stop = false;
        if base.rows > 0 {
            let r = base.for_each_key_range_masked_with(
                &self.cache,
                &lo,
                &hi,
                mask_of,
                control,
                |blk, s, e| {
                    if stop {
                        return Ok(!stop);
                    }
                    // with undecoded columns read as 0 this is at most the true last key, and
                    // such a block has no delta key at or before its last row left to merge
                    let last = blk.key(e - 1);
                    let ins_hit = ins.peek().is_some_and(|k| *k <= last);
                    let del_hit = del.peek().is_some_and(|k| *k <= last);
                    if !ins_hit && !del_hit {
                        if !f(Chunk::Block(blk, s, e))? {
                            stop = true;
                        }
                        return Ok(!stop);
                    }
                    // merge: the rows before the next delta key go out as one slice, found by
                    // binary search, then the inserted key or the deleted row
                    let mut i = s;
                    loop {
                        let next_ins = ins.peek().filter(|k| **k <= last).copied();
                        let next_del = del.peek().filter(|k| **k <= last).copied();
                        let (k, inserted) = match (next_ins, next_del) {
                            (None, None) => break,
                            (Some(a), Some(d)) if d < a => (d, false),
                            (Some(a), _) => (a, true),
                            (None, Some(d)) => (d, false),
                        };
                        control.check(0)?;
                        let j = first_row_from(blk, i, e, &k);
                        if i < j && !f(Chunk::Block(blk, i, j))? {
                            stop = true;
                            return Ok(!stop);
                        }
                        i = j;
                        if inserted {
                            // an inserted key is not in the base, so row `j` comes after it
                            if !f(Chunk::Row(k))? {
                                stop = true;
                                return Ok(!stop);
                            }
                            ins.next();
                        } else {
                            // a deleted key is in the base (one that is not is skipped)
                            if i < e && blk.key(i) == k {
                                i += 1;
                            }
                            del.next();
                        }
                    }
                    if i < e && !f(Chunk::Block(blk, i, e))? {
                        stop = true;
                    }
                    Ok(!stop)
                },
            );
            r?;
        }
        if !stop {
            for k in ins {
                control.check(0)?;
                if !f(Chunk::Row(k))? {
                    return Ok(());
                }
            }
            control.check(0)?;
        }
        Ok(())
    }

    /// The quads with keys in the ranges `[lo, hi]` (sorted and disjoint), base blocks
    /// merged with the delta, visited in parallel: `f(block, s, e)` for rows `[s, e)` of a
    /// block, at most `piece` rows at a time (the columns in `mask` are decoded), with the
    /// results in key order. A base block that the delta changes is read with every
    /// column and copied with the delta merged into it, into a block of its own that `f`
    /// reads, so `f` sees exactly the quads that
    /// [`scan_between_cols`](Self::scan_between_cols) visits, in the same order. Inserted
    /// keys after the last block of a range form a block of their own. `None` when the
    /// delta has more than [`MAX_PAR_DELTA_KEYS`] keys in the ranges: the copies and the
    /// lists of keys per block are not charged to a query's memory budget, so their size
    /// stays bounded, and [`scan_between_cols`](Self::scan_between_cols) reads a larger
    /// delta in order.
    pub fn par_blocks_in_ranges<T: Send>(
        &self,
        perm: Perm,
        ranges: &[(Key, Key)],
        mask: crate::index::ColMask,
        piece: usize,
        f: impl Fn(&Block, usize, usize) -> Result<T> + Sync + Send,
    ) -> Result<Option<Vec<T>>> {
        if self.derived_layer().is_some() {
            return Ok(None);
        }
        self.par_blocks_merging(perm, ranges, mask, piece, MAX_PAR_DELTA_KEYS, f)
    }

    /// [`par_blocks_in_ranges`](Self::par_blocks_in_ranges) with at most `max_delta` delta
    /// keys in the ranges.
    fn par_blocks_merging<T: Send>(
        &self,
        perm: Perm,
        ranges: &[(Key, Key)],
        mask: crate::index::ColMask,
        piece: usize,
        max_delta: usize,
        f: impl Fn(&Block, usize, usize) -> Result<T> + Sync + Send,
    ) -> Result<Option<Vec<T>>> {
        use rayon::prelude::*;
        let pi = perm.index();
        let (ins_set, del_set) = (&self.delta.ins[pi], &self.delta.del[pi]);
        let changes: usize = ranges
            .iter()
            .map(|(lo, hi)| ins_set.count_between(lo, hi) + del_set.count_between(lo, hi))
            .sum();
        if changes > max_delta {
            return Ok(None);
        }
        let base = self.perm(perm);
        let piece = piece.max(1);
        // one base block in one range, with the delta keys merged into its rows: those
        // after the block before it and up to its last key, or after the last block
        struct Visit {
            r: usize,
            b: usize,
            /// whether block `b` has rows in the range, or only follows the inserted keys
            base: bool,
            ins: Vec<Key>,
            del: Vec<Key>,
        }
        let visit = |r, b, base| Visit {
            r,
            b,
            base,
            ins: Vec::new(),
            del: Vec::new(),
        };
        let mut visits: Vec<Visit> = Vec::new();
        for (r, (lo, hi)) in ranges.iter().enumerate() {
            let (b0, b1) = base.key_block_range(lo, hi);
            let start = visits.len();
            visits.extend((b0..b1).map(|b| visit(r, b, true)));
            if !ins_set.intersects(lo..=hi) && !del_set.intersects(lo..=hi) {
                continue;
            }
            // a key's block is the first whose last key is not less than it. A key in
            // [lo, hi] lies in b0..=b1: block b1, when it exists, starts after hi.
            let slot = |k: &Key| base.blocks.partition_point(|m| m.last < *k).clamp(b0, b1);
            for k in ins_set.values(*lo, *hi) {
                let b = slot(&k);
                if b == b1 && visits.len() == start + (b1 - b0) {
                    visits.push(visit(r, b1, false));
                }
                visits[start + b - b0].ins.push(k);
            }
            // the base holds every deleted key, so its block overlaps the range
            for k in del_set.values(*lo, *hi) {
                let b = slot(&k);
                if b < b1 {
                    visits[start + b - b0].del.push(k);
                }
            }
        }
        let policy = tier::Policy::capture();
        let tasks = visits
            .into_par_iter()
            // Only the read and the piece callbacks inherit the policy.
            // The join between them may run unrelated readers.
            .map(|v| {
                let read = |mask| {
                    let _policy = policy.enter();
                    self.cache.get_cols(base, v.b, mask)
                };
                let (lo, hi) = &ranges[v.r];
                if v.ins.is_empty() && v.del.is_empty() {
                    let m = &base.blocks[v.b];
                    let whole = m.first >= *lo && m.last <= *hi;
                    let bounds = crate::index::bound_cols(lo, hi);
                    let blk = read(if whole { mask } else { mask | bounds })?;
                    let (s, e) = if whole {
                        (0, blk.len())
                    } else {
                        blk.key_range(lo, hi)
                    };
                    let starts: Vec<usize> = (s..e.max(s + 1)).step_by(piece).collect();
                    return starts
                        .into_par_iter()
                        .map(|a| {
                            let _policy = policy.enter();
                            f(&blk, a.min(e), (a + piece).min(e))
                        })
                        .collect::<Result<Vec<T>>>();
                }
                // The merge compares full keys, so a changed block has every column. The
                // columns in `mask` of its rows in the range and of the inserted keys are
                // copied into one block, which costs less than a task and an allocation for
                // each run between two delta keys.
                let blk = match v.base {
                    true => Some(read(crate::index::ALL_COLS)?),
                    false => None,
                };
                let (s, e) = blk.as_ref().map_or((0, 0), |b| b.key_range(lo, hi));
                let wanted = |c: usize| mask & (1 << c) != 0;
                let mut cols: [Vec<u64>; 4] = std::array::from_fn(|c| match wanted(c) {
                    true => Vec::with_capacity(e - s + v.ins.len()),
                    false => Vec::new(),
                });
                let mut rows = 0;
                let copy = |cols: &mut [Vec<u64>; 4], rows: &mut usize, i: usize, j: usize| {
                    if let Some(b) = &blk {
                        for (c, (to, from)) in cols.iter_mut().zip(&b.cols).enumerate() {
                            if wanted(c) {
                                to.extend_from_slice(&from[i..j]);
                            }
                        }
                        *rows += j - i;
                    }
                };
                let (mut ins, mut del) = (v.ins.iter().peekable(), v.del.iter().peekable());
                let mut i = s;
                loop {
                    // the base holds no inserted key and every deleted one, so the two
                    // never share a key
                    let (k, is_ins) = match (ins.peek(), del.peek()) {
                        (None, None) => break,
                        (Some(a), Some(d)) if d < a => (**d, false),
                        (Some(a), _) => (**a, true),
                        (None, Some(d)) => (**d, false),
                    };
                    let j = blk.as_ref().map_or(i, |b| first_row_from(b, i, e, &k));
                    copy(&mut cols, &mut rows, i, j);
                    i = j;
                    if is_ins {
                        for (c, (to, x)) in cols.iter_mut().zip(k).enumerate() {
                            if wanted(c) {
                                to.push(x);
                            }
                        }
                        rows += 1;
                        ins.next();
                    } else {
                        if blk.as_ref().is_some_and(|b| i < e && b.key(i) == k) {
                            i += 1;
                        }
                        del.next();
                    }
                }
                copy(&mut cols, &mut rows, i, e);
                let merged = Block::from_cols(cols, rows);
                (0..merged.len())
                    .step_by(piece)
                    .collect::<Vec<usize>>()
                    .into_par_iter()
                    .map(|a| {
                        let _policy = policy.enter();
                        f(&merged, a, (a + piece).min(merged.len()))
                    })
                    .collect::<Result<Vec<T>>>()
            });
        tier::LocalOnly::parallel(|| tasks.collect::<Result<Vec<Vec<T>>>>())
            .map(|parts| Some(parts.into_iter().flatten().collect()))
    }

    /// Collect full keys for a prefix (convenience; engine uses [`scan`](Self::scan)).
    pub fn scan_keys(&self, perm: Perm, prefix: &[u64]) -> Result<Vec<Key>> {
        let mut out = Vec::new();
        self.scan(perm, prefix, |c| {
            match c {
                Chunk::Block(b, s, e) => out.extend((s..e).map(|i| b.key(i))),
                Chunk::Row(k) => out.push(k),
            }
            Ok(true)
        })?;
        Ok(out)
    }

    /// Exact number of quads with a key prefix.
    pub fn count(&self, perm: Perm, prefix: &[u64]) -> Result<u64> {
        self.count_checked(perm, prefix, &|| Ok(()))
    }

    pub fn count_checked(
        &self,
        perm: Perm,
        prefix: &[u64],
        check: &impl Fn() -> Result<()>,
    ) -> Result<u64> {
        if self.derived_layer().is_some() {
            return self.count_between_checked(perm, pad(prefix, 0), pad(prefix, u64::MAX), check);
        }
        let base = self.perm(perm).count(&self.cache, prefix)?;
        let pi = perm.index();
        let ins = Delta::count_prefix(&self.delta.ins[pi], prefix);
        let del = Delta::count_prefix(&self.delta.del[pi], prefix);
        Ok((base + ins).saturating_sub(del))
    }

    /// The exact number of quads of one predicate, from the generation's statistics and
    /// the delta, for a prefix that binds only the predicate of `Pso` or `Pos`. `None`
    /// for any other prefix, and when the statistics do not describe this base (a store
    /// built before predicate statistics, or statistics whose quad total disagrees with
    /// the index). [`count`](Self::count) gives the same number, but it decodes the
    /// blocks at both ends of the predicate's range, which on a server that has just
    /// started is most of the time of planning a small query (spec X07, the remaining
    /// cold gaps).
    pub fn predicate_count(&self, perm: Perm, prefix: &[u64]) -> Option<u64> {
        if self.derived_layer().is_some() {
            return None;
        }
        let (Perm::Pso | Perm::Pos, &[p]) = (perm, prefix) else {
            return None;
        };
        let stats = &self.generation.stats;
        // An empty base has an exact zero for every predicate, even before
        // the builder has written any statistics.
        if stats.quads != self.perm(perm).rows || (stats.quads != 0 && stats.predicates.is_empty())
        {
            return None;
        }
        // the statistics list every predicate of the base, so one not listed has no quads
        let base = stats.predicate(p).map_or(0, |s| s.count);
        let pi = perm.index();
        let ins = Delta::count_prefix(&self.delta.ins[pi], prefix);
        let del = Delta::count_prefix(&self.delta.del[pi], prefix);
        Some((base + ins).saturating_sub(del))
    }

    /// Cheap estimate of the number of quads with a key prefix (no block decoding).
    pub fn estimate(&self, perm: Perm, prefix: &[u64]) -> u64 {
        let base = self
            .perm(perm)
            .estimate(prefix)
            .saturating_add(self.derived_layer().map_or(0, DerivedLayer::len));
        let pi = perm.index();
        if self.delta.is_empty() {
            return base;
        }
        base + Delta::count_prefix(&self.delta.ins[pi], prefix)
    }

    pub(crate) fn has_cold_ranges(&self) -> bool {
        self.generation.perms.iter().any(PermIndex::has_cold_ranges)
    }

    /// Whether the base has range files, which a transfer can turn cold at any time.
    pub(crate) fn has_ranges(&self) -> bool {
        self.generation.perms.iter().any(PermIndex::has_ranges)
    }

    /// Never subtract deletes from a midpoint estimate. An underestimated
    /// boundary block must not make the planner discard a nonempty interval.
    pub(crate) fn planning_count_between(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        check: &impl Fn() -> Result<()>,
    ) -> Result<u64> {
        if self.derived_layer().is_none() && self.perm(perm).has_cold_ranges() {
            return Ok(self
                .perm(perm)
                .estimate_between(&lo, &hi)
                .saturating_add(self.delta.ins[perm.index()].count_between(&lo, &hi) as u64));
        }
        self.count_between_checked(perm, lo, hi, check)
    }

    /// Exact number of quads with keys in `[lo, hi]` (at most two block decodes).
    pub fn count_between(&self, perm: Perm, lo: Key, hi: Key) -> Result<u64> {
        self.count_between_checked(perm, lo, hi, &|| Ok(()))
    }

    pub fn count_between_checked(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        check: &impl Fn() -> Result<()>,
    ) -> Result<u64> {
        let base = self
            .perm(perm)
            .count_between(&self.cache, &lo, &hi)?
            .saturating_add(
                self.derived_layer()
                    .map_or(Ok(0), |l| l.range_count(perm, lo, hi, check))?,
            );
        let pi = perm.index();
        let ins = self.delta.ins[pi].count_between(&lo, &hi) as u64;
        let del = self.delta.del[pi].count_between(&lo, &hi) as u64;
        Ok((base + ins).saturating_sub(del))
    }

    pub fn contains(&self, quad: &[Id; 4]) -> Result<bool> {
        let k = Perm::Spo.to_key(quad);
        if let Some(layer) = self.derived_layer()
            && layer.graph() == quad[3]
        {
            return Ok(layer.range_count(Perm::Spo, k, k, &|| Ok(()))? != 0);
        }
        let pi = Perm::Spo.index();
        if self.delta.ins[pi].contains(&k) {
            return Ok(true);
        }
        if self.delta.del[pi].contains(&k) {
            return Ok(false);
        }
        self.perm(Perm::Spo).contains(&self.cache, &k)
    }

    /// This snapshot with `quads` added, as a view for one query (spec F17 §3.2): the
    /// facts query-time reasoning derived. The view is not cacheable, so the result cache
    /// neither reads nor fills entries for it, and its counts start empty. With `absent`,
    /// the caller knows that none of the quads is in the base index unless the delta
    /// deleted it there, so no base probe is made. Ids tagged local are the query's own
    /// terms, which only the query that made them reads.
    pub fn with_overlay(&self, quads: &[[Id; 4]], absent: bool) -> Result<Snapshot> {
        self.with_overlay_with(quads, absent, &crate::budgeted::Unlimited)
    }

    /// Like [`with_overlay`](Self::with_overlay), governing stored RDF-star vocabulary
    /// key decodes during reifier indexing through `control` (e.g., a query's live memory
    /// ledger).
    pub(crate) fn with_overlay_with<C: crate::budgeted::Control>(
        &self,
        quads: &[[Id; 4]],
        absent: bool,
        control: &C,
    ) -> Result<Snapshot> {
        let mut delta = self.delta.clone();
        let spo = Perm::Spo.index();
        let mut probe_base = !absent || self.restored_base;
        let mut restored_base = self.restored_base;
        for q in quads {
            let k = Perm::Spo.to_key(q);
            if delta.ins[spo].contains(&k) {
                continue;
            }
            if delta.del[spo].contains(&k) {
                apply_with(&self.generation, &mut delta, q, true, true, control, 0)?;
                restored_base = true;
                probe_base = true;
                continue;
            }
            if probe_base && self.perm(Perm::Spo).contains(&self.cache, &k)? {
                continue;
            }
            apply_with(&self.generation, &mut delta, q, true, false, control, 0)?;
        }
        Ok(Snapshot {
            delta,
            counts: Default::default(),
            cacheable: false,
            restored_base,
            ..self.clone()
        })
    }

    /// Attach a shared, store-stable default-graph overlay to this snapshot, avoiding
    /// per-query fact copies and B+ tree rebuilds when possible.
    ///
    /// `charge` is called with the cumulative metered CoW node-copy bytes allocated by
    /// merging into the persistent delta (0 on an O(1) zero-copy attach), so callers
    /// can enforce memory budgets while the merge runs.
    pub fn with_shared_overlay(
        &self,
        overlay: &SharedOverlay,
        absent: bool,
        hold: Option<Arc<dyn std::any::Any + Send + Sync>>,
        check: &mut dyn FnMut() -> Result<()>,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Snapshot> {
        self.with_shared_overlay_with(
            overlay,
            absent,
            hold,
            &crate::budgeted::Unlimited,
            check,
            charge,
        )
    }

    /// Like [`with_shared_overlay`](Self::with_shared_overlay), governing stored RDF-star
    /// vocabulary key decodes through `control`.
    pub(crate) fn with_shared_overlay_with<C: crate::budgeted::Control>(
        &self,
        overlay: &SharedOverlay,
        absent: bool,
        hold: Option<Arc<dyn std::any::Any + Send + Sync>>,
        control: &C,
        check: &mut dyn FnMut() -> Result<()>,
        charge: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Snapshot> {
        check()?;
        let attach_hold = |existing: &Option<Arc<Vec<Arc<dyn std::any::Any + Send + Sync>>>>,
                           hold: Option<Arc<dyn std::any::Any + Send + Sync>>|
         -> Option<Arc<Vec<Arc<dyn std::any::Any + Send + Sync>>>> {
            match hold {
                None => existing.clone(),
                Some(h) => {
                    let mut v = existing.as_deref().cloned().unwrap_or_default();
                    v.push(h);
                    Some(Arc::new(v))
                }
            }
        };
        if overlay.facts.is_empty() {
            return Ok(Snapshot {
                counts: Default::default(),
                cacheable: false,
                ..self.clone()
            });
        }
        let spo = Perm::Spo.index();
        let mut effective_absent = absent && !self.restored_base;
        if effective_absent && self.delta.is_empty() {
            // O(1) zero-copy attach: share the pre-built persistent Delta directly.
            let delta = overlay.delta.clone();
            let overlay_holds = attach_hold(&self.overlay_holds, hold);
            return Ok(Snapshot {
                delta,
                counts: Default::default(),
                cacheable: false,
                overlay_holds,
                ..self.clone()
            });
        }
        const CHARGE_STEP: u64 = 64 << 10;
        let mut metered = 0u64;
        let mut last_charged = 0u64;
        if effective_absent
            && self.delta.inserts().saturating_add(self.delta.deletes()) < overlay.facts.len()
        {
            // Smaller-into-larger merge: start from the shared overlay's persistent Delta
            // and apply this snapshot's smaller delta on top of it.
            let mut delta = overlay.delta.clone();
            delta.del = self.delta.del.clone();
            for (i, k) in self.delta.reifiers_ins.iter().enumerate() {
                if i.is_multiple_of(1024) {
                    check()?;
                }
                delta.reifiers_ins.insert_metered(*k, &mut metered);
                if metered.saturating_sub(last_charged) >= CHARGE_STEP {
                    charge(metered)?;
                    last_charged = metered;
                }
            }
            let mut restored_base = self.restored_base;
            for (i, k) in self.delta.ins[spo].iter().enumerate() {
                if i.is_multiple_of(1024) {
                    check()?;
                }
                if !delta.ins[spo].contains(k) {
                    let q = Perm::Spo.to_quad(k);
                    let uncharged = metered.saturating_sub(last_charged);
                    apply_metered(
                        &self.generation,
                        &mut delta,
                        &q,
                        true,
                        false,
                        control,
                        uncharged,
                        &mut metered,
                    )?;
                    if metered.saturating_sub(last_charged) >= CHARGE_STEP {
                        charge(metered)?;
                        last_charged = metered;
                    }
                }
            }
            for (i, k) in self.delta.del[spo].iter().enumerate() {
                if i.is_multiple_of(1024) {
                    check()?;
                }
                if delta.ins[spo].contains(k) {
                    // Derived quad was deleted from base in `self.delta.del`:
                    // remove it from both `delta.ins` and `delta.del` so the base row
                    // is visible once, and mark `restored_base` so later overlays probe
                    // the base index before inserting.
                    let q = Perm::Spo.to_quad(k);
                    let uncharged = metered.saturating_sub(last_charged);
                    apply_metered(
                        &self.generation,
                        &mut delta,
                        &q,
                        false,
                        false,
                        control,
                        uncharged,
                        &mut metered,
                    )?;
                    let uncharged = metered.saturating_sub(last_charged);
                    apply_metered(
                        &self.generation,
                        &mut delta,
                        &q,
                        true,
                        true,
                        control,
                        uncharged,
                        &mut metered,
                    )?;
                    restored_base = true;
                    if metered.saturating_sub(last_charged) >= CHARGE_STEP {
                        charge(metered)?;
                        last_charged = metered;
                    }
                }
            }
            charge(metered)?;
            let overlay_holds = attach_hold(&self.overlay_holds, hold);
            return Ok(Snapshot {
                delta,
                counts: Default::default(),
                cacheable: false,
                overlay_holds,
                restored_base,
                ..self.clone()
            });
        }
        // Fallback: merge the shared overlay's facts into `self.delta.clone()`,
        // probing the base index when `!effective_absent`.
        let mut delta = self.delta.clone();
        let mut restored_base = self.restored_base;
        for (i, t) in overlay.facts.iter().enumerate() {
            if i.is_multiple_of(1024) {
                check()?;
            }
            let q = [Id(t[0]), Id(t[1]), Id(t[2]), Id::DEFAULT_GRAPH];
            let k = Perm::Spo.to_key(&q);
            if delta.ins[spo].contains(&k) {
                continue;
            }
            if delta.del[spo].contains(&k) {
                let uncharged = metered.saturating_sub(last_charged);
                apply_metered(
                    &self.generation,
                    &mut delta,
                    &q,
                    true,
                    true,
                    control,
                    uncharged,
                    &mut metered,
                )?;
                restored_base = true;
                effective_absent = false;
                if metered.saturating_sub(last_charged) >= CHARGE_STEP {
                    charge(metered)?;
                    last_charged = metered;
                }
                continue;
            }
            if !effective_absent && self.perm(Perm::Spo).contains(&self.cache, &k)? {
                continue;
            }
            let uncharged = metered.saturating_sub(last_charged);
            apply_metered(
                &self.generation,
                &mut delta,
                &q,
                true,
                false,
                control,
                uncharged,
                &mut metered,
            )?;
            if metered.saturating_sub(last_charged) >= CHARGE_STEP {
                charge(metered)?;
                last_charged = metered;
            }
        }
        charge(metered)?;
        Ok(Snapshot {
            delta,
            counts: Default::default(),
            cacheable: false,
            restored_base,
            ..self.clone()
        })
    }

    /// Distinct values of the first key column (e.g. graph names from GSPO), by skipping.
    fn distinct_first_with<C: crate::budgeted::Control>(
        &self,
        perm: Perm,
        control: &C,
        mut each: impl FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        let mut cur: Option<u64> = None;
        loop {
            control.check(0)?;
            let from = match cur {
                None => 0,
                Some(u64::MAX) => break,
                Some(c) => c + 1,
            };
            // find the first key >= [from, 0, 0, 0]
            let mut next: Option<u64> = None;
            let base = self.perm(perm);
            let b = base.blocks.partition_point(|m| m.last[0] < from);
            if b < base.blocks.len() {
                let blk = self.cache.get(base, b)?;
                control.check(0)?;
                let i = blk.cols[0].partition_point(|&v| v < from);
                if i < blk.len() {
                    next = Some(blk.cols[0][i]);
                }
            }
            let pi = perm.index();
            let ins_next = self.delta.ins[pi]
                .range((Bound::Included([from, 0, 0, 0]), Bound::Unbounded))
                .next()
                .map(|k| k[0]);
            next = match (next, ins_next) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            if let Some(layer) = self.derived_layer()
                && let Some(k) = layer.seek(perm, [from, 0, 0, 0], [u64::MAX; 4], control)?
            {
                next = Some(next.map_or(k[0], |n| n.min(k[0])));
            }
            let Some(v) = next else { break };
            // whether any quad remains under `v`: the first one found answers it, where
            // a count would walk every inserted and deleted key of the delta under `v`
            let mut any = false;
            self.scan_between_cols_with(
                perm,
                pad(&[v], 0),
                pad(&[v], u64::MAX),
                crate::index::ALL_COLS,
                control,
                |c| {
                    any = match c {
                        Chunk::Block(_, start, end) => start < end,
                        Chunk::Row(_) => true,
                    };
                    Ok(!any)
                },
            )?;
            if any {
                each(v)?;
            }
            cur = Some(v);
        }
        Ok(())
    }

    /// Distinct values of the first key column (e.g. graph names from GSPO), by skipping.
    pub fn distinct_first(&self, perm: Perm) -> Result<Vec<u64>> {
        let mut out = Vec::new();
        self.distinct_first_with(perm, &crate::budgeted::Unlimited, |value| {
            out.push(value);
            Ok(())
        })?;
        Ok(out)
    }

    /// Visit visible named graph IDs in the same order as `graph_ids`, without a list,
    /// under `control`.
    pub(crate) fn for_each_graph_id_with<C: crate::budgeted::Control>(
        &self,
        control: &C,
        mut each: impl FnMut(Id) -> Result<()>,
    ) -> Result<()> {
        self.distinct_first_with(Perm::Gspo, control, |value| {
            let graph = Id(value);
            if graph != Id::DEFAULT_GRAPH {
                each(graph)?;
            }
            Ok(())
        })
    }

    /// Visit visible named graph IDs in the same order as graph_ids, without a list.
    /// The query adapter supplies its control check; callback errors propagate directly.
    pub(crate) fn for_each_graph_id_checked(
        &self,
        check: impl Fn() -> Result<()>,
        each: impl FnMut(Id) -> Result<()>,
    ) -> Result<()> {
        self.for_each_graph_id_with(&crate::budgeted::FnControl(check), each)
    }

    /// All named graph ids (excludes the default graph).
    pub fn graph_ids(&self) -> Result<Vec<Id>> {
        Ok(self
            .distinct_first(Perm::Gspo)?
            .into_iter()
            .map(Id)
            .filter(|&g| g != Id::DEFAULT_GRAPH)
            .collect())
    }

    /// Stream every quad as terms (dump / backup / compaction).
    pub fn for_each_quad(&self, f: impl FnMut(&[Id; 4]) -> Result<()>) -> Result<()> {
        self.for_each_quad_in(&[], f)
    }

    /// Stream the quads whose GSPO key starts with `prefix` (`[g]`: the quads of graph
    /// `g`), in GSPO order.
    pub fn for_each_quad_in(
        &self,
        prefix: &[u64],
        mut f: impl FnMut(&[Id; 4]) -> Result<()>,
    ) -> Result<()> {
        self.scan(Perm::Gspo, prefix, |c| {
            match c {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        f(&Perm::Gspo.to_quad(&b.key(i)))?;
                    }
                }
                Chunk::Row(k) => f(&Perm::Gspo.to_quad(&k))?,
            }
            Ok(true)
        })
    }

    pub fn quad_to_terms(&self, q: &[Id; 4]) -> Option<Quad> {
        let s = match self.term(q[0])? {
            Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
            _ => return None,
        };
        let Term::NamedNode(p) = self.term(q[1])? else {
            return None;
        };
        let o = self.term(q[2])?;
        let g = if q[3] == Id::DEFAULT_GRAPH {
            GraphName::DefaultGraph
        } else {
            match self.term(q[3])? {
                Term::NamedNode(n) => GraphName::NamedNode(n),
                Term::BlankNode(b) => GraphName::BlankNode(b),
                _ => return None,
            }
        };
        Some(Quad::new(s, p, o, g))
    }
}

/// The blank node of an id, labelled by [`id::bnode_label`]: `b<hex>` for the store's
/// blank nodes, `q<hex>` for ones a query minted.
pub fn bnode_for(id: Id) -> BlankNode {
    BlankNode::new_unchecked(id::bnode_label(id.payload()))
}

/// The stored blank node a label names: only a label exactly as [`bnode_for`] writes it
/// for a stored node. Labels of blank nodes a query minted (`q<hex>`), other spellings of
/// the same number and any other label name no stored node.
pub fn parse_bnode_label(label: &str) -> Option<Id> {
    id::parse_bnode_payload(label)
        .filter(|p| p & Id::LOCAL_BNODE_BIT == 0)
        .map(Id::bnode)
}

/// The refusal of a lookup's blank node that the store has not handed out.
pub(crate) fn unallocated_lookup() -> Error {
    Error::invalid("the lookup blank node is no longer allocated")
}

/// Refuse a lookup's id that is no blank node of a store: another kind of term, or a
/// node that a query minted.
pub(crate) fn check_stored_kind(id: Id) -> Result<()> {
    if id.tag() != crate::id::Tag::BNode || id.payload() & Id::LOCAL_BNODE_BIT != 0 {
        return Err(unallocated_lookup());
    }
    Ok(())
}

// ===================================================================================
// Store
// ===================================================================================

#[derive(Clone, Debug)]
pub struct StoreOptions {
    /// Optional versioned cache and immutable backend for `partitioned` ranges.
    pub segment_tier: Option<Arc<tier::SegmentTier>>,
    /// Observes WAL replay during this open. Use a fresh handle for each opening.
    pub replay_progress: Option<Arc<ReplayProgress>>,
    pub cache_bytes: u64,
    /// Budget for cached query (sub)results; 0 disables the cache.
    pub result_cache_bytes: u64,
    /// Only results that took at least this long (ms) to compute are cached.
    pub result_cache_min_ms: f64,
    /// Budget for cached remote SERVICE results (`SERVICE <cache:…>`); 0 disables
    /// that cache.
    pub service_cache_bytes: u64,
    /// How long a cached remote SERVICE result answers after it was stored, unless the
    /// dataset's `service-cache.json` says otherwise (`Duration::ZERO`: until it is
    /// evicted).
    pub service_cache_ttl: std::time::Duration,
    /// The disk a persistent dataset's SERVICE cache may take when its
    /// `service-cache.json` sets `disk` without `diskMb` (0: no disk tier).
    pub service_cache_disk_bytes: u64,
    /// Persistent stores keep, read, evict and remove the files of the SERVICE cache's
    /// disk tier; `false` leaves `service-cache/` as it is, reads none of it and refuses
    /// a new setting (read-only servers).
    pub service_cache_files: bool,
    pub union_default_graph: bool,
    /// How aggregates treat errors and values that are not strings in queries that do
    /// not choose, the server's default (see [`crate::sparql::AggregateErrors`]). A
    /// dataset's own setting, which the library applies as a query default, comes first.
    pub aggregate_errors: crate::sparql::AggregateErrors,
    pub build: BuildOptions,
    /// Writes of more than this many quads rebuild the index generation (the bulk path),
    /// and smaller ones go through the transactional delta. `store/load_plan.rs` holds
    /// the rule for loads, replaces, bulk inserts and patches.
    pub bulk_threshold: u64,
    /// In-memory stores keep the metadata of this many most recent commits.
    pub memory_commit_ring: usize,
    /// Memory for materialized past states (point-in-time reads).
    pub history_cache_bytes: u64,
    /// Caches shared with other datasets. When set, the block, result, SERVICE and
    /// history caches come from the scope and the size options above do not apply.
    pub shared: Option<caches::CacheScope>,
    /// Non-current generations named snapshots may keep (the retention window shares it).
    pub history_max_generations: usize,
    /// Named snapshots per dataset.
    pub max_snapshots: usize,
    /// Allow writes to a dataset that requires a write guard without installing one.
    pub unvalidated_writes: bool,
    /// Persistent stores: refuse a commit (and stop a rebuild) that would leave less free
    /// space than this on the store's file system ([`Error::StorageFull`]).
    pub min_free_disk_bytes: Option<u64>,
    /// In-memory stores: refuse a commit that would make the data larger than this
    /// (estimated: index files plus the in-memory delta and vocabulary).
    pub max_memory_bytes: Option<u64>,
    /// Persistent stores: the default storage quota on the on-disk bytes of the dataset
    /// directory (`None`: unlimited); a dataset's `quota.json` overrides it (see
    /// [`Store::set_quota`]). A commit that adds quads past it fails with
    /// [`Error::BudgetExceeded`] before anything is written.
    pub max_disk_bytes: Option<u64>,
    /// Prefixes per dataset (0: unlimited): [`Store::set_prefix`] refuses a new one
    /// past it, and the prefixes of loaded data stop being added.
    pub max_prefixes: usize,
    /// Memory for the spatial index (geometry column and trees); a build that would
    /// exceed it is refused and queries run without the index.
    pub geo_budget_bytes: u64,
    /// Largest sum of input vertices of one geometry operation (overlay, buffer, hull,
    /// relate); larger ones are a type error.
    pub geo_op_vertices: u64,
    /// Honour `queryRewrite` of a dataset's `geo.json`; `false` never rewrites
    /// topological properties (`serve --no-geo-rewrite`).
    pub geo_query_rewrite: bool,
    /// Persistent stores write the spatial index's files (`gen-NNNN/geo/`) after each
    /// build; `false` builds in memory only and writes nothing (read-only servers).
    pub geo_files: bool,
    /// Persistent stores write each vector index build to `gen-NNNN/vectors/`; `false`
    /// builds in memory only.
    pub vector_files: bool,
    /// Compute a change digest for every WAL commit (see
    /// [`annotations::change_digest`](crate::annotations::change_digest)). A persistent
    /// store remembers it: once on, later openings compute digests too.
    pub commit_digests: bool,
    /// Persistent stores: the most a write-ahead log grows ahead of its commits at once
    /// (0: no preallocation, each commit appends to the file). The log grows by zero
    /// bytes that are written and synced in advance, at first 64 KiB at a time and then
    /// by its size, up to this. A commit then overwrites bytes that are already
    /// allocated, and on ext4 and XFS its `fdatasync` does without a journal commit.
    /// That is several times faster, and it no longer waits behind the journal
    /// writes of other files on the same file system. The log's logical end is where
    /// its last commit ends: replay, readers and backups stop at the first zero
    /// record, and an open truncates the zero tail.
    pub wal_prealloc_bytes: u64,
    /// Whether a persistent store on Linux writes a small commit into the log's
    /// preallocated space with `O_DIRECT | O_DSYNC` instead of a buffered write and
    /// `fdatasync`. The write returns once the commit is durable, as the sync did, and a
    /// device that supports FUA persists only the written block instead of flushing its
    /// whole cache. Where the file system does not take direct I/O, commits use the
    /// buffered path. On by default. Only tests turn it off, to run the buffered path on a
    /// file system that takes direct I/O.
    #[doc(hidden)]
    pub wal_direct_writes: bool,
    /// Group commit: concurrent commits of a persistent store share one synchronization,
    /// and each is acknowledged once the prefix that holds it is durable. On by default,
    /// and ignored for in-memory stores. Every persistent WAL commit goes through the
    /// coordinator's fence; when this is off, or for writes the group does not admit
    /// (merges, forced, control and bulk commits, and commits while a full-text index
    /// recovers or rebuilds or a spatial index builds or has failed), the commit drains
    /// prior grouped work and leads a solo fence of one under the writer lock. Datasets
    /// with a full-text, spatial or embedding index otherwise group their commits.
    pub group_commit: bool,
    /// Record each commit's net changes in the change log ([`ChangeLog`]), which history
    /// queries read and which outlives compactions. A dataset's `changelog.json` can
    /// turn it off or on.
    pub change_log: bool,
    /// The most the change log may hold, in bytes on disk (0: unlimited); whole segments
    /// are dropped from the oldest. In-memory stores keep at most 64 MiB.
    pub change_log_max_bytes: u64,
    /// The size at which a change log segment is sealed and a new one started.
    pub change_log_segment_bytes: u64,
    /// A bulk commit's changes are recorded when the dataset was empty and the new state
    /// holds at most this many quads, when both states together hold at most this many, or
    /// when the quads the commit can have changed number at most this many: the quads it
    /// loads, the quads of the graphs it drops and its transaction's own changes, counted
    /// with duplicates. Detail must also fit the bulk history memory allowance,
    /// which scales with the build plan up to 128 MiB. If no complete path fits,
    /// the log keeps the commit metadata and counts only.
    pub change_log_bulk_max_quads: u64,
    /// Branches per dataset, `main` included ([`Store::create_branch`] refuses more).
    pub max_branches: usize,
    /// The most upstream log segments a branch's linked generation chains. A branch
    /// created from a commit whose chain would be longer is built as its own generation.
    pub max_branch_depth: usize,
    /// Milliseconds a primary retains history generations for persisted replication
    /// followers on reopen (`0` disables holds; default 1 hour, spec F10 §2.3.3).
    pub replication_hold_ttl_ms: u64,
}

/// Default of [`StoreOptions::change_log_max_bytes`]: 1 GiB.
pub const DEFAULT_CHANGE_LOG_MAX_BYTES: u64 = 1 << 30;

/// Default of [`StoreOptions::wal_prealloc_bytes`].
pub const DEFAULT_WAL_PREALLOC_BYTES: u64 = 4 << 20;

/// The file of the prefix names that a dataset's runtime layer removes (spec C20 §3.2).
pub const REMOVED_PREFIXES_FILE: &str = "prefixes-removed.json";
/// Versioned crash-recovery staging file for prefixes published jointly with a commit.
const STAGED_PREFIXES_FILE: &str = "prefixes.staged.tmp";
/// Temporary write path renamed into [`STAGED_PREFIXES_FILE`].
const STAGED_PREFIXES_WRITE_TMP: &str = "prefixes.staged.write.tmp";
/// Legacy v1 format version of [`STAGED_PREFIXES_FILE`] (quad commits without `control_seq`).
const STAGED_PREFIXES_FORMAT_VERSION_V1: u32 = 1;
/// Current format version of [`STAGED_PREFIXES_FILE`] (adds `control_seq` for control-only
/// transactions).
const STAGED_PREFIXES_FORMAT_VERSION: u32 = 2;
/// Minimum dataset reader required before writing a v2 [`STAGED_PREFIXES_FILE`], so older
/// binaries refuse in `check_dataset_compatibility` before WAL repair or catalog open.
pub(crate) const STAGED_PREFIXES_V2_READER: u32 = 10;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StagedPrefixesFileV1 {
    format_version: u32,
    commit_seq: u64,
    prefixes: BTreeMap<String, String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StagedPrefixesFileV2 {
    format_version: u32,
    commit_seq: u64,
    control_seq: u64,
    prefixes: BTreeMap<String, String>,
}

struct StagedPrefixesRecord {
    commit_seq: u64,
    control_seq: Option<u64>,
    prefixes: BTreeMap<String, String>,
}

#[cfg(test)]
mod staged_prefix_test_hooks {
    use std::cell::RefCell;

    #[derive(Default)]
    pub(super) struct Faults {
        pub fail_after_stage_rename: bool,
        pub fail_clear_staged: bool,
    }

    thread_local! {
        static FAULTS: RefCell<Faults> = RefCell::new(Faults::default());
    }

    pub(super) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            FAULTS.with(|f| *f.borrow_mut() = Faults::default());
        }
    }

    pub(super) fn install(faults: Faults) -> Guard {
        FAULTS.with(|f| *f.borrow_mut() = faults);
        Guard
    }

    pub(super) fn after_stage_rename() -> crate::error::Result<()> {
        FAULTS.with(|f| {
            let mut s = f.borrow_mut();
            if s.fail_after_stage_rename {
                s.fail_after_stage_rename = false;
                return Err(crate::error::Error::Io(std::io::Error::other(
                    "injected directory sync failure after staging prefixes.staged.tmp",
                )));
            }
            Ok(())
        })
    }

    pub(super) fn before_clear_staged() -> crate::error::Result<()> {
        FAULTS.with(|f| {
            let mut s = f.borrow_mut();
            if s.fail_clear_staged {
                s.fail_clear_staged = false;
                return Err(crate::error::Error::Io(std::io::Error::other(
                    "injected failure clearing prefixes.staged.tmp",
                )));
            }
            Ok(())
        })
    }
}

/// Whether loaded data may bind a prefix name (spec C20 §3.4).
pub type PrefixFilter = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Default of [`StoreOptions::max_prefixes`].
pub const DEFAULT_MAX_PREFIXES: usize = 1000;
/// Longest prefix name, in bytes.
pub const MAX_PREFIX_NAME_BYTES: usize = 256;
/// Longest prefix IRI, in bytes.
pub const MAX_PREFIX_IRI_BYTES: usize = 4096;

impl StoreOptions {
    /// Default options scaled to the current host or cgroup memory capacity.
    pub fn new() -> Self {
        Self::default()
    }

    /// Default options scaled to `capacity` (physical or cgroup RAM in bytes).
    ///
    /// Keeps default core caches within 25% of `capacity` (capped at the large-host
    /// profile) and caps `geo_budget_bytes` at half of `capacity` (up to 4 GiB), while
    /// allowing explicit field or builder overrides.
    pub fn for_capacity(capacity: Option<u64>) -> Self {
        const FALLBACK_CAPACITY: u64 = 512 << 20;
        const MIB: u64 = 1 << 20;
        let caches = caches::CacheSizes::for_capacity(capacity);
        let half = capacity.unwrap_or(FALLBACK_CAPACITY) / 2;
        let geo_raw = half.min(4 << 30);
        let geo_budget_bytes = if geo_raw >= MIB {
            geo_raw / MIB * MIB
        } else {
            geo_raw
        };
        StoreOptions {
            segment_tier: None,
            replay_progress: None,
            cache_bytes: caches.blocks,
            result_cache_bytes: caches.results,
            result_cache_min_ms: 1.0,
            service_cache_bytes: caches.service,
            service_cache_ttl: crate::sparql::svccache::DEFAULT_TTL,
            service_cache_disk_bytes: 256 << 20,
            service_cache_files: true,
            union_default_graph: false,
            aggregate_errors: Default::default(),
            build: BuildOptions::default(),
            bulk_threshold: 250_000,
            memory_commit_ring: 65_536,
            history_cache_bytes: caches.history,
            shared: None,
            history_max_generations: 8,
            max_snapshots: 256,
            unvalidated_writes: false,
            min_free_disk_bytes: None,
            max_memory_bytes: None,
            max_disk_bytes: None,
            max_prefixes: DEFAULT_MAX_PREFIXES,
            geo_budget_bytes,
            geo_op_vertices: 2_000_000,
            geo_query_rewrite: true,
            geo_files: true,
            vector_files: true,
            commit_digests: false,
            wal_prealloc_bytes: DEFAULT_WAL_PREALLOC_BYTES,
            wal_direct_writes: true,
            group_commit: true,
            change_log: true,
            change_log_max_bytes: DEFAULT_CHANGE_LOG_MAX_BYTES,
            change_log_segment_bytes: 16 << 20,
            change_log_bulk_max_quads: 1_000_000,
            max_branches: crate::branch::DEFAULT_MAX_BRANCHES,
            max_branch_depth: crate::branch::DEFAULT_MAX_BRANCH_DEPTH,
            replication_hold_ttl_ms: 3_600_000,
        }
    }

    pub fn with_cache_bytes(mut self, bytes: u64) -> Self {
        self.cache_bytes = bytes;
        self
    }

    pub fn with_result_cache_bytes(mut self, bytes: u64) -> Self {
        self.result_cache_bytes = bytes;
        self
    }

    pub fn with_service_cache_bytes(mut self, bytes: u64) -> Self {
        self.service_cache_bytes = bytes;
        self
    }

    pub fn with_history_cache_bytes(mut self, bytes: u64) -> Self {
        self.history_cache_bytes = bytes;
        self
    }

    pub fn with_geo_budget_bytes(mut self, bytes: u64) -> Self {
        self.geo_budget_bytes = bytes;
        self
    }

    pub fn with_build(mut self, build: BuildOptions) -> Self {
        self.build = build;
        self
    }

    pub fn with_shared(mut self, shared: caches::CacheScope) -> Self {
        self.shared = Some(shared);
        self
    }

    pub fn with_union_default_graph(mut self, union: bool) -> Self {
        self.union_default_graph = union;
        self
    }

    pub fn with_bulk_threshold(mut self, quads: u64) -> Self {
        self.bulk_threshold = quads;
        self
    }
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self::for_capacity(crate::builder::memory::capacity())
    }
}

struct WriterState {
    wal: Option<Arc<File>>,
    /// bytes of complete transactions in the current generation's WAL, those of grouped
    /// commits still queued for their fence included
    wal_len: u64,
    /// where the log's file was written up to, its length and its write-through handle
    /// (replaced whenever `wal` is)
    tail: Arc<wal::Tail>,
    next_bnode: u64,
    /// Latest admitted commit; speculative only while `staged` exists.
    /// General writer admission drains before exposing it as durable metadata.
    head: CommitInfo,
    /// a WAL or generation write failed after a commit started: refuse further writes
    poisoned: bool,
    /// A failed compaction whose commit record may return after a power loss.
    pending_compaction_cleanup: Option<PathBuf>,
    /// Private speculative state: readers and receipts only see the synced prefix.
    staged: Option<Arc<Snapshot>>,
    /// the store is being dropped: a backup lease released later must not collect
    closed: bool,
    /// while a compaction runs: each commit's changes, for it to carry over
    tap: Option<compaction::Tap>,
    /// the control log, in a persistent main store whose control keyspace is enabled
    control_log: Option<control_store::ControlLog>,
}

/// Tracks a [`crate::guard::CommitHook`] armed outside `publish_fence` and
/// `metadata_publish_gate` so any pre-durable refusal can drop both gates before
/// calling [`crate::guard::CommitIntent::retire`].
struct ArmedCommitHook<'a> {
    hook: Option<crate::guard::CommitHook<'a>>,
    seq: u64,
    prior_poisoned: bool,
}

impl<'a> ArmedCommitHook<'a> {
    fn none(w: &WriterState) -> Self {
        Self {
            hook: None,
            seq: 0,
            prior_poisoned: w.poisoned,
        }
    }

    fn is_tracked(&self) -> bool {
        self.hook.is_some()
    }

    /// Retire the persisted intent (caller MUST NOT hold prefix locks, `publish_fence`,
    /// or `metadata_publish_gate`). Restores `w.poisoned` to `self.prior_poisoned` ONLY
    /// when `allow_unpoison` is true and `retire` succeeds, so a failed rollback of other
    /// durable state (such as staged-prefix cleanup) keeps the writer poisoned.
    fn retire(self, w: &mut WriterState, allow_unpoison: bool) {
        if let Some(hook) = self.hook
            && hook.retire(self.seq).is_ok()
            && allow_unpoison
        {
            w.poisoned = self.prior_poisoned;
        }
    }
}

/// Observer of published snapshots for the configured query-time ontology.
#[doc(hidden)]
pub struct TerminologyCheck(pub Box<dyn Fn(Arc<Snapshot>) + Send + Sync>);

impl Store {
    /// Persist a commit hook's intent for `seq` BEFORE acquiring `publish_fence` or
    /// `metadata_publish_gate`, keeping the writer poisoned while the intent is live.
    fn arm_commit_hook_outer<'a>(
        &self,
        w: &mut WriterState,
        hook: Option<crate::guard::CommitHook<'a>>,
        seq: u64,
        opts: &crate::guard::WriteOptions,
    ) -> Result<ArmedCommitHook<'a>> {
        let Some(hook) = hook else {
            return Ok(ArmedCommitHook::none(w));
        };
        hook.check()?;
        let prior_poisoned = w.poisoned;
        w.poisoned = true;
        hook.persist(seq)?;
        self.failpoint("commit-intent-persisted");
        if let Err(refusal) = opts.check().and_then(|()| hook.check()) {
            if hook.retire(seq).is_ok() {
                w.poisoned = prior_poisoned;
            }
            return Err(refusal);
        }
        Ok(ArmedCommitHook {
            hook: Some(hook),
            seq,
            prior_poisoned,
        })
    }
}

impl WriterState {
    /// Cut the space preallocated after the last commit off the WAL, before the store
    /// closes or moves on to another generation's log: a log that is no longer
    /// written ends at its last commit (an open truncates it as well). The caller
    /// must know that the last write finished successfully.
    fn trim_wal(&mut self) {
        let len = self.wal_len;
        let mut io = self.tail.lock();
        // a commit still queued for its fence would be written past the cut
        if io.end == len
            && io.alloc > len
            && let Some(wal) = self.wal.as_ref()
            && wal.set_len(len).is_ok()
        {
            io.alloc = len;
            self.tail.release(&io);
        }
    }
}

/// Commit metadata for a transaction that is committed by rebuilding the generation.
struct BulkCommit<'a> {
    hook: Option<crate::guard::CommitHook<'a>>,
    kind: CommitKind,
    /// quads the transaction deleted (net) before its bulk batch
    net_del: u64,
    /// quads in the committed snapshot the transaction started from
    start_len: u64,
    /// the commit may change the default graph
    default_graph: bool,
    admission: Option<managed::AdmittedManaged>,
    /// when true, a rebuild with zero deletions and zero net insertions preserves the
    /// head commit and returns `committed: false` instead of publishing an empty commit
    skip_if_unchanged: bool,
    /// prefixes staged by a bulk [`WriteTxn`] for crash-atomic publication with this commit
    staged_prefixes: BTreeMap<String, String>,
    required_prefixes: BTreeSet<String>,
    /// the ordered prefix edits of a patch, published with this commit
    prefix_edits: Option<Arc<patch_apply::PrefixEdits>>,
    /// `drop_graphs` names every graph of the snapshot, so the build reads none of its
    /// rows (an unrestricted replace of the whole dataset)
    drop_all: bool,
}

/// Transaction log slice and write options passed into a bulk generation rebuild.
type RebuildCheck<'a> = (Option<&'a [(u8, [Id; 4])]>, &'a crate::guard::WriteOptions);

/// Exact diff counts produced by merge-scanning a [`SortedQuadRuns`] against an existing
/// named graph in [`Perm::Gspo`] order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphReplaceDiff {
    /// Distinct quads in the target graph before replacement.
    pub old_count: u64,
    /// Distinct quads in the replacement run set.
    pub new_count: u64,
    /// Quads present in the replacement and absent from the existing graph.
    pub added: u64,
    /// Quads present in the existing graph and absent from the replacement.
    pub removed: u64,
}

/// Execution path chosen by [`WriteTxn::replace_graph_runs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphReplacePath {
    /// Existing graph already matched the replacement (`added == 0 && removed == 0`).
    NoOp,
    /// The WAL path discards superseded appends and applies any remaining
    /// differences via exact per-quad deletes and inserts.
    WalDelta,
    /// Large change staged for atomic single-generation rebuild without materializing
    /// `Vec<[Id; 4]>` in RAM.
    BulkRebuild,
}

/// Result of [`WriteTxn::replace_graph_runs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphReplaceOutcome {
    /// Distinct quads in the target graph before replacement.
    pub old_count: u64,
    /// Distinct quads in the replacement run set.
    pub new_count: u64,
    /// Quads added to the target graph.
    pub added: u64,
    /// Quads removed from the target graph.
    pub removed: u64,
    /// Path chosen to apply the replacement.
    pub path: GraphReplacePath,
}

impl Snapshot {
    /// Merge-scan `runs` against `graph` in [`Perm::Gspo`] order to compute exact
    /// `(old_count, new_count, added, removed)` counts without materializing either side.
    pub fn diff_graph_runs(&self, graph: Id, runs: &SortedQuadRuns) -> Result<GraphReplaceDiff> {
        self.diff_graph_runs_checked(graph, runs, || Ok(()))
    }

    /// Like [`diff_graph_runs`](Self::diff_graph_runs), invoking `check` periodically to
    /// enforce cancellation or deadlines during the scan.
    pub fn diff_graph_runs_checked(
        &self,
        graph: Id,
        runs: &SortedQuadRuns,
        check: impl Fn() -> Result<()>,
    ) -> Result<GraphReplaceDiff> {
        self.diff_graph_with_appends(graph, None, runs, check, |_, _| {})
            .map(|(diff, _)| diff)
    }

    /// Compare the union of the snapshot and staged appends with the replacement.
    /// WAL replay starts from the snapshot alone, so count its edits separately.
    fn diff_graph_with_appends(
        &self,
        graph: Id,
        appends: Option<&SortedQuadRuns>,
        runs: &SortedQuadRuns,
        check: impl Fn() -> Result<()>,
        mut edit: impl FnMut(bool, Key),
    ) -> Result<(GraphReplaceDiff, u64)> {
        if !runs.all_in_graph(graph) {
            return Err(Error::invalid(
                "diff_graph_runs quads must all belong to the target graph",
            ));
        }
        check()?;
        let old_count = self.count(Perm::Gspo, &[graph.0])?;
        if old_count == 0 {
            let diff = diff_staged_runs_checked(appends, None, runs, check)?;
            return Ok((diff, diff.new_count));
        }
        if runs.is_empty() && appends.is_none() {
            return Ok((
                GraphReplaceDiff {
                    old_count,
                    new_count: 0,
                    added: 0,
                    removed: old_count,
                },
                old_count,
            ));
        }
        let poll = RunPoll::new(&check);
        let mut appended = appends
            .map(|runs| runs.iter_keys_checked(&poll))
            .transpose()?
            .into_iter()
            .flatten();
        let mut next_append = appended.next().transpose()?;
        let mut new_iter = runs.iter_keys_checked(&poll)?;
        let mut next_new = new_iter.next().transpose()?;
        let mut new_seen = u64::from(next_new.is_some());
        let mut old_scanned = 0u64;
        let mut overlap = 0u64;
        let mut snapshot_overlap = 0u64;
        let mut visit_old = |key: Key, in_snapshot: bool| -> Result<()> {
            old_scanned += 1;
            let mut deleted = in_snapshot;
            while let Some(nk) = next_new
                && nk <= key
            {
                if nk == key {
                    overlap += 1;
                    snapshot_overlap += u64::from(in_snapshot);
                    deleted = false;
                }
                if nk != key || !in_snapshot {
                    edit(true, nk);
                }
                next_new = new_iter.next().transpose()?;
                new_seen += u64::from(next_new.is_some());
            }
            if deleted {
                edit(false, key);
            }
            Ok(())
        };
        self.scan_checked(Perm::Gspo, &[graph.0], &check, |chunk| {
            let mut visit_snapshot = |key: Key| -> Result<()> {
                poll.step()?;
                while let Some(k) = next_append
                    && k <= key
                {
                    if k < key {
                        visit_old(k, false)?;
                    }
                    next_append = appended.next().transpose()?;
                }
                visit_old(key, true)
            };
            match chunk {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        visit_snapshot(b.key(i))?;
                    }
                }
                Chunk::Row(k) => visit_snapshot(k)?,
            }
            Ok(true)
        })?;
        while let Some(k) = next_append {
            visit_old(k, false)?;
            next_append = appended.next().transpose()?;
        }
        // The lookahead is already counted. Keep the exact-length shortcut
        // for long tails. A short edit buffer is usable only if complete.
        if let Some(k) = next_new {
            edit(true, k);
        }
        let new_count = if let Some(exact) = runs.exact_len() {
            exact
        } else {
            for k in new_iter {
                edit(true, k?);
                new_seen += 1;
            }
            runs.set_exact_len(new_seen);
            new_seen
        };
        let wal_edits = (old_count - snapshot_overlap).saturating_add(new_count - snapshot_overlap);
        Ok((
            GraphReplaceDiff {
                old_count: old_scanned,
                new_count,
                added: new_count - overlap,
                removed: old_scanned - overlap,
            },
            wal_edits,
        ))
    }
}

/// Streaming deduplicated `Perm::Gspo` key iterator merging two optional staged
/// [`SortedQuadRuns`] sources.
struct StagedGraphKeyIter<'a> {
    bulk: Option<CheckedKeys<'a>>,
    next_bulk: Option<Key>,
    runs: Option<CheckedKeys<'a>>,
    next_run: Option<Key>,
}

impl<'a> StagedGraphKeyIter<'a> {
    fn new(
        bulk_runs: Option<&'a SortedQuadRuns>,
        runs: Option<&'a SortedQuadRuns>,
        poll: &'a RunPoll<'_>,
    ) -> Result<Self> {
        let mut bulk_iter = match bulk_runs {
            Some(r) => Some(r.iter_keys_checked(poll)?),
            None => None,
        };
        let next_bulk = match bulk_iter.as_mut() {
            Some(it) => it.next().transpose()?,
            None => None,
        };
        let mut iter = match runs {
            Some(r) => Some(r.iter_keys_checked(poll)?),
            None => None,
        };
        let next_run = match iter.as_mut() {
            Some(it) => it.next().transpose()?,
            None => None,
        };
        Ok(Self {
            bulk: bulk_iter,
            next_bulk,
            runs: iter,
            next_run,
        })
    }

    #[inline]
    fn next_key(&mut self) -> Result<Option<Key>> {
        match (self.next_bulk, self.next_run) {
            (Some(bk), Some(rk)) => {
                if bk < rk {
                    self.next_bulk = self
                        .bulk
                        .as_mut()
                        .expect("bulk iter present when next_bulk is Some")
                        .next()
                        .transpose()?;
                    Ok(Some(bk))
                } else if bk > rk {
                    self.next_run = self
                        .runs
                        .as_mut()
                        .expect("runs present when next_run is Some")
                        .next()
                        .transpose()?;
                    Ok(Some(rk))
                } else {
                    self.next_bulk = self
                        .bulk
                        .as_mut()
                        .expect("bulk iter present when next_bulk is Some")
                        .next()
                        .transpose()?;
                    self.next_run = self
                        .runs
                        .as_mut()
                        .expect("runs present when next_run is Some")
                        .next()
                        .transpose()?;
                    Ok(Some(bk))
                }
            }
            (Some(bk), None) => {
                self.next_bulk = self
                    .bulk
                    .as_mut()
                    .expect("bulk iter present when next_bulk is Some")
                    .next()
                    .transpose()?;
                Ok(Some(bk))
            }
            (None, Some(rk)) => {
                self.next_run = self
                    .runs
                    .as_mut()
                    .expect("runs present when next_run is Some")
                    .next()
                    .transpose()?;
                Ok(Some(rk))
            }
            (None, None) => Ok(None),
        }
    }
}

fn count_runs_checked(runs: &SortedQuadRuns, check: &impl Fn() -> Result<()>) -> Result<u64> {
    if let Some(n) = runs.exact_len() {
        return Ok(n);
    }
    let mut n = 0u64;
    let poll = RunPoll::new(check);
    for k in runs.iter_keys_checked(&poll)? {
        let _ = k?;
        n += 1;
    }
    runs.set_exact_len(n);
    Ok(n)
}

/// Merge-scan a transaction's currently staged replacement for a dropped graph
/// (optional spooled `old_bulk_runs` plus optional `old_runs`) against `new_runs` in
/// ascending [`Perm::Gspo`] order without materializing either run set.
fn diff_staged_runs_checked(
    old_bulk_runs: Option<&SortedQuadRuns>,
    old_runs: Option<&SortedQuadRuns>,
    new_runs: &SortedQuadRuns,
    check: impl Fn() -> Result<()>,
) -> Result<GraphReplaceDiff> {
    check()?;
    let old_bulk_empty = old_bulk_runs.is_none_or(SortedQuadRuns::is_empty);
    let old_runs_empty = old_runs.is_none_or(SortedQuadRuns::is_empty);
    if old_bulk_empty && old_runs_empty {
        if new_runs.is_empty() {
            return Ok(GraphReplaceDiff {
                old_count: 0,
                new_count: 0,
                added: 0,
                removed: 0,
            });
        }
        let new_count = count_runs_checked(new_runs, &check)?;
        return Ok(GraphReplaceDiff {
            old_count: 0,
            new_count,
            added: new_count,
            removed: 0,
        });
    }
    if new_runs.is_empty() && old_bulk_empty {
        let old_count = match old_runs {
            Some(r) => count_runs_checked(r, &check)?,
            None => 0,
        };
        return Ok(GraphReplaceDiff {
            old_count,
            new_count: 0,
            added: 0,
            removed: old_count,
        });
    }
    let poll = RunPoll::new(&check);
    let mut old_iter = StagedGraphKeyIter::new(old_bulk_runs, old_runs, &poll)?;
    let mut new_iter = new_runs.iter_keys_checked(&poll)?;
    let mut next_old = old_iter.next_key()?;
    let mut next_new = new_iter.next().transpose()?;
    let mut old_count = 0u64;
    let mut new_count = 0u64;
    let mut added = 0u64;
    let mut removed = 0u64;
    loop {
        match (next_old, next_new) {
            (Some(ok), Some(nk)) => {
                if ok < nk {
                    old_count += 1;
                    removed += 1;
                    next_old = old_iter.next_key()?;
                } else if ok == nk {
                    old_count += 1;
                    new_count += 1;
                    next_old = old_iter.next_key()?;
                    next_new = new_iter.next().transpose()?;
                } else {
                    new_count += 1;
                    added += 1;
                    next_new = new_iter.next().transpose()?;
                }
            }
            (Some(_), None) => {
                old_count += 1;
                removed += 1;
                next_old = old_iter.next_key()?;
            }
            (None, Some(_)) => {
                new_count += 1;
                added += 1;
                next_new = new_iter.next().transpose()?;
            }
            (None, None) => break,
        }
    }
    if old_bulk_empty && let Some(r) = old_runs {
        r.set_exact_len(old_count);
    }
    new_runs.set_exact_len(new_count);
    Ok(GraphReplaceDiff {
        old_count,
        new_count,
        added,
        removed,
    })
}

type MappedInput<'a> = Box<dyn FnOnce(&Builder) -> Result<()> + 'a>;

/// What [`Store::build_generation_classified`] builds a bulk commit's generation from.
struct GenerationInput<'a> {
    mapped: Option<MappedInput<'a>>,
    extra: &'a [Source],
    extra_quads: Vec<[Id; 4]>,
    /// Replayable bounded sorted-run sets streamed directly into [`write_snapshot_with_runs`].
    extra_runs: Vec<SortedQuadRuns>,
    /// Keep `extra_quads` alive after `write_snapshot` for post-build consumers (dry-run
    /// preview, write guard, or bounded changelog). When false, `extra_quads` is dropped
    /// before `Builder::finish` so bulk staging memory does not overlap generation rebuild.
    keep_extra_after_write: bool,
    /// Keep disk-backed `extra_runs` handles alive (without materializing `Vec<[Id; 4]>`)
    /// so bounded changelog recording can replay them directly if under `change_cap`.
    keep_runs_after_write: bool,
    drop_graphs: &'a [Id],
    /// every row of the snapshot is dropped, so none is read ([`BulkCommit::drop_all`])
    drop_all: bool,
    /// the managed graphs the sources may not write
    fence: Option<crate::managed::GraphFence>,
    /// the most changed quads the build collects for the change log
    change_cap: Option<u64>,
    /// History credit left after retaining candidate ids.
    change_bytes: usize,
    opts: &'a crate::guard::WriteOptions,
}

/// A bulk commit's generation, built and not yet published.
struct BuiltGeneration {
    dir: PathBuf,
    name: String,
    /// the temporary directory of an in-memory store's generation
    tmp: Option<tempfile::TempDir>,
    meta: IndexMeta,
    /// the quads the sources gave, when the change tap collected them all
    sourced: Option<Vec<QuadKey>>,
    /// History credit left while the source evidence remains live.
    change_bytes: usize,
    /// `extra_quads` retained when `keep_extra_after_write` was true, otherwise empty
    retained_extra: Vec<[Id; 4]>,
    /// replayable bounded `SortedQuadRuns` retained for direct changelog streaming when
    /// `keep_runs_after_write` was true and total runs stayed within `change_cap`
    retained_runs: Vec<SortedQuadRuns>,
    /// whether streaming `extra_runs` overflowed `change_cap`
    extra_over_cap: bool,
    /// the quads the sources gave, duplicates included
    parsed: u64,
}

/// What [`Store::publish_bulk_generation`] needs from the checks that preceded the build
/// of a bulk commit's generation.
struct BulkPublish<'a, 'h> {
    txn_log: Option<&'a [(u8, [Id; 4])]>,
    o: &'a crate::guard::WriteOptions,
    /// a dry run previewed as a new branch, which skips branch protection
    as_new_branch: bool,
    bulk: BulkCommit<'h>,
    configuration: crate::history::ConfigurationBinding,
    started: std::time::Instant,
    /// the committed head before the bulk commit
    prior: Arc<Snapshot>,
    message: Option<Arc<str>>,
    dry: Option<crate::preview::DryRun>,
    /// History allowance before the build retained any candidate evidence.
    history_byte_limit: usize,
    extra_over_cap: bool,
    /// whether bounded `SortedQuadRuns` contributed to the generation
    has_extra_runs: bool,
    drop_graphs: &'a [Id],
    prior_dropped: Option<Vec<[Id; 4]>>,
}

/// A failed switch of `CURRENT` (see [`Store::switch_generation`]).
struct SwitchFailed {
    error: Error,
    /// `CURRENT` may name the new generation, and the writer took no more writes
    maybe_switched: bool,
}

/// The log of a generation that `CURRENT` now names, which the writer moves onto (see
/// [`Store::adopt_generation_log`]).
struct NextLog {
    wal: Arc<File>,
    tail: Arc<wal::Tail>,
    len: u64,
    index: wal::WalIndex,
    /// the space the new generation's delta vocabulary has preallocated
    vocab_preallocated: u64,
}

/// Counts a writer waiting for the writer lock while it lives.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn new(n: &'a AtomicUsize) -> Waiting<'a> {
        n.fetch_add(1, Ordering::Relaxed);
        Waiting(n)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Whether loading `sources` may write to the default graph: every syntax remaps
/// default-graph quads to `s.graph` when set and keeps named graphs as named graphs, so
/// only a source without a target graph can write to the default graph.
fn sources_reach_default_graph(sources: &[Source]) -> bool {
    sources.iter().any(|s| s.graph.is_none())
}

/// Error provenance from [`Store::load_sparql`], separating failures while reading,
/// decoding or parsing the `LOAD` source (which `LOAD SILENT` hides) from store, builder,
/// guard, publish-hook, control, budget and commit failures (which `LOAD SILENT` never
/// hides).
#[doc(hidden)]
#[derive(Debug)]
pub enum SparqlLoadError {
    Source(Error),
    Store(Error),
}

// Errors outside source acquisition and decoding always abort the update.
impl From<Error> for SparqlLoadError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl SparqlLoadError {
    pub(crate) fn into_inner(self) -> Error {
        match self {
            SparqlLoadError::Source(e) | SparqlLoadError::Store(e) => e,
        }
    }
}

fn classify_source_error(e: Error, allow_io: bool) -> SparqlLoadError {
    match e {
        Error::RdfParse(_) | Error::Invalid(_) | Error::Unsupported(_) => {
            SparqlLoadError::Source(e)
        }
        Error::Io(_) if allow_io => SparqlLoadError::Source(e),
        other => SparqlLoadError::Store(other),
    }
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub use lock::ProcessLock;

pub struct Store {
    tier_binding: Option<Arc<tier::Binding>>,
    root: Option<PathBuf>,
    opts: StoreOptions,
    group: Option<Arc<group::Coordinator>>,
    /// synchronization, group size and fallback counters of the commit path
    commit_stats: commit_stats::CommitStats,
    // `current`, `writer`, `catalog`, `clock` and `history` are shared (weakly) with
    // backup lease guards, whose drop collects history without a `&Store`
    current: Arc<ArcSwap<Snapshot>>,
    writer: Arc<Mutex<WriterState>>,
    /// the current WAL's logical length ([`WriterState::wal_len`]), for readers that do
    /// not take the writer lock
    wal_end: AtomicU64,
    cache: Arc<BlockCache>,
    results: Arc<crate::sparql::cache::ResultCache>,
    prefixes: Mutex<BTreeMap<String, String>>,
    /// an unresolved staged-prefix sidecar may remain on disk after a failed cleanup or
    /// uncertain commit: refuse standalone prefix mutations so reopen cannot overwrite them
    prefixes_poisoned: AtomicBool,
    /// the prefix names the runtime layer removes (spec C20 §3.2), kept in
    /// `prefixes-removed.json`; a name is never both bound and removed
    removed_prefixes: Mutex<BTreeSet<String>>,
    /// which prefix names loaded data may bind (spec C20 §3.4), set by the server,
    /// paired with a monotonically bumped generation so admission detects replacement
    prefix_filter: Mutex<(u64, Option<PrefixFilter>)>,
    dataset_id: ArcSwap<uuid::Uuid>,
    /// replication role (`primary`, `replica`, `demoted`), checked at every write path
    role: Arc<parking_lot::RwLock<crate::replication::Role>>,
    /// prior dataset identities before promotions (spec F10 §4.7)
    lineage: parking_lot::RwLock<Vec<crate::replication::LineageEntry>>,
    /// persisted replication metadata and follower holds (spec F10)
    replication: Mutex<replication::ReplicationRuntime>,
    /// active read-replica holds shared lock-free with history GC
    replica_holds: Arc<ArcSwap<Vec<crate::history::ReplicaHold>>>,
    /// `forkedFrom` of an in-memory clone (a persistent one keeps it in `dataset.json`)
    forked_mem: Option<ForkedFrom>,
    catalog: Arc<Mutex<Catalog>>,
    /// commit messages and change digests (lock order: writer, then annotations)
    annotations: Arc<Mutex<crate::annotations::Annotations>>,
    /// test hook replacing the wall clock (milliseconds since the epoch)
    clock: Arc<Mutex<Option<Clock>>>,
    /// full-text index, when enabled for this dataset
    #[cfg(feature = "text")]
    text: Arc<arc_swap::ArcSwapOption<crate::text::TextIndex>>,
    #[cfg(not(feature = "text"))]
    text: arc_swap::ArcSwapOption<crate::text::TextIndex>,
    #[cfg(feature = "text")]
    text_recovery: Arc<arc_swap::ArcSwapOption<text_recovery::Recovery>>,
    #[cfg(feature = "text")]
    text_lifecycle: Mutex<()>,
    /// spatial index, when enabled for this dataset
    geo: arc_swap::ArcSwapOption<crate::geo::GeoIndex>,
    /// configured vector indexes (`vector.json`)
    vector: Arc<vector::VectorRegistry>,
    /// embeddings computed on write: the work of the indexes that name a provider
    embed: Arc<crate::vector::embed::Embedder>,
    /// the id-level changes of recent commits, kept while incremental views read them
    deltas: deltas::Ring,
    /// pins, retention, generations and materialized past states (persistent stores)
    history: Option<Arc<Mutex<crate::history::HistoryState>>>,
    /// pins and the retention window of an in-memory store, as kept snapshots
    mem_history: Option<Arc<Mutex<crate::history::MemHistory>>>,
    /// Non-owning handle owned by this store and weakly referenced by its snapshots so
    /// support-aware masking can resolve retained same-branch `ev:StoredFact` commits.
    history_origin: Arc<evidence_view::HistoryOrigin>,
    /// the net changes of every commit, kept across generations
    changelog: Option<Arc<ChangeLog>>,
    /// active replay retention fences pinning history and change-log retention
    replay_fences: replay_contract::ReplayFences,
    /// write guard checked before every commit (write-time validation)
    guard: parking_lot::RwLock<Option<Arc<dyn crate::guard::CommitGuard>>>,
    /// told the outcome of every guard decision (metrics)
    guard_observer: parking_lot::RwLock<Option<Arc<dyn crate::guard::GuardObserver>>>,
    /// `validation.json` asks for a guard: commits fail without one (fail closed)
    guard_required: AtomicBool,
    /// why the required guard is not installed, for the error of a refused commit
    guard_missing_reason: parking_lot::RwLock<Option<String>>,
    /// merge gate checked on merge candidates of branches with required suites (C31)
    merge_gate: parking_lot::RwLock<Option<Arc<dyn crate::guard::MergeGate>>>,
    /// write transactions waiting for the writer lock
    writers_waiting: AtomicUsize,
    /// calls into application code that this store's write transaction waits for
    writer_callbacks: Arc<AtomicUsize>,
    /// a replay fence is gone and `mem_history` still holds what it kept
    replay_settlement_due: AtomicBool,
    reasoning_writer_ns: AtomicU64,
    /// Latest successful proof publication, including runs with no retained proofs.
    pub(crate) proof_publication: AtomicU64,
    reasoning_sample: Mutex<Option<Arc<AtomicU64>>>,
    /// the newest published commit, for waiters on new commits (change feeds)
    commits: tokio::sync::watch::Sender<u64>,
    terminology_check: arc_swap::ArcSwapOption<TerminologyCheck>,
    /// the runtime of the views maintained inside commits (spec F13 §3.3)
    commit_views: commit_views::Installed,
    /// the storage quota and the measured size of the directory (a branch store shares
    /// its dataset's)
    quota: Arc<quota::Quota>,
    /// what the compaction policy looks at, and the dataset's own compaction settings
    compaction: compaction::Track,
    /// the dataset's DESCRIBE setting (`describe.json` of a persistent store)
    describe: parking_lot::RwLock<crate::sparql::describe::DescribeOptions>,
    /// the dataset's own reading of errors in aggregates (`aggregate-errors.json` of a
    /// persistent store)
    aggregate_errors: parking_lot::RwLock<Option<crate::sparql::AggregateErrors>>,
    /// monotonic counter bumped on every query-affecting store setting change (prefixes,
    /// DESCRIBE, aggregate error mode) so watchers detect A -> B -> A races
    query_config_revision: AtomicU64,
    /// the branch this store is, and the dataset's branches
    branching: branching::Branching,
    /// who keeps the dataset-managed definitions that captures record
    definitions: definitions::Sources,
    /// test hooks by failpoint name
    #[cfg(any(test, feature = "failpoints"))]
    failpoints: Mutex<BTreeMap<&'static str, backup::Failpoint>>,
    /// a refusal the next control-only frame returns before it writes (tests only)
    #[cfg(any(test, feature = "failpoints"))]
    control_refusal: Mutex<Option<fn() -> Error>>,
    /// count of `Store::merge_commits_of` calls (tests / `failpoints` only)
    #[cfg(any(test, feature = "failpoints"))]
    merge_history_reads: AtomicUsize,
    /// the published control state (spec C26 §2.1), when the keyspace is enabled
    control: arc_swap::ArcSwapOption<crate::control::ControlState>,
    /// Verified imported-origin closure and proven WAL intervals retained from the
    /// opening proof of an imported destination (drops before `_lock` and `family`).
    imported_opening: Option<Arc<configuration_history::ImportedRetained>>,
    /// Private stores used for reasoning keep their storage credit through teardown.
    private_memory: Option<Mutex<sparkles_budget::LiveCredit>>,
    /// Bytes of an isolated overlay that belong to the state it shares, which its own
    /// memory limit and credit leave out.
    shared_bytes: u64,
    /// What the writes to an isolated overlay allocated (`None` for every other store).
    overlay: Option<overlay::Allocated>,
    /// Keep exclusion through Drop and every other owned field's destructor.
    /// Fields drop in declaration order. Only the family root lease follows this.
    _lock: Option<Arc<ProcessLock>>,
    /// Keep the root process lock through member resources and their own lock.
    /// Only the non-resource completion witness follows this family lease.
    family: Arc<family::Family>,
    // Final non-resource witness: strong-zero Store may still be dropping fields.
    _close_complete: Arc<()>,
}

pub(crate) const WAL_INSERT: u8 = 1;

/// Take the exclusive process lock of a database directory, for offline work on a
/// closed database (`sparkles migrate`). Checks the locked file's identity but allows
/// pending migration state, which the caller may be recovering.
pub(crate) fn lock_database(root: &Path) -> Result<ProcessLock> {
    let lock = lock_dir(root)?;
    verify_database_lock(root, &lock)?;
    Ok(lock)
}

/// Whether `name` is a valid on-disk generation directory name (`gen-NNNN` with `N > 0`).
pub(crate) fn valid_generation_name(name: &str) -> bool {
    name.strip_prefix("gen-").is_some_and(|digits| {
        !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && digits.parse::<u32>().is_ok_and(|n| n > 0)
    })
}

/// Reject symbolic links at `path` if it exists, returning its `symlink_metadata`.
pub(crate) fn reject_symlink_if_exists(
    path: &Path,
    what: &str,
) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(Error::Corrupt(format!(
            "{what} must not be a symbolic link"
        ))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Require `path` to exist as a real directory (never a symbolic link).
pub(crate) fn require_real_dir(path: &Path, what: &str) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(Error::Corrupt(format!(
            "{what} must not be a symbolic link"
        )));
    }
    if !meta.file_type().is_dir() {
        return Err(Error::Corrupt(format!("{what} is not a directory")));
    }
    Ok(())
}

/// Open an existing regular file at `path` for reading without following symbolic links.
#[doc(hidden)]
pub fn open_nofollow_read(path: &Path, what: &str) -> Result<Option<File>> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                return Err(Error::Corrupt(format!(
                    "{what} must not be a symbolic link"
                )));
            }
            Err(e) => return Err(e.into()),
        }
    };
    #[cfg(not(unix))]
    let file = {
        let Some(meta) = reject_symlink_if_exists(path, what)? else {
            return Ok(None);
        };
        if !meta.file_type().is_file() {
            return Err(Error::Corrupt(format!("{what} is not a regular file")));
        }
        match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    };
    if !file.metadata()?.is_file() {
        return Err(Error::Corrupt(format!("{what} is not a regular file")));
    }
    Ok(Some(file))
}

/// Open an existing regular file at `path` for writing without following symbolic links.
pub(crate) fn open_nofollow_write(path: &Path, what: &str) -> Result<File> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        match OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                return Err(Error::Corrupt(format!(
                    "{what} must not be a symbolic link"
                )));
            }
            Err(e) => return Err(e.into()),
        }
    };
    #[cfg(not(unix))]
    let file = {
        let Some(meta) = reject_symlink_if_exists(path, what)? else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{what} is missing"),
            )
            .into());
        };
        if !meta.file_type().is_file() {
            return Err(Error::Corrupt(format!("{what} is not a regular file")));
        }
        OpenOptions::new().write(true).open(path)?
    };
    if !file.metadata()?.is_file() {
        return Err(Error::Corrupt(format!("{what} is not a regular file")));
    }
    Ok(file)
}

/// Read an optional regular file at `path` without following symbolic links.
pub(crate) fn read_real_file_opt(path: &Path, what: &str) -> Result<Option<Vec<u8>>> {
    let Some(mut file) = open_nofollow_read(path, what)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// Read `CURRENT` without following symlinks and verify that it names a real
/// `gen-NNNN` generation directory inside `root`.
pub(crate) fn validate_current_generation(root: &Path) -> Result<String> {
    let Some(bytes) = read_real_file_opt(&root.join("CURRENT"), "CURRENT")? else {
        return Err(Error::Corrupt(
            "existing dataset is missing its CURRENT file".into(),
        ));
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::Corrupt("CURRENT is not valid UTF-8".into()))?;
    let name = text.trim();
    if !valid_generation_name(name) {
        return Err(Error::Corrupt(format!(
            "CURRENT names an invalid generation {name:?}"
        )));
    }
    require_real_dir(&root.join(name), &format!("generation {name}"))?;
    Ok(name.to_string())
}

/// Verify that an acquired database lock still names `root/sparkles.lock`.
///
/// An offline directory swap can move a lock file between opening and locking it.
/// Callers must check pending migration state before this final identity comparison,
/// unless they own migration exclusion and are recovering that state themselves.
/// The handles used for comparison are dropped before returning, including on Windows.
/// A missing or replaced lock file returns [`Error::Locked`]; retry with a fresh lock.
pub fn verify_database_lock(root: &Path, lock: &File) -> Result<()> {
    let stale = || Error::Locked {
        path: root.to_path_buf(),
        pid: None,
    };
    let Some(current_file) = open_nofollow_read(&root.join("sparkles.lock"), "database lock file")?
    else {
        return Err(stale());
    };
    let current = same_file::Handle::from_file(current_file)?;
    let locked = same_file::Handle::from_file(lock.try_clone()?)?;
    if locked != current {
        return Err(stale());
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// The durable steps of the opens on this thread, in order, for tests of their order.
    pub(crate) static OPEN_STEPS: std::cell::RefCell<Vec<&'static str>> = Default::default();
}

#[cfg(test)]
fn open_step(step: &'static str) {
    OPEN_STEPS.with(|v| v.borrow_mut().push(step));
}

/// Refuse to create a new database in `root`, which has no `CURRENT`, when it holds
/// generations: `CURRENT` was lost, and a new database would hide them and let a later
/// open remove them. The only generation a creation that a crash interrupted leaves is an
/// empty `gen-0001` without a log, which the creation builds again. It is empty when its
/// `meta.json` counts no quads, or when it holds no file at all.
fn refuse_generations_without_current(root: &Path) -> Result<()> {
    let mut found: Vec<String> = std::fs::read_dir(root)?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            n.strip_prefix("gen-").is_some_and(|d| {
                !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())
                    || d.contains(crate::history::SET_ASIDE)
            })
        })
        .collect();
    found.sort();
    let interrupted_creation = found == ["gen-0001"] && empty_creation(&root.join("gen-0001"));
    if found.is_empty() || interrupted_creation {
        return Ok(());
    }
    let only_set_aside = found.iter().all(|n| n.contains(crate::history::SET_ASIDE));
    let advice = if only_set_aside {
        "rename the generation to use back to its gen-NNNN name, then write that name into \
         CURRENT"
    } else {
        "write the name of the gen-NNNN generation to open into CURRENT"
    };
    Err(Error::Corrupt(format!(
        "{} has no CURRENT but holds {}; refusing to create a new database over them. \
         Run `sparkles check --loc {}` and {advice}, or restore the dataset from a backup",
        root.display(),
        found.join(", "),
        root.display()
    )))
}

/// Whether `dir` is the `gen-0001` of a creation that a crash interrupted: no log, and
/// either a `meta.json` that counts no quads or no file at all.
fn empty_creation(dir: &Path) -> bool {
    if dir.join("wal.log").exists() {
        return false;
    }
    match std::fs::read(dir.join("meta.json")) {
        Ok(b) => {
            serde_json::from_slice::<serde_json::Value>(&b)
                .ok()
                .and_then(|v| v.get("quads").and_then(|q| q.as_u64()))
                == Some(0)
        }
        Err(_) => !has_files(dir),
    }
}

/// Whether `dir` holds a file anywhere below it.
fn has_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).map_or(true, |rd| {
        rd.flatten().any(|e| match e.file_type() {
            Ok(t) if t.is_dir() => has_files(&e.path()),
            _ => true,
        })
    })
}

/// Take the exclusive process lock of a database directory and record its holder.
fn lock_dir(root: &Path) -> Result<ProcessLock> {
    let lock = acquire_dir(root)?;
    record_holder(&lock)?;
    Ok(lock)
}

/// Write this process's ID to the lock file that it holds.
fn record_holder(lock: &ProcessLock) -> Result<()> {
    lock.set_len(0)?;
    writeln!(&**lock, "{}", std::process::id())?;
    Ok(())
}

/// Resolve the store itself, including aliases, before opening and under the
/// verified lease. For creation resolve as much of the parent chain as exists.
fn check_recovery(root: &Path) -> Result<()> {
    let absolute = std::path::absolute(root)?;
    let mut physical = absolute.clone();
    for ancestor in absolute.ancestors() {
        match ancestor.canonicalize() {
            Ok(path) => {
                physical = path.join(absolute.strip_prefix(ancestor).unwrap());
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    for db in physical.ancestors().filter(|p| p.ends_with("databases")) {
        if let Some(catalog) = db.parent() {
            let path = catalog.join(".desktop-recovery.json");
            match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
                Ok(_) => {
                    return Err(Error::Corrupt(format!(
                        "pending Desktop recovery at {}",
                        path.display()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Take the exclusive process lock of a database directory. An existing lock file keeps its
/// content until [`record_holder`], so an open that is refused first changes nothing.
fn acquire_dir(root: &Path) -> Result<ProcessLock> {
    check_recovery(root)?;
    let path = root.join("sparkles.lock");
    if let Some(meta) = reject_symlink_if_exists(&path, "database lock file")?
        && !meta.file_type().is_file()
    {
        return Err(Error::Corrupt(
            "database lock file is not a regular file".into(),
        ));
    }
    let f = {
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&path) {
            Ok(f) => f,
            #[cfg(unix)]
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                return Err(Error::Corrupt(
                    "database lock file must not be a symbolic link".into(),
                ));
            }
            Err(e) => return Err(e.into()),
        }
    };
    if !f.metadata()?.is_file() {
        return Err(Error::Corrupt(
            "database lock file is not a regular file".into(),
        ));
    }
    #[cfg(test)]
    lock_tests::after_open();
    match f.try_lock() {
        Ok(()) => {
            let f = ProcessLock::from_locked_file(f);
            // Verify that the locked file is still the real lock file at `root` before
            // anything truncates it or writes the holder PID.
            verify_database_lock(root, &f)?;
            check_recovery(root)?;
            #[cfg(test)]
            lock_tests::after_acquire(&f);
            Ok(f)
        }
        Err(std::fs::TryLockError::WouldBlock) => Err(ProcessLock::contention_error(root, f)),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}
pub(crate) const WAL_DELETE: u8 = 2;
pub(crate) const WAL_COMMIT: u8 = 3;
pub(crate) const WAL_CONFIGURATION: u8 = 4;
/// The type byte of a record that carries 32 bytes of a control frame (spec C26 §7, see
/// [`crate::control`]). Only a log of version 3 has them, after a transaction's quad
/// records and before its configuration record, with commit flag
/// [`commit::WAL_FLAG_CONTROL`].
pub(crate) const WAL_CONTROL: u8 = 5;

/// Whether a data record of a transaction is a quad (an insert or a delete). Every
/// reader that decodes quads tests this rather than skipping the records it knows are
/// not quads.
#[inline]
pub(crate) fn wal_is_quad(op: u8) -> bool {
    op == WAL_INSERT || op == WAL_DELETE
}

/// The type byte of the header record that starts a log written by this release (see
/// [`wal::header_record`]). It is never a data or commit record type.
pub(crate) const WAL_HEADER: u8 = 0x89;
pub(crate) const WAL_REC: usize = 1 + 32;

#[derive(Clone, Copy)]
enum OpenMode {
    Create,
    Existing(Option<uuid::Uuid>),
}

/// Every refusal that an open makes from the files in `root` before it changes one. It
/// returns the dataset's managed-graph registry, which a branch takes from its family.
///
/// It checks primary metadata in active and retained branches too. Unlike
/// `migrate --check`, an open leaves text.json and text.pending.json to the full-text
/// reader, so only that index degrades.
fn preflight_open(root: &Path, branch: bool) -> Result<Option<crate::managed::ManagedState>> {
    let state = if branch {
        commit::check_dataset_compatibility(root)?;
        crate::formats::check_primary_settings(root)?;
        None
    } else {
        crate::formats::check_dataset_tree(root)?;
        // the dataset's managed-graph registry, which its branches share
        let state = managed::load_dir(root);
        // An activated family cannot fall back to legacy absence of its
        // registry or of its history root, before anything is written.
        managed_history::check_activated_registry(root, state.as_ref())?;
        crate::replication::read_replication_file(root)?;
        state
    };
    // Check any staged prefix recovery file's format version before WAL tail repair,
    // catalog opening, or generation creation so an unsupported version never modifies
    // any file on disk.
    // Each branch checks its own CURRENT before performing recovery.
    // A damaged branch can still be isolated from the main dataset.
    if root.join("CURRENT").try_exists()? {
        let dir = root.join(validate_current_generation(root)?);
        let base = match link::read_link(&dir)? {
            Some(file) if branch => {
                let dataset = link::dataset_root_of(root)?;
                let mut control = crate::budgeted::Unlimited;
                let first = &file.segments[0];
                let base = cold::segment_dir(first, &dataset, &mut control)?.value;
                cold::check_segment_identity(first, &base, &mut control)?;
                if link::read_link(&base)?.is_some() {
                    return Err(Error::Corrupt(
                        "linked first segment is not a physical base".into(),
                    ));
                }
                base
            }
            Some(_) => return Err(Error::Corrupt("linked generation outside a branch".into())),
            None => dir,
        };
        crate::format6::runs::preflight(root, &base)?;
    }
    preflight_staged_prefixes(root)?;
    Ok(state)
}

fn check_existing_root(
    root: &Path,
    expected: Option<uuid::Uuid>,
    reject_root_symlink: bool,
) -> Result<()> {
    if reject_root_symlink {
        require_real_dir(root, "existing dataset root")?;
    } else if !std::fs::metadata(root)?.is_dir() {
        return Err(Error::Corrupt(
            "existing dataset root is not a directory".into(),
        ));
    }
    let id = match read_real_file_opt(&root.join("dataset.json"), "dataset.json")? {
        Some(bytes) => {
            let (id, _, _) = commit::dataset_identity_reader_and_history_with(
                &bytes,
                &mut crate::budgeted::Unlimited,
            )?;
            Some(id)
        }
        None => None,
    };
    if let Some(expected) = expected
        && id != Some(expected)
    {
        let lineage_matches = id.is_some()
            && commit::read_dataset_lineage(root)?
                .iter()
                .any(|e| e.id == expected);
        if !lineage_matches {
            return Err(Error::Corrupt(format!(
                "existing dataset identity is missing or differs from expected {expected}"
            )));
        }
    }
    if let Some(meta) = reject_symlink_if_exists(&root.join("sparkles.lock"), "database lock file")?
        && !meta.file_type().is_file()
    {
        return Err(Error::Corrupt(
            "database lock file is not a regular file".into(),
        ));
    }
    // Unknown legacy roots may still receive the existing supported metadata
    // upgrade, but an actual CURRENT must already exist and name a real
    // generation directory inside the root. Known recovery cannot migrate or
    // substitute an identity. Neither path creates an empty root.
    let gen_name = validate_current_generation(root)?;
    if let Some(meta) = reject_symlink_if_exists(&root.join(&gen_name).join("wal.log"), "wal.log")?
        && !meta.file_type().is_file()
    {
        return Err(Error::Corrupt("wal.log is not a regular file".into()));
    }
    if let Some(meta) = reject_symlink_if_exists(
        &root.join(&gen_name).join("delta.vocab"),
        "delta vocabulary",
    )? && !meta.file_type().is_file()
    {
        return Err(Error::Corrupt(
            "delta vocabulary is not a regular file".into(),
        ));
    }
    if let Some(meta) = reject_symlink_if_exists(&root.join("commits.bin"), "commits.bin")?
        && !meta.file_type().is_file()
    {
        return Err(Error::Corrupt("commits.bin is not a regular file".into()));
    }
    if let Some(meta) =
        reject_symlink_if_exists(&root.join(branching::MERGES_FILE), branching::MERGES_FILE)?
        && !meta.file_type().is_file()
    {
        return Err(Error::Corrupt(format!(
            "{} is not a regular file",
            branching::MERGES_FILE
        )));
    }
    if !reject_root_symlink {
        if let Some(meta) = reject_symlink_if_exists(
            &root.join(branching::BRANCHES_FILE),
            branching::BRANCHES_FILE,
        )? && !meta.file_type().is_file()
        {
            return Err(Error::Corrupt(format!(
                "{} is not a regular file",
                branching::BRANCHES_FILE
            )));
        }
        if let Some(meta) =
            reject_symlink_if_exists(&root.join(branching::BRANCHES_DIR), branching::BRANCHES_DIR)?
            && !meta.file_type().is_dir()
        {
            return Err(Error::Corrupt(format!(
                "{} is not a directory",
                branching::BRANCHES_DIR
            )));
        }
    }
    Ok(())
}

// A spaced label can lie strictly between two valid ids. Only the
// generation's rank mapping establishes membership.
fn valid_base_labels(generation: &Generation, q: &[Id; 4]) -> bool {
    generation.meta.directory.is_none()
        || q.iter()
            .all(|&id| id.tag() != Tag::Vocab || generation.vocab.rank(id).is_some())
}

impl Snapshot {
    /// Keep an originating store resident for a streaming reader.
    #[doc(hidden)]
    pub fn reader_lease(&self) -> Option<Arc<()>> {
        self.history_origin
            .as_ref()?
            .upgrade()
            .map(|origin| origin.readers.clone())
    }
}

// Fail closed on unreadable settings. In particular jobs.json owns the
// recurring schedule, delivery retries and terminal retention even when no
// worker is currently running. A disabled owner may still have durable work.
fn background_files(root: &Path) -> Result<bool> {
    for name in [
        "jobs.json",
        "asks.json",
        "replication.json",
        "git-sync.json",
        "compaction.json",
        "maintenance.json",
        "graphrag.json",
        "ontology-classify.json",
        "text.pending.json",
        "memory.json",
        "vector.json",
        "reasoning.json",
        "managed.json",
    ] {
        if reject_symlink_if_exists(&root.join(name), name)?.is_some() {
            return Ok(true);
        }
    }
    let views = root.join("views");
    if reject_symlink_if_exists(&views, "views")?.is_some() {
        return Ok(std::fs::read_dir(views)?.next().transpose()?.is_some());
    }
    Ok(false)
}

fn history_timers(root: &Path, id: uuid::Uuid) -> Result<bool> {
    let h = crate::history::read_file(root, id)?;
    Ok(!h.schedules.is_empty()
        || h.retention.is_on()
        || h.catalog.is_on()
        || h.pins.values().any(|p| p.warm || p.expires_ms.is_some()))
}

impl Store {
    /// After exclusive close, detached snapshots may still need lazy
    /// mappings. Reserve them before a catalog move can invalidate paths.
    #[doc(hidden)]
    pub fn pin_before_root_move(root: &Path) -> Result<()> {
        crate::index::ranges::pin_before_unlink(root)
    }

    /// Local identity and deadline discovery only. Never create a missing
    /// generation or contact a segment backend on the discovery path.
    #[doc(hidden)]
    pub fn can_defer(root: &Path, expected: Option<uuid::Uuid>) -> Result<bool> {
        check_existing_root(root, expected, false)?;
        let Some(id) = commit::read_dataset_file(root)? else {
            return Ok(false);
        };
        Ok(expected == Some(id)
            && !background_files(root)?
            && !history_timers(root, id)?
            && branching::background_members(root, id)?.is_empty())
    }

    #[doc(hidden)]
    pub fn background_branches(&self) -> Result<Vec<String>> {
        match self.root() {
            Some(root) if !self.is_branch() => {
                branching::background_members(root, self.dataset_id())
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Caller must still prove exclusive ownership before disposal.
    #[doc(hidden)]
    pub fn idle_pinned(&self, owns_views_worker: bool) -> bool {
        self.root()
            .is_none_or(|root| background_files(root).unwrap_or(true))
            || self.has_reader_leases(owns_views_worker)
    }

    fn has_reader_leases(&self, owns_views_worker: bool) -> bool {
        Arc::strong_count(&self.history_origin.readers) != 1
            || self.try_lock_writer_mutex().is_none_or(|writer| {
                // A completed group can retain its published head until the
                // next writer. Only that identical Arc is an internal owner.
                let head = self.current.load_full();
                let staged = writer
                    .staged
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(s, &head));
                Arc::strong_count(&head) > 2 + usize::from(staged)
            })
            || self.replay_fences.has_any()
            || self.commits.receiver_count() > usize::from(owns_views_worker)
            || self.history.as_ref().is_some_and(|history| {
                history.try_lock().is_none_or(|h| {
                    !h.leases.is_empty()
                        || !h.schedules.is_empty()
                        || h.retention.is_on()
                        || h.catalog.is_on()
                        || h.pins.values().any(|p| p.warm || p.expires_ms.is_some())
                        || h.cache
                            .iter()
                            .any(|entry| Arc::strong_count(&entry.snap) > 1)
                })
            })
            || (!self.is_branch() && self.branch_set().is_some_and(|set| set.has_residents()))
    }

    /// A fresh in-memory store (Jena `DatasetGraphFactory.createTxnMem()` equivalent).
    pub fn in_memory(opts: StoreOptions) -> Store {
        let root = CommitInfo {
            seq: 0,
            timestamp_ms: commit::now_ms(),
            kind: CommitKind::Create,
            inserted: 0,
            deleted: 0,
            quads: 0,
            generation: 0,
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: true,
            unvalidated: false,
        };
        let gen_ = Arc::new(Generation::empty(DeltaVocab::in_memory()));
        Self::in_memory_from(
            opts,
            gen_,
            0,
            BTreeMap::new(),
            root,
            uuid::Uuid::new_v4(),
            None,
        )
    }

    /// An isolated, request-owned store whose snapshots must stay inside the request.
    pub fn private_memory(
        mut opts: StoreOptions,
        parent: Option<sparkles_budget::ParentHandle>,
    ) -> Result<Store> {
        if let Some(parent) = parent {
            let mut memory = sparkles_budget::LiveCredit::new(parent);
            memory
                .try_add(16 << 10)
                .map_err(crate::access::preparation::parent_error)?;
            // The private copy needs neither a larger rebuilt generation nor a change log.
            opts.bulk_threshold = u64::MAX;
            opts.change_log = false;
            let mut store = Self::in_memory(opts);
            store.private_memory = Some(Mutex::new(memory));
            return Ok(store);
        }
        Ok(Self::in_memory(opts))
    }

    fn admit_private_storage(&self, bytes: u64) -> Result<()> {
        if let Some(memory) = &self.private_memory {
            let mut memory = memory.lock();
            let target = bytes
                .saturating_sub(self.shared_bytes)
                .saturating_add(16 << 10);
            let growth = target.saturating_sub(memory.live());
            memory
                .try_add(growth)
                .map_err(crate::access::preparation::parent_error)?;
        }
        Ok(())
    }

    /// An in-memory store whose base is the generation `gen_` (built in a temporary
    /// directory it owns), with root commit `root`: a new store, or an in-memory clone.
    pub(crate) fn in_memory_from(
        opts: StoreOptions,
        gen_: Arc<Generation>,
        next_bnode: u64,
        prefixes: BTreeMap<String, String>,
        root: CommitInfo,
        dataset_id: uuid::Uuid,
        forked_from: Option<ForkedFrom>,
    ) -> Store {
        Self::in_memory_in_family(
            opts,
            gen_,
            next_bnode,
            prefixes,
            root,
            dataset_id,
            forked_from,
            family::Family::new(None),
        )
    }

    /// Construct a member with the original opening's runtime identity before any
    /// resource can be exposed. Ordinary memory clones start their own family.
    #[allow(clippy::too_many_arguments)]
    fn in_memory_in_family(
        opts: StoreOptions,
        gen_: Arc<Generation>,
        next_bnode: u64,
        prefixes: BTreeMap<String, String>,
        root: CommitInfo,
        dataset_id: uuid::Uuid,
        forked_from: Option<ForkedFrom>,
        family: Arc<family::Family>,
    ) -> Store {
        let cache = Store::block_cache_for(&opts);
        let results = Store::result_cache_for(&opts);
        let mut limits = Store::log_limits(&opts);
        if limits.default_max_bytes == 0 || limits.default_max_bytes > 64 << 20 {
            limits.default_max_bytes = 64 << 20;
        }
        let changelog = Some(ChangeLog::memory(dataset_id, limits));
        // an in-memory store's keyspace is enabled by its jobs handle, and lives as
        // long as the store
        let control_log = None;
        let control_state = None;
        let mem_history = Some(Arc::new(Mutex::new(Default::default())));
        let current = Arc::new(ArcSwap::from_pointee(
            SnapshotBuilder::of_generation(
                Shared {
                    dataset_id,
                    branch_id: dataset_id,
                    cache: &cache,
                    results: &results,
                    union_default_graph: opts.union_default_graph,
                    aggregate_errors: opts.aggregate_errors,
                    geo_op_vertices: opts.geo_op_vertices,
                    change_log: changelog.clone(),
                    managed: Some(family.managed.clone()),
                    history_origin: None,
                },
                gen_,
                root.seq,
            )
            .build(),
        ));
        let history_origin = Arc::new(evidence_view::HistoryOrigin::new_memory(
            dataset_id,
            dataset_id,
            mem_history.clone(),
            family.managed.clone(),
            Arc::downgrade(&current),
        ));
        {
            let mut init = (*current.load_full()).clone();
            init.history_origin = Some(evidence_view::HistoryOriginHandle::Resident(
                Arc::downgrade(&history_origin),
            ));
            current.store(Arc::new(init));
        }
        let store = Store {
            tier_binding: None,
            root: None,
            group: None,
            commit_stats: Default::default(),
            current,
            writer: Arc::new(Mutex::new(WriterState {
                pending_compaction_cleanup: None,
                wal: None,
                wal_len: 0,
                tail: wal::Tail::new(0, 0),
                next_bnode,
                head: root,
                poisoned: false,
                staged: None,
                closed: false,
                tap: None,
                control_log,
            })),
            cache,
            results,
            prefixes: Mutex::new(prefixes),
            prefixes_poisoned: AtomicBool::new(false),
            removed_prefixes: Mutex::new(BTreeSet::new()),
            prefix_filter: Mutex::new((0, None)),
            imported_opening: None,
            _lock: None,
            family: family.clone(),
            _close_complete: Arc::new(()),
            private_memory: None,
            shared_bytes: 0,
            overlay: None,
            dataset_id: ArcSwap::from_pointee(dataset_id),
            role: Arc::new(parking_lot::RwLock::new(crate::replication::Role::Primary)),
            lineage: parking_lot::RwLock::new(Vec::new()),
            replication: Mutex::new(replication::ReplicationRuntime::default()),
            replica_holds: Arc::new(ArcSwap::from_pointee(Vec::new())),
            forked_mem: forked_from,
            catalog: Arc::new(Mutex::new(Catalog::memory(root, opts.memory_commit_ring))),
            annotations: Arc::new(Mutex::new(crate::annotations::Annotations::memory(
                opts.commit_digests,
            ))),
            clock: Arc::new(Mutex::new(None)),
            text: Default::default(),
            #[cfg(feature = "text")]
            text_recovery: Default::default(),
            #[cfg(feature = "text")]
            text_lifecycle: Default::default(),
            geo: Default::default(),
            vector: Default::default(),
            embed: Arc::new(crate::vector::embed::Embedder::of_dataset(
                family.embedding.clone(),
            )),
            deltas: Default::default(),
            history: None,
            mem_history,
            history_origin,
            changelog,
            replay_fences: Default::default(),
            guard: parking_lot::RwLock::new(None),
            guard_observer: parking_lot::RwLock::new(None),
            guard_required: AtomicBool::new(false),
            guard_missing_reason: parking_lot::RwLock::new(None),
            merge_gate: parking_lot::RwLock::new(None),
            reasoning_writer_ns: AtomicU64::new(0),
            proof_publication: AtomicU64::new(0),
            reasoning_sample: Mutex::new(None),
            writers_waiting: Default::default(),
            writer_callbacks: Default::default(),
            replay_settlement_due: Default::default(),
            wal_end: AtomicU64::new(0),
            terminology_check: Default::default(),
            commit_views: Default::default(),
            commits: tokio::sync::watch::Sender::new(root.seq),
            quota: Arc::new(quota::Quota::open(None, None).expect("no file to read in memory")),
            branching: Default::default(),
            compaction: compaction::Track::new(0, None, Some(root.timestamp_ms)),
            describe: Default::default(),
            aggregate_errors: Default::default(),
            query_config_revision: AtomicU64::new(0),
            definitions: Default::default(),
            #[cfg(any(test, feature = "failpoints"))]
            failpoints: Default::default(),
            #[cfg(any(test, feature = "failpoints"))]
            control_refusal: Default::default(),
            #[cfg(any(test, feature = "failpoints"))]
            merge_history_reads: AtomicUsize::new(0),
            control: arc_swap::ArcSwapOption::new(control_state),
            opts,
        };
        let set = branching::BranchSet::memory(
            dataset_id,
            &store.opts,
            store.cache.clone(),
            store.quota.clone(),
            family,
        );
        set.set_main(&store);
        let mut store = store;
        if let Some(mem) = &store.mem_history {
            mem.lock().replay_fences = Some(store.replay_fences.view());
        }
        if let Some(log) = &store.changelog {
            log.bind_replay_floor(store.replay_fences.floor_atomic());
        }
        store.branching.set = branching::SetRef::Owner(set);
        store.open_geo();
        store.digest_root(&root);
        store
    }

    /// Open (or create) a persistent store rooted at `root`.
    ///
    /// With the `text` feature, a configured missing/damaged text index recovers in
    /// the background. RDF queries/writes remain available; text queries report
    /// [`Error::TextUnavailable`] until a ready view is published. Healthy index
    /// verification and covered WAL catch-up still complete before this returns.
    pub fn open(root: &Path, opts: StoreOptions) -> Result<Store> {
        Self::open_with_index_settings(root, opts, None)
    }

    #[doc(hidden)]
    pub fn open_with_index_settings(
        root: &Path,
        opts: StoreOptions,
        source: Option<IndexSettingsSource>,
    ) -> Result<Store> {
        if branching::read_branch_file(root)?.is_some() {
            return Err(crate::branch::invalid_branch(format!(
                "{} is a branch of a dataset; open the dataset's directory and choose the branch",
                root.display()
            )));
        }
        Self::open_inner(root, opts, None, OpenMode::Create, source, true)
    }

    /// Open only an existing root, optionally requiring its original dataset UUID.
    /// Missing recovery files refuse without creating a root or empty generation.
    /// Identity is checked again under actual process exclusion before recovery.
    #[doc(hidden)]
    pub fn open_existing(
        root: &Path,
        opts: StoreOptions,
        expected: Option<uuid::Uuid>,
    ) -> Result<Store> {
        if branching::read_branch_file(root)?.is_some() {
            return Err(crate::branch::invalid_branch(
                "an existing dataset root cannot be a member branch",
            ));
        }
        Self::open_inner(root, opts, None, OpenMode::Existing(expected), None, true)
    }

    /// Open the store of a branch (by the dataset's [`BranchSet`]).
    fn open_branch(
        root: &Path,
        opts: StoreOptions,
        ctx: branching::OpenCtx,
        mode: OpenMode,
    ) -> Result<Store> {
        Self::open_inner(root, opts, Some(ctx), mode, None, true)
    }

    fn open_inner(
        root: &Path,
        mut opts: StoreOptions,
        mut ctx: Option<branching::OpenCtx>,
        mode: OpenMode,
        index_settings_source: Option<IndexSettingsSource>,
        collect_on_open: bool,
    ) -> Result<Store> {
        opts.build.check_index_format()?;
        // Do not retain startup hooks in the store or propagate them to branch opens.
        let progress = opts.replay_progress.take();
        let progress = progress.as_deref();
        // A database whose migration stopped part way is refused, before this open
        // creates the directory a missing root would get, and again under the lock
        // in case a migration started in between. Branch stores live inside the root.
        if ctx.is_none() {
            crate::migrate::check_not_pending(root)?;
        }
        commit::check_dataset_compatibility(root)?;
        match mode {
            OpenMode::Create => {
                check_recovery(root)?;
                std::fs::create_dir_all(root)?;
            }
            OpenMode::Existing(expected) => check_existing_root(root, expected, ctx.is_some())?,
        }
        // A refused open leaves the directory as it was, so it does not create the lock file
        // either. The same checks run again under the lock, which decides.
        if reject_symlink_if_exists(&root.join("sparkles.lock"), "database lock file")?.is_none() {
            preflight_open(root, ctx.is_some())?;
        }
        let lock = Arc::new(acquire_dir(root)?);
        if ctx.is_none() {
            crate::migrate::check_not_pending(root)?;
        }
        // Pending state must be checked first: an old descriptor can survive both
        // migration renames, after which only file identity detects the stale lock.
        // Branch roots follow the same identity rule under their parent's exclusion.
        verify_database_lock(root, &lock)?;
        let tier_binding = opts
            .segment_tier
            .as_ref()
            .map(|t| tier::Binding::register(root, t))
            .transpose()?;
        if let OpenMode::Existing(expected) = mode {
            check_existing_root(root, expected, ctx.is_some())?;
            if let Some(c) = ctx.as_mut() {
                // Validate the immutable family descriptor under the acquired member
                // lock and refresh `configuration_origin` before startup recovery uses it.
                let descriptor =
                    branching::require_family_branch_file(root, c.ident.dataset_id, &c.entry)?;
                c.ident.configuration_origin = descriptor.configuration_origin;
            }
        }
        // Declare both leases before opening resources, so failed construction also
        // destroys those resources before releasing root process exclusion.
        let family = ctx.as_ref().map_or_else(
            || family::Family::new(Some(lock.clone())),
            |c| c.family.clone(),
        );
        // Every check before any root writer runs, the holder of the lock included.
        let state = preflight_open(root, ctx.is_some())?;
        if ctx.is_none() {
            *family.index_settings.runtime.lock() = index_settings::read(root)?;
            *family.index_settings.source.write() = index_settings_source;
            if let Some(state) = state {
                family.store_managed(Some(Arc::new(state)));
            }
        }
        record_holder(&lock)?;
        // Validate `replication.json` version BEFORE modifying any file on disk, clean up
        // incomplete `.seed-*` staging directories, and finish any interrupted promotion
        // idempotently (spec F10 §5.3, §6).
        let mut rep_file = if ctx.is_none() {
            let rep = replication::load_and_recover_replication(root)?;
            replication::cleanup_seed_dirs(root);
            rep
        } else {
            crate::replication::ReplicationFile::primary()
        };
        let initial_role = rep_file.role()?;
        let configuration_preparation = managed_history::administrative_preparation()?;
        if ctx.is_none() {
            // Pin import selection before generation creation, replay, recovery
            // or catalog changes. Branches share this actual family's receipt.
            family.select_opening_origin(root, &lock, &configuration_preparation)?;
        }
        let current_file = root.join("CURRENT");
        if reject_symlink_if_exists(&current_file, "CURRENT")?.is_none() {
            if matches!(mode, OpenMode::Existing(_)) {
                return Err(Error::Corrupt(
                    "existing dataset lost CURRENT before recovery".into(),
                ));
            }
            refuse_generations_without_current(root)?;
            // a new database: its id, an empty generation holding the root commit, the
            // catalog, and CURRENT last (the commit point of the creation)
            let id = match commit::read_dataset_file(root)? {
                Some(id) => id,
                None => {
                    let id = uuid::Uuid::new_v4();
                    let bytes = commit::dataset_file_bytes(id, "create", commit::now_ms());
                    write_atomic(&root.join("dataset.json"), &bytes)?;
                    id
                }
            };
            let name = "gen-0001";
            let dir = root.join(name);
            let build = family.index_settings.build_options(&opts.build, None);
            Builder::new(&dir, build)?.finish()?;
            let first = CommitInfo {
                seq: 0,
                timestamp_ms: commit::now_ms(),
                kind: CommitKind::Create,
                inserted: 0,
                deleted: 0,
                quads: 0,
                generation: 1,
                bulk: false,
                exact: true,
                reconstructed: false,
                default_graph: true,
                unvalidated: false,
            };
            write_synced(
                &dir.join("commit.json"),
                &commit::gen_commit_bytes(id, "create", &first),
            )?;
            Catalog::create(&root.join("commits.bin"), id, first)?;
            sync_dir(&dir)?;
            sync_dir(root)?;
            write_atomic(&current_file, name.as_bytes())?;
        }
        let name = validate_current_generation(root)?;
        if ctx.is_none() {
            replication::recover_pending_adoption_files(root, &mut rep_file, &name)?;
        }
        let gen_no = commit::generation_number(&name);
        let cache = match &ctx {
            Some(c) => c.cache.clone(),
            None => Store::block_cache_for(&opts),
        };
        let gen_dir = root.join(&name);
        let mut gen_ = match link::read_link(&gen_dir)? {
            Some(f) if ctx.is_some() => {
                Generation::open_linked(&gen_dir, &name, root, f, false, &cache)?
            }
            Some(_) => {
                return Err(Error::Corrupt(format!(
                    "{} is a linked generation outside a branch",
                    gen_dir.display()
                )));
            }
            None => Generation::open(&gen_dir, &name, true)?,
        };
        if let Some(c) = &ctx {
            for g in &c.share {
                gen_.share_blocks_with(g);
            }
        }
        // Only the live main generation. Opening retained snapshots or
        // linked branches should not repeat this speculative I/O.
        #[cfg(unix)]
        if ctx.is_none()
            && crate::index::io_hints()
            && let Some(num) = gen_.vocab.numeric()
        {
            num.prefetch_open(opts.cache_bytes);
        }
        let results = Store::result_cache_for(&opts);
        let mut next_bnode = gen_.meta.next_bnode;
        // a branch numbers its blank nodes in its own range
        let bnode_floor = ctx
            .as_ref()
            .map_or(0, |c| crate::branch::bnode_range_start(c.ident.ordinal));
        next_bnode = next_bnode.max(bnode_floor);
        // prefixes.json holds the whole map once written (so removals persist); the
        // generation's own prefixes are used until then
        let mut prefixes = gen_.meta.prefixes.clone();
        if let Ok(p) = std::fs::read(root.join("prefixes.json"))
            && let Ok(p) = serde_json::from_slice::<BTreeMap<String, String>>(&p)
        {
            prefixes = p;
        }
        let removed_prefixes: BTreeSet<String> = std::fs::read(root.join(REMOVED_PREFIXES_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // The commit the generation's base index holds. Only a pre-release database has
        // a current generation without a dataset.json, and the cutoff of spec X16 Phase
        // 1 refuses it with the dump-and-reload message instead of giving it a baseline.
        let Some(dataset_id) = commit::read_dataset_file(root)? else {
            return Err(Error::Unsupported(format!(
                "{}: dataset.json is missing, which only a database written before the \
                 first release lacks. {}",
                root.display(),
                crate::formats::dump_and_reload(None)
            )));
        };
        let catalog_path = root.join("commits.bin");
        let physical_commit = match commit::read_gen_commit_full(&root.join(&name))? {
            Some(physical) => {
                if physical.dataset_id != dataset_id {
                    return Err(Error::Corrupt(format!(
                        "{name}/commit.json belongs to dataset {}, not {dataset_id}",
                        physical.dataset_id
                    )));
                }
                physical
            }
            // Only a pre-release build left a current generation without its
            // commit.json, and the cutoff refuses it instead of giving it a
            // baseline commit.
            None => {
                return Err(Error::Unsupported(format!(
                    "{name}/commit.json is missing, which only a generation written \
                         before the first release lacks. {}",
                    crate::formats::dump_and_reload(commit::read_written_by(root).as_deref())
                )));
            }
        };
        let base = physical_commit.commit;
        let base_configuration = physical_commit.configuration;
        let configuration_root = if ctx.is_some() {
            link::dataset_root_of(root)?
        } else {
            root.to_path_buf()
        };
        let configuration_state = family.managed.load_full();
        let gen_ = Arc::new(gen_);
        let (mut configuration_references, imported_opening) = if ctx.is_none()
            && family.has_destination_origin()
        {
            let pending = configuration_history::ImportedOpening::opening(
                root,
                &family,
                &lock,
                &gen_,
                &physical_commit,
                &configuration_preparation,
            )?
            .ok_or_else(|| {
                managed_history::unavailable("destination import origin disappeared during open")
            })?;
            (None, Some(pending))
        } else {
            let mut refs = configuration_history::primary::References::new(
                &configuration_root,
                ctx.as_ref().map_or(dataset_id, |ctx| ctx.ident.dataset_id),
                dataset_id,
                ctx.as_ref().and_then(|ctx| {
                    ctx.ident
                        .configuration_origin
                        .as_ref()
                        .map(|origin| (ctx.ident.from.seq, origin))
                }),
                configuration_state.as_deref(),
                &configuration_preparation,
            )?;
            if ctx.is_some()
                && let crate::history::ConfigurationBinding::ImportedUnbound { source } =
                    base_configuration
            {
                refs.check_imported_unbound_base(base.seq, base_configuration)?;
                configuration_history::verify_imported_identity_for_family(
                    &configuration_root,
                    &family,
                    source,
                    &configuration_preparation,
                )?;
            } else {
                refs.generation(base.seq, base_configuration)?;
            }
            (Some(refs), None)
        };
        // replay the WAL (a linked generation's onto the delta of its starting commit)
        let wal_path = root.join(&name).join("wal.log");
        let mut delta = gen_.base_delta();
        let mut version = 0;
        let mut replayed: Vec<CommitInfo> = Vec::new();
        // the quads each replayed commit changed, for catching up the full-text index
        let text_on = cfg!(feature = "text")
            && (root.join("text.json").exists() || root.join("text.pending.json").exists());
        let mut wal_text: Vec<(u64, Vec<[Id; 4]>)> = Vec::new();
        let mut wal_len = 0u64;
        let mut wal_index = wal::WalIndex::new(base.seq);
        let annotated = crate::annotations::seqs_of(root, dataset_id);
        let mut truncated = false;
        let mut wal_control = Vec::new();
        // the repair of the log's tail, made only once the control keyspace recovered
        let mut wal_repair = None;
        let mut imported_retained: Option<Arc<configuration_history::ImportedRetained>> = None;
        if let Some(mut wal_file) = open_nofollow_read(&wal_path, "wal.log")? {
            let extent = wal_file.metadata()?.len();
            let from = ReplayFrom {
                progress,
                generation: &gen_,
                cache: &cache,
                results: &results,
                base,
                gen_no,
                next_bnode,
                keep_touched: text_on,
                path: &wal_path,
                start: gen_.base_delta(),
                annotated: annotated.as_ref(),
            };
            let r = if let Some(pending) = imported_opening {
                // Imported origins authenticate and replay the very same bytes.
                let mut buf = Vec::new();
                wal_file.read_to_end(&mut buf)?;
                let completed = pending.replay(&from, &buf, &configuration_preparation)?;
                imported_retained = Some(Arc::new(completed.imports));
                completed.replay
            } else {
                let refs = configuration_references
                    .as_mut()
                    .expect("primary references");
                replay_wal(
                    &from,
                    wal_file,
                    extent,
                    &mut |_, _| Ok(()),
                    &mut |observation| refs.observation(observation),
                )?
            };
            wal_len = r.good as u64;
            if let Some(p) = progress {
                p.scanned.fetch_max(wal_len, Ordering::Relaxed);
            }
            if r.good == 0 || r.good as u64 != extent {
                wal_repair = Some(r.good as u64);
            }
            wal_index = r.index;
            delta = r.delta;
            version = r.version;
            replayed = r.commits;
            next_bnode = r.next_bnode.max(bnode_floor);
            wal_text = r.touched;
            wal_control = r.control;
        } else if let Some(pending) = imported_opening {
            imported_retained = Some(Arc::new(pending.verify_no_wal()?));
        }
        drop(configuration_references);
        drop(configuration_state);
        drop(configuration_preparation);
        // The control keyspace of the main store, recovered before anything is written,
        // the repair of the log's tail and the catalog's included: an integrity error
        // changes no file (spec C26 §7.2). A branch has none.
        let head_seq = replayed.last().map_or(base.seq, |c| c.seq);
        let wal_version = if reject_symlink_if_exists(&wal_path, "wal.log")?.is_some() {
            wal::file_version(&wal_path).unwrap_or(0)
        } else {
            0
        };
        let control_opened = if ctx.is_none() {
            control_store::recover_at_open(
                root,
                std::mem::take(&mut wal_control),
                head_seq,
                control_store::jobs_configured(root, wal_version),
            )?
        } else if !wal_control.is_empty() {
            return Err(Error::Corrupt(format!(
                "{}: a branch's log carries control frames",
                wal_path.display()
            )));
        } else {
            None
        };
        // Read `commits.bin` once before any WAL repair or catalog reconciliation:
        // 1. Refuse before mutating `wal.log` or `commits.bin` whenever an intact catalog
        //    for this dataset and generation already proves `head_seq + 1` was published,
        //    covering damaged tails, clean commit-boundary truncations, and a missing WAL.
        // 2. Reuse the same validated catalog entries in `Catalog::open_with_existing` so
        //    ordinary opens with WAL preallocation never scan `commits.bin` twice.
        reject_symlink_if_exists(&catalog_path, "commits.bin")?;
        let existing_catalog = commit::read_catalog(&catalog_path)?;
        if let Some(published) = catalog_published_beyond_wal(
            &catalog_path,
            existing_catalog.as_ref(),
            dataset_id,
            base,
            gen_no,
            head_seq,
        )? {
            return Err(Error::Corrupt(format!(
                "{}: WAL ended at commit {head_seq}, but commits.bin already published \
                 commit {} (generation {})",
                wal_path.display(),
                published.seq,
                published.generation,
            )));
        }
        match wal_repair {
            // No complete header record, so no committed record either: an empty file,
            // or the header record a crash tore at the log's creation, whether it left
            // zeros or a prefix of the header. The log holds nothing, so it is created
            // again below with its header, and the writer starts after that header. A
            // complete header counts as the log's first good part.
            Some(0) => {
                reject_symlink_if_exists(&wal_path, "wal.log")?;
                std::fs::remove_file(&wal_path)?;
                sync_dir(&root.join(&name))?;
            }
            Some(good) => {
                open_nofollow_write(&wal_path, "wal.log")?.set_len(good)?;
                truncated = true;
            }
            None => {}
        }
        if ctx.is_none() {
            replication::apply_pending_batch_metadata(&rep_file, &mut replayed);
        }
        let mut catalog = Catalog::open_with_existing(
            &catalog_path,
            dataset_id,
            base,
            &replayed,
            existing_catalog,
        )?;
        // the catalog's record of the head: a commit that a compaction carried into this
        // generation's log keeps the generation it was made in
        let head = replayed
            .last()
            .map(|c| catalog.get(c.seq).filter(|r| r.seq == c.seq).unwrap_or(*c))
            .unwrap_or(base);
        reconcile_staged_prefixes(
            root,
            head.seq,
            control_opened.as_ref().map(|o| o.state.seq),
            &mut prefixes,
        )?;
        // The settings files were checked by the preflight after the lock, and every file
        // this open read is in a version this build reads. The release now writes the
        // database: record it in dataset.json, and require the reader of the
        // files it creates (a log with a header record) before it creates any.
        commit::note_writer(root)?;
        let wal_existed = wal_path.exists();
        let control_on = control_opened.is_some();
        if control_on
            && wal_existed
            && (1..crate::formats::WAL_CONTROL_VERSION).contains(&wal::file_version(&wal_path)?)
        {
            // an enablement stopped before it upgraded the current log's header
            upgrade_wal_header_at(&wal_path)?;
        }
        let wal = wal::open_for_append(
            &wal_path,
            wal::version_with(
                managed_history::activated(family.managed.load().state.as_deref(), Some(root)),
                control_on,
            ),
        )?;
        if !wal_existed {
            // a new log starts with its header record
            wal_len = wal::HEADER_BYTES;
        }
        // The log's directory entry is durable before the writer starts. The file's own
        // sync does not cover the entry, and a power loss after the first commits would
        // otherwise lose the whole log with them. Every writable open syncs it, since an
        // open that failed after creating the log leaves the entry unsynced for the next.
        sync_dir(&root.join(&name))?;
        // What this open read is where the writes to come start, so it must be durable
        // first. A process that stopped without syncing can leave bytes that are only
        // in the page cache, and a direct write after them would be durable while
        // they are not. The delta vocabulary also drops anything past its complete
        // entries here, after the replay has accepted them.
        // A truncation to an empty log must be durable too, before anything is appended.
        if wal_len > 0 || truncated {
            wal.sync_data()?;
            #[cfg(test)]
            open_step("wal-synced");
        }
        gen_.dvocab.settle()?;
        #[cfg(test)]
        open_step("vocab-settled");
        import_journal::discard_uncommitted(root, head.seq)?;
        // the control log's accepted prefix is durable after the log it follows
        let control_log = match &control_opened {
            Some(o) => Some(control_store::settle_at_open(root, o)?),
            None => None,
        };
        let control_state = control_opened.map(|o| Arc::new(o.state));
        *gen_.wal_index.lock() = Some(wal_index);
        let min_history_gen = if ctx.is_none() {
            rep_file.effective_min_history_generation(&name)
        } else {
            0
        };
        if ctx.is_none() {
            // the builds of staged loads that a crash interrupted, whichever generation
            // they would have become
            staged_load::reclaim_stages(root, dataset_id);
        }
        let mut history = open_history(
            root,
            dataset_id,
            gen_no,
            min_history_gen,
            head.seq,
            true,
            &catalog,
        )?;
        // the dataset's source holds, which its branches share, before anything is
        // collected
        if ctx.is_none() {
            family
                .holds
                .install(crate::holds::load_dir(root, dataset_id));
        }
        history.held = Some(crate::holds::HeldView {
            index: family.holds.index.clone(),
            store: dataset_id,
        });
        let mut annotations = crate::annotations::Annotations::open(
            root,
            dataset_id,
            head.seq,
            opts.commit_digests,
            opts.wal_direct_writes,
        )?;
        if ctx.is_none() {
            replication::reconcile_open_replication(
                root,
                &mut rep_file,
                &name,
                head.seq,
                dataset_id,
                &mut catalog,
                &mut annotations,
            )?;
        }
        #[cfg(test)]
        open_step("annotations-open");
        let quota = match &ctx {
            Some(c) => c.quota.clone(),
            None => Arc::new(quota::Quota::open(Some(root), opts.max_disk_bytes)?),
        };
        let changelog = Some(changelog::ChangeLog::open(
            root,
            dataset_id,
            Store::log_limits(&opts),
            quota.clone(),
        )?);
        quota.register_store(dataset_id);
        let mut branching = branching::Branching {
            merges: Mutex::new(branching::MergeLog::open(root, head.seq)?),
            ..Default::default()
        };
        match ctx {
            Some(c) => {
                *branching.name.get_mut() = c.ident.name.clone();
                branching.ident = Some(c.ident);
                branching.set = branching::SetRef::Member(c.set);
                branching.protected = AtomicBool::new(c.protected);
                branching.next_ordinal = AtomicU64::new(c.next_ordinal);
            }
            None => {
                let set = BranchSet::load(
                    root,
                    dataset_id,
                    &opts,
                    cache.clone(),
                    quota.clone(),
                    family.clone(),
                )?;
                branching.protected = AtomicBool::new(set.main_protected());
                branching.next_ordinal = AtomicU64::new(set.next_ordinal());
                branching.set = branching::SetRef::Owner(set);
            }
        }
        let owner_dataset_id = branching
            .ident
            .as_ref()
            .map_or(dataset_id, |i| i.dataset_id);
        let history_arc = Some(Arc::new(Mutex::new({
            let mut history = history;
            history.use_budget(match &opts.shared {
                Some(s) => s.caches.history().clone(),
                None => Arc::new(caches::ByteBudget::new(opts.history_cache_bytes)),
            });
            history
        })));
        let managed_root = branching
            .set()
            .filter(|s| !s.is_memory())
            .map(|s| s.root().to_path_buf())
            .unwrap_or_else(|| root.to_path_buf());
        let current = Arc::new(ArcSwap::from_pointee(
            SnapshotBuilder::of_generation(
                Shared {
                    dataset_id: owner_dataset_id,
                    branch_id: dataset_id,
                    cache: &cache,
                    results: &results,
                    union_default_graph: opts.union_default_graph,
                    aggregate_errors: opts.aggregate_errors,
                    geo_op_vertices: opts.geo_op_vertices,
                    change_log: changelog.clone(),
                    managed: Some(family.managed.clone()),
                    history_origin: None,
                },
                gen_,
                head.seq,
            )
            .delta(delta)
            .version(version)
            .build(),
        ));
        let history_origin = Arc::new(evidence_view::HistoryOrigin::new_persistent(
            owner_dataset_id,
            dataset_id,
            root.to_path_buf(),
            managed_root,
            history_arc.clone(),
            family.managed.clone(),
            Arc::downgrade(&current),
            cache.clone(),
            results.clone(),
            opts.union_default_graph,
            opts.aggregate_errors,
            opts.geo_op_vertices,
            opts.history_cache_bytes,
        ));
        {
            let mut init = (*current.load_full()).clone();
            init.derived = DerivedLayer::recover(root, &init, &head).unwrap_or_else(|error| {
                tracing::warn!(target: "sparkles::store", %error, "ignoring unreadable derived layer");
                None
            });
            init.history_origin = Some(evidence_view::HistoryOriginHandle::Resident(
                Arc::downgrade(&history_origin),
            ));
            current.store(Arc::new(init));
        }
        let store = Store {
            tier_binding,
            root: Some(root.to_path_buf()),
            group: Some(Arc::new(group::Coordinator::default())),
            commit_stats: Default::default(),
            current,
            writer: Arc::new(Mutex::new(WriterState {
                pending_compaction_cleanup: None,
                wal: Some(Arc::new(wal)),
                wal_len,
                tail: wal::Tail::new(wal_len, wal_len),
                next_bnode,
                head,
                poisoned: false,
                staged: None,
                closed: false,
                tap: None,
                control_log,
            })),
            cache,
            results,
            prefixes: Mutex::new(prefixes),
            prefixes_poisoned: AtomicBool::new(false),
            removed_prefixes: Mutex::new(removed_prefixes),
            prefix_filter: Mutex::new((0, None)),
            imported_opening: imported_retained,
            _lock: Some(lock.clone()),
            family: family.clone(),
            _close_complete: Arc::new(()),
            private_memory: None,
            shared_bytes: 0,
            overlay: None,
            dataset_id: ArcSwap::from_pointee(dataset_id),
            role: Arc::new(parking_lot::RwLock::new(initial_role)),
            lineage: parking_lot::RwLock::new(commit::read_dataset_lineage(root)?),
            replication: Mutex::new(replication::ReplicationRuntime {
                file: rep_file,
                hold_ttls: BTreeMap::new(),
                mem_commit_bnodes: BTreeMap::new(),
                history_epoch: 0,
                same_head_in_progress: false,
                history_poisoned: false,
                refused_role_on_disk: false,
            }),
            replica_holds: Arc::new(ArcSwap::from_pointee(Vec::new())),
            forked_mem: None,
            catalog: Arc::new(Mutex::new(catalog)),
            annotations: Arc::new(Mutex::new(annotations)),
            clock: Arc::new(Mutex::new(None)),
            text: Default::default(),
            #[cfg(feature = "text")]
            text_recovery: Default::default(),
            #[cfg(feature = "text")]
            text_lifecycle: Default::default(),
            geo: Default::default(),
            vector: Default::default(),
            embed: Arc::new(crate::vector::embed::Embedder::of_dataset(
                family.embedding.clone(),
            )),
            deltas: Default::default(),
            history: history_arc,
            mem_history: None,
            history_origin,
            changelog,
            replay_fences: Default::default(),
            guard: parking_lot::RwLock::new(None),
            guard_observer: parking_lot::RwLock::new(None),
            guard_required: AtomicBool::new(guard_required_by(root)),
            guard_missing_reason: parking_lot::RwLock::new(None),
            merge_gate: parking_lot::RwLock::new(None),
            reasoning_writer_ns: AtomicU64::new(0),
            proof_publication: AtomicU64::new(0),
            reasoning_sample: Mutex::new(None),
            writers_waiting: Default::default(),
            writer_callbacks: Default::default(),
            replay_settlement_due: Default::default(),
            wal_end: AtomicU64::new(wal_len),
            terminology_check: Default::default(),
            commit_views: Default::default(),
            commits: tokio::sync::watch::Sender::new(head.seq),
            quota,
            branching,
            compaction: compaction::Track::new(
                base.seq,
                replayed.first().map(|c| c.timestamp_ms),
                Some(head.timestamp_ms),
            ),
            describe: parking_lot::RwLock::new(describe::read_settings(root)?),
            aggregate_errors: parking_lot::RwLock::new(aggregates::read_setting(root)?),
            query_config_revision: AtomicU64::new(0),
            definitions: Default::default(),
            #[cfg(any(test, feature = "failpoints"))]
            failpoints: Default::default(),
            #[cfg(any(test, feature = "failpoints"))]
            control_refusal: Default::default(),
            #[cfg(any(test, feature = "failpoints"))]
            merge_history_reads: AtomicUsize::new(0),
            control: arc_swap::ArcSwapOption::new(control_state),
            opts,
        };
        *store.compaction.settings.lock() = compaction::read_settings(root)?;
        if let Some(hist) = &store.history {
            let mut h = hist.lock();
            h.replay_fences = Some(store.replay_fences.view());
            h.replica_holds = Some(store.replica_holds.clone());
        }
        if let Some(log) = &store.changelog {
            log.bind_replay_floor(store.replay_fences.floor_atomic());
        }
        store.apply_service_cache_settings(&service_cache::read_settings(root)?)?;
        // the merges this store made, and the holds branches place on it, before anything
        // is collected
        if let Some(set) = store.branching.set() {
            let recs = store.branching.merges.lock().recs.clone();
            set.note_merges(store.dataset_id(), &recs, true);
            store.install_branch_holds(&set);
            if store.branching.ident.is_none() {
                set.set_main(&store);
            }
        }
        store.recover_text_pins();
        if store.branching.ident.is_none() {
            store.refresh_follower_holds(store.opts.replication_hold_ttl_ms);
        }
        if collect_on_open {
            // Only the exclusive writer opening this store can discard an
            // interrupted rebase. Read-only historical opens share its root.
            for entry in std::fs::read_dir(root)? {
                let entry = entry?;
                if entry.file_name().to_string_lossy().starts_with(".rebase-")
                    && entry.file_type()?.is_dir()
                {
                    std::fs::remove_dir_all(entry.path())?;
                }
            }
            store.collect_history(gen_no, head.seq);
        }
        if store.branching.ident.is_none()
            && let Err(e) = source_manifests::sweep(&store, root, head.seq)
        {
            tracing::warn!(target: "sparkles::store", error = %e, "cannot sweep source manifests");
        }
        store.release_link_if_rebuilt();
        if let Err(e) = store.recover_change_log() {
            // history queries report the commits it could not record
            tracing::warn!(target: "sparkles::store", error = %e, "could not recover the change log");
        }
        if let Err(error) = store.open_text(&wal_text) {
            store.index_open_failed(AuxiliaryIndex::Text, error);
        }
        // Open vector settings before geo can start publishing snapshots.
        store.open_vectors();
        store.open_geo();
        if head.seq == 0 {
            store.digest_root(&head);
        }
        // All startup snapshot writers finish before text's background publisher
        // is admitted; open_geo must not overwrite a newly recovered text view.
        #[cfg(feature = "text")]
        if let Some(job) = store.text_recovery.load_full() {
            store.enqueue_text_recovery(&job);
        }
        Ok(store)
    }

    /// The dataset id (a UUID created with the database, or minted on promotion).
    pub fn dataset_id(&self) -> uuid::Uuid {
        **self.dataset_id.load()
    }

    // ---------------------------------------------------------------- history ------

    fn now_ms(&self) -> i64 {
        match &*self.clock.lock() {
            Some(c) => c(),
            None => commit::now_ms(),
        }
    }

    /// Remove the generations history no longer needs (at open).
    fn collect_history(&self, current: u32, head: u64) {
        if let Some(h) = &self.history {
            self.collect_locked(&mut h.lock(), current, head);
        }
    }

    /// Collect unneeded generations; call with the writer lock held (or at open).
    /// Lock order: writer, then history, then catalog.
    fn collect_locked(&self, h: &mut crate::history::HistoryState, current: u32, head: u64) {
        for dir in self.retire_locked(h, current, head) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Like [`collect_locked`](Self::collect_locked), but the unneeded generations are
    /// only renamed: the caller deletes the returned directories, after it released the
    /// writer lock.
    fn retire_locked(
        &self,
        h: &mut crate::history::HistoryState,
        current: u32,
        head: u64,
    ) -> Vec<PathBuf> {
        let Some(root) = &self.root else {
            return Vec::new();
        };
        self.refresh_branch_holds(h);
        collect_generations(
            root,
            self.now_ms(),
            &self.catalog.lock(),
            h,
            current,
            head,
            self.opts.history_max_generations,
        )
    }

    /// Bring the holds branches place on this store up to date in `h` (the dataset's
    /// branch table is the truth; the history state keeps a copy for collectors that
    /// run without the store).
    fn refresh_branch_holds(&self, h: &mut crate::history::HistoryState) {
        if let Some(set) = self.branching.set() {
            let (gens, pins) = set.holds_on(self.dataset_id());
            h.branch_gens = gens;
            h.branch_pins = pins;
        }
    }

    /// What a backup lease guard needs to collect history after it drops the lease.
    pub(crate) fn collector(&self) -> Option<Collector> {
        Some(Collector {
            root: self.root.clone()?,
            max_gens: self.opts.history_max_generations,
            current: Arc::downgrade(&self.current),
            writer: Arc::downgrade(&self.writer),
            catalog: Arc::downgrade(&self.catalog),
            clock: Arc::downgrade(&self.clock),
            history: Arc::downgrade(self.history.as_ref()?),
            cleanup: self.writer_cleanup_context(),
        })
    }

    fn history_gone(
        &self,
        h: &crate::history::HistoryState,
        seq: u64,
        head: u64,
        snapshot: Option<String>,
        metadata: Option<CommitInfo>,
    ) -> Error {
        crate::history::uncontrolled(self.history_gone_with(
            h,
            seq,
            head,
            snapshot,
            metadata,
            &crate::budgeted::Unlimited,
        ))
    }

    /// [`history_gone`](Self::history_gone) under `limit`. An accounting control charges
    /// the ranges and the message.
    pub(super) fn history_gone_with<C: crate::budgeted::Control>(
        &self,
        h: &crate::history::HistoryState,
        seq: u64,
        head: u64,
        snapshot: Option<String>,
        metadata: Option<CommitInfo>,
        limit: &C,
    ) -> Result<Error> {
        let current = commit::generation_number(&self.snapshot().generation.name);
        let reconstructable = h.reconstructable_with(current, head, limit)?;
        let oldest = reconstructable.first().map_or(String::new(), |r| {
            format!("; the oldest reconstructable commit is {}", r.0)
        });
        if C::ACCOUNTS {
            limit.check(512)?;
        }
        Ok(Error::HistoryGone(Box::new(crate::history::HistoryGone {
            message: format!("commit {seq} is no longer reconstructable{oldest}"),
            seq: Some(seq),
            at: None,
            head,
            snapshot,
            reconstructable,
            metadata,
        })))
    }

    /// Resolve a selector to a commit (metadata only): `NotFound` for a commit beyond the
    /// head, an unknown snapshot or a time before history; `HistoryGone` for a commit
    /// whose metadata is gone.
    pub fn resolve(&self, at: &crate::history::At) -> Result<crate::history::Resolved> {
        let head = self.head_commit();
        self.resolve_with(at, head)
    }

    /// [`resolve`](Self::resolve), waiting for a writer and for the history's locks only
    /// until `o` is cancelled or past its deadline, as
    /// [`head_commit_until`](Self::head_commit_until) does.
    pub fn resolve_until(
        &self,
        at: &crate::history::At,
        o: &crate::guard::WriteOptions,
    ) -> Result<crate::history::Resolved> {
        let head = self.head_commit_until(o)?;
        self.resolve_in(at, head, o)
    }

    fn resolve_with(
        &self,
        at: &crate::history::At,
        head: CommitInfo,
    ) -> Result<crate::history::Resolved> {
        self.resolve_in(at, head, &crate::budgeted::Unlimited)
    }

    /// [`resolve`](Self::resolve) against `head`, under `limit`. An accounting control
    /// takes each lock under its control and charges the metadata of an error.
    pub(super) fn resolve_in<C: crate::budgeted::Control>(
        &self,
        at: &crate::history::At,
        head: CommitInfo,
        limit: &C,
    ) -> Result<crate::history::Resolved> {
        self.resolve_in_seq(at, head.seq, limit)
    }

    /// [`resolve`](Self::resolve) against a captured committed head sequence `head_seq`,
    /// under `limit`.
    pub(super) fn resolve_in_seq<C: crate::budgeted::Control>(
        &self,
        at: &crate::history::At,
        head_seq: u64,
        limit: &C,
    ) -> Result<crate::history::Resolved> {
        use crate::history::At;
        let seq = match at {
            At::Head => head_seq,
            At::Commit(n) => *n,
            At::Time(ms) => {
                let cat = limit.lock(&self.catalog)?;
                match cat.at_time_up_to(*ms, head_seq) {
                    Some(c) => c.seq,
                    None if self.branching.ident.is_some() => {
                        drop(cat);
                        return Err(self.inherited_with(at, 0, limit)?);
                    }
                    None => {
                        let first = cat.first().map_or(String::new(), |c| {
                            format!(" (history starts at {})", c.timestamp())
                        });
                        return Err(Error::NotFound(format!(
                            "no commit at or before {}{first}",
                            commit::rfc3339_ms(*ms)
                        )));
                    }
                }
            }
            At::Snapshot(name) => {
                let found = match &self.history {
                    Some(history) => limit.lock(history)?.pins.get(name).map(|p| p.seq),
                    None => None,
                };
                let found = match (found, &self.mem_history) {
                    (None, Some(history)) => limit.lock(history)?.pins.get(name).map(|p| p.0.seq),
                    (found, _) => found,
                };
                found.ok_or_else(|| Error::NotFound(format!("no snapshot '{name}'")))?
            }
        };
        if seq > head_seq {
            return Err(Error::NotFound(format!(
                "no commit {seq} (head is {head_seq})"
            )));
        }
        // a branch shares the commits before its starting commit with its upstream
        if let Some(i) = &self.branching.ident {
            let before = match at {
                At::Time(ms) => limit
                    .lock(&self.catalog)?
                    .get(i.from.seq)
                    .is_some_and(|c| c.timestamp_ms > *ms),
                _ => seq < i.from.seq,
            };
            if before {
                return Err(self.inherited_with(at, seq, limit)?);
            }
        }
        // History operations also acquire memory history before the catalog. Release
        // the catalog guard before following a missing record into memory history.
        let meta = limit.lock(&self.catalog)?.get(seq);
        let meta = match (meta, &self.mem_history) {
            (None, Some(history)) => limit.lock(history)?.kept_commit(seq),
            (meta, _) => meta,
        };
        let Some(commit) = meta else {
            if self.starts_at(seq) {
                return Err(self.inherited_with(at, seq, limit)?);
            }
            let snapshot = match at {
                At::Snapshot(n) => Some(n.clone()),
                _ => None,
            };
            return Err(match &self.history {
                Some(h) => {
                    self.history_gone_with(&*limit.lock(h)?, seq, head_seq, snapshot, None, limit)?
                }
                None => self.mem_gone_with(seq, head_seq, snapshot, None, limit)?,
            });
        };
        limit.check(0)?;
        Ok(crate::history::Resolved {
            at: at.clone(),
            commit,
            head: head_seq,
            historical: seq != self.snapshot().commit,
        })
    }

    /// Whether this is a branch store that started at commit `seq`. Its state there is
    /// its upstream's, which serves a read of it once this store no longer keeps it, as
    /// when a source hold keeps only the upstream's copy.
    pub(super) fn starts_at(&self, seq: u64) -> bool {
        self.branching
            .ident
            .as_ref()
            .is_some_and(|i| i.from.seq == seq)
    }

    /// The error for a commit a branch store shares with its upstream: reads of it are
    /// served by the upstream (see [`Store::branch_snapshot_at`]).
    fn inherited(&self, at: &crate::history::At, seq: u64) -> Error {
        self.inherited_named(at, seq, &self.branch_name())
    }

    /// [`inherited`](Self::inherited) under `limit`. An accounting control reads the
    /// branch name under its lock control and checks the name's length.
    pub(super) fn inherited_with<C: crate::budgeted::Control>(
        &self,
        at: &crate::history::At,
        seq: u64,
        limit: &C,
    ) -> Result<Error> {
        if !C::ACCOUNTS {
            return Ok(self.inherited(at, seq));
        }
        let name = limit.read_lock(&self.branching.name)?;
        limit.check(name.len() as u64)?;
        Ok(self.inherited_named(at, seq, &name))
    }

    fn inherited_named(&self, at: &crate::history::At, seq: u64, name: &str) -> Error {
        let i = self.branching.ident.as_ref().expect("a branch store");
        let mut e = crate::branch::BranchError {
            kind: crate::branch::BranchErrorKind::NotFound,
            code: "inherited-commit",
            message: format!(
                "{at} on branch {} is a commit of the history it shares with its upstream; read it there",
                name
            ),
            conflicts: None,
            candidates: Vec::new(),
            inherited: None,
        };
        let seq = match at {
            crate::history::At::Time(ms) => {
                // the upstream resolves the time
                e.inherited = Some(crate::branch::CommitRef {
                    branch_id: i.from.branch_id,
                    seq: i.from.seq,
                });
                let _ = ms;
                return Error::Branch(Box::new(e));
            }
            _ => seq,
        };
        e.inherited = Some(crate::branch::CommitRef {
            branch_id: i.from.branch_id,
            seq,
        });
        Error::Branch(Box::new(e))
    }

    /// Whether configuration history is activated on this store's family.
    pub fn configuration_history_activated(&self) -> bool {
        self.configuration_activated()
    }

    /// Whether support-aware projection visibility may apply on live or historical states
    /// of this store (live active policies, unavailable managed state, or activated
    /// configuration history that may have historical review policies).
    pub(crate) fn has_potential_evidence_visibility(&self) -> bool {
        if self.configuration_activated() {
            return true;
        }
        let Some(state) = self.family.managed.load_full() else {
            return false;
        };
        match state.as_ref() {
            crate::managed::ManagedState::Unavailable { .. } => true,
            crate::managed::ManagedState::Installed(installed) => {
                !installed.evidence_visibility().is_none()
            }
        }
    }

    pub(crate) fn family_managed(&self) -> Arc<family::ManagedSlot> {
        self.family.managed.clone()
    }

    /// Whether support-aware projection visibility restricts a caller with `access` on
    /// live or historical states of this store.
    pub(crate) fn has_evidence_visibility_for_access(
        &self,
        access: &crate::access::GraphAccess,
    ) -> bool {
        if access.reads_everything() {
            return false;
        }
        let Some(state) = self.family.managed.load_full() else {
            return false;
        };
        match state.as_ref() {
            crate::managed::ManagedState::Unavailable { .. } => true,
            crate::managed::ManagedState::Installed(installed) => {
                if installed.may_have_evidence_history() {
                    return true;
                }
                match installed.evidence_visibility() {
                    crate::access::triples::evidence::EvidenceConfig::Unavailable(_) => true,
                    crate::access::triples::evidence::EvidenceConfig::Active(cfg) => {
                        cfg.settings.policies.values().any(|p| {
                            oxrdf::NamedNode::new(&p.output).map_or(true, |n| {
                                access.read.may_allow(Some(&oxrdf::Term::NamedNode(n)))
                            })
                        })
                    }
                    crate::access::triples::evidence::EvidenceConfig::None => false,
                }
            }
        }
    }

    /// The state at `at`: the live snapshot when it names the current state, otherwise
    /// the retained generation's base index with its WAL replayed through the commit
    /// (cached, within `history_cache_bytes`). A commit that no retained generation holds
    /// is reconstructed from the next retained state when the change log records every
    /// commit between them (see [`reconstructable_from_log`](Self::reconstructable_from_log)).
    pub fn snapshot_at(
        &self,
        at: &crate::history::At,
        o: &crate::history::HistoryOptions,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        self.snapshot_at_from(at, o, o)
    }

    /// [`snapshot_at`](Self::snapshot_at) from the retained generations alone, without
    /// the change log.
    pub(super) fn snapshot_at_retained(
        &self,
        at: &crate::history::At,
        o: &crate::history::HistoryOptions,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        let control = crate::history::LogStates {
            inner: o,
            from_log: false,
        };
        self.snapshot_at_from(at, o, &control)
    }

    fn snapshot_at_from(
        &self,
        at: &crate::history::At,
        o: &crate::history::HistoryOptions,
        control: &dyn crate::history::ReadControl,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        let (snap, resolved, _) = self.snapshot_at_inner(at, control, None)?;
        let snap = if !matches!(at, crate::history::At::Head) && self.configuration_activated() {
            use crate::history::ReadControl;
            let prep = o.temporary(crate::evidence::resolve::MEMORY_BYTES)?;
            let (pinned, _held) =
                self.pin_historical_evidence(self, at, resolved.commit.seq, snap, &prep)?;
            pinned
        } else {
            snap
        };
        Ok((snap, resolved))
    }

    /// Resolve the same local revision as snapshot_at under a request's full
    /// controls. Reserve the available allowance before cold decoding and keep
    /// the retained charge with every clone of the selected snapshot.
    pub fn snapshot_at_controlled(
        &self,
        at: &crate::history::At,
        preparation: &crate::access::Preparation,
    ) -> Result<Arc<Snapshot>> {
        self.resolve_controlled(None, at, preparation)
            .map(|(snapshot, _)| snapshot)
    }

    /// The state at `at` for a read under `opts`. The replay and the read share one
    /// timeout and one memory budget. What the snapshot keeps stays charged until its last
    /// clone is dropped, and `opts` is left with the time and the memory that remain.
    /// `main` is the family's owning store when this store is a branch, where a commit
    /// that the branch shares with its upstream is read.
    pub fn snapshot_for_read(
        &self,
        main: Option<&Store>,
        at: &crate::history::At,
        opts: &mut crate::sparql::QueryOptions,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        let started = std::time::Instant::now();
        let preparation = crate::access::Preparation::for_request(opts)?;
        let read = self.resolve_controlled(main, at, &preparation)?;
        opts.max_memory_bytes = opts
            .max_memory_bytes
            .map(|most| most.saturating_sub(preparation.used()));
        opts.timeout = opts
            .timeout
            .map(|timeout| timeout.saturating_sub(started.elapsed()));
        Ok(read)
    }

    /// Like [`Self::snapshot_at_controlled`], also returning what `at` resolved to. `main`
    /// is the family's owning store when this store is a branch, as for
    /// [`Self::snapshot_for_read`].
    pub fn resolve_controlled(
        &self,
        main: Option<&Store>,
        at: &crate::history::At,
        preparation: &crate::access::Preparation,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        preparation.check()?;
        let (allowance, mut held) = preparation.reserve_available()?;
        let control = crate::history::LogStates {
            inner: preparation,
            from_log: true,
        };
        let own = self.snapshot_at_inner(at, &control, Some(allowance));
        let (mut snap, resolved, charge, owner) = match (own, main) {
            (Err(e), Some(main)) if crate::branch::inherited_commit(&e).is_some() => {
                let (snap, resolved, _, charge) =
                    main.snapshot_at_prepared(self, at, &control, allowance)?;
                (snap, resolved, charge, main)
            }
            (own, _) => {
                let (snap, resolved, charge) = own?;
                (snap, resolved, charge, self)
            }
        };
        held.release_to(charge.total());
        if !matches!(at, crate::history::At::Head) && self.configuration_activated() {
            let (pinned, pin) =
                owner.pin_historical_evidence(self, at, resolved.commit.seq, snap, preparation)?;
            held.merge(pin);
            snap = pinned;
        }
        preparation.check()?;
        let snapshot = Arc::make_mut(&mut snap);
        Arc::make_mut(snapshot.overlay_holds.get_or_insert_with(Default::default))
            .push(Arc::new(held));
        Ok((snap, resolved))
    }

    /// Maximum memory capacity available for historical replay/cache entries on this store.
    pub fn history_cache_capacity(&self) -> u64 {
        self.opts
            .shared
            .as_ref()
            .map_or(self.opts.history_cache_bytes, |scope| {
                scope.caches.history().capacity()
            })
    }

    /// Resolve exactly the requested retained state within a per-read memory cap.
    /// Live snapshots and persistent history-cache hits pay the 4 KiB handle charge (plus
    /// any non-live sealed generation metadata), while in-memory historical snapshots and
    /// freshly materialized private replays pay by delta size.
    pub fn snapshot_at_limited(
        &self,
        at: &crate::history::At,
        o: &crate::history::HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved)> {
        let (snap, resolved, charge) = self.snapshot_at_inner(at, o, Some(max_memory_bytes))?;
        let snap = if !matches!(at, crate::history::At::Head) && self.configuration_activated() {
            use crate::history::ReadControl;
            let remaining = max_memory_bytes.saturating_sub(charge.total());
            let prep = o.temporary(remaining)?;
            let (pinned, _held) =
                self.pin_historical_evidence(self, at, resolved.commit.seq, snap, &prep)?;
            pinned
        } else {
            snap
        };
        Ok((snap, resolved))
    }

    /// Like [`Self::snapshot_at_limited`], also returning the snapshot's retained byte
    /// charge (delta/handle plus any non-live sealed generation bytes) so callers can keep
    /// it accounted while the snapshot remains live.
    pub fn snapshot_at_limited_bytes(
        &self,
        at: &crate::history::At,
        o: &crate::history::HistoryOptions,
        max_memory_bytes: u64,
    ) -> Result<(Arc<Snapshot>, crate::history::Resolved, u64)> {
        let (snap, resolved, charge) = self.snapshot_at_inner(at, o, Some(max_memory_bytes))?;
        Ok((snap, resolved, charge.total()))
    }

    fn snapshot_at_inner(
        &self,
        at: &crate::history::At,
        o: &dyn crate::history::ReadControl,
        memory: Option<u64>,
    ) -> Result<(
        Arc<Snapshot>,
        crate::history::Resolved,
        history_limited::SnapshotCharge,
    )> {
        self.snapshot_at_inner_mode(at, o, memory, false)
    }

    pub(super) fn snapshot_at_inner_mode(
        &self,
        at: &crate::history::At,
        o: &dyn crate::history::ReadControl,
        memory: Option<u64>,
        committed_only: bool,
    ) -> Result<(
        Arc<Snapshot>,
        crate::history::Resolved,
        history_limited::SnapshotCharge,
    )> {
        let capacity = self
            .opts
            .shared
            .as_ref()
            .map_or(self.opts.history_cache_bytes, |scope| {
                scope.caches.history().capacity()
            });
        match memory {
            Some(memory) => self.snapshot_at_with_mode(
                at,
                crate::history::ReadLimit {
                    options: o,
                    memory: Some(memory.min(capacity)),
                    held: crate::history::READ_METADATA_BYTES,
                },
                committed_only,
            ),
            None => self.snapshot_at_with_mode(
                at,
                HistoryCeiling {
                    limit: crate::history::ReadLimit {
                        options: o,
                        memory: None,
                        held: 0,
                    },
                    ceiling: u64::MAX,
                },
                committed_only,
            ),
        }
    }

    /// A historical read under `limit`. An accounting control, a read with a memory cap,
    /// takes the bounded form of each step. A stride control checks cancellation and the
    /// deadline as it goes and refuses a state larger than the history cache.
    fn snapshot_at_with_mode<C: HistoryRead>(
        &self,
        at: &crate::history::At,
        limit: C,
        committed_only: bool,
    ) -> Result<(
        Arc<Snapshot>,
        crate::history::Resolved,
        history_limited::SnapshotCharge,
    )> {
        limit.check(0)?;
        let (r, live) = if committed_only {
            let live = self.snapshot();
            let r = self.resolve_committed_limited(at, live.commit, &limit.read_limit())?;
            (r, live)
        } else {
            let r = self.resolve_under(at, &limit)?;
            (r, self.snapshot())
        };
        self.snapshot_at_resolved(at, limit, r, live)
    }

    /// Materialize a resolved commit against a published snapshot's generation.
    fn snapshot_at_resolved<C: HistoryRead>(
        &self,
        at: &crate::history::At,
        limit: C,
        r: crate::history::Resolved,
        live: Arc<Snapshot>,
    ) -> Result<(
        Arc<Snapshot>,
        crate::history::Resolved,
        history_limited::SnapshotCharge,
    )> {
        let (snapshot, resolved, charge) = self.materialize_snapshot(at, limit, r, &live)?;
        #[cfg(feature = "text")]
        let snapshot = if let Some(pinned) = self.attach_text_pin(at, &snapshot, limit)? {
            pinned
        } else if snapshot.historical
            && Arc::ptr_eq(&snapshot.generation, &live.generation)
            && let Some(view) = &live.text
        {
            let mut adjusted = (*snapshot).clone();
            adjusted.text = Some(Arc::new(
                view.with_historical_changes(adjusted.commit, live.clone()),
            ));
            Arc::new(adjusted)
        } else {
            snapshot
        };
        Ok((snapshot, resolved, charge))
    }

    fn materialize_snapshot<C: HistoryRead>(
        &self,
        at: &crate::history::At,
        limit: C,
        r: crate::history::Resolved,
        live: &Arc<Snapshot>,
    ) -> Result<(
        Arc<Snapshot>,
        crate::history::Resolved,
        history_limited::SnapshotCharge,
    )> {
        if r.commit.seq == live.commit {
            limit.check(history_limited::SHARED_SNAPSHOT_BYTES)?;
            return Ok((
                live.clone(),
                crate::history::Resolved {
                    historical: false,
                    ..r
                },
                history_limited::SnapshotCharge::shared(),
            ));
        }
        let seq = r.commit.seq;
        if let Some(mem) = &self.mem_history {
            let mut m = limit.read_limit().lock(mem)?;
            return match m.get_with(seq, &limit)? {
                Some(snap) => {
                    // Pins and the retention window can release this delta while a
                    // prepared view still holds it. No shared history budget backs it.
                    let delta_bytes = if C::ACCOUNTS {
                        history_limited::preparation_delta_bytes(&snap.delta)
                            .max(history_limited::SHARED_SNAPSHOT_BYTES)
                    } else {
                        history_limited::SHARED_SNAPSHOT_BYTES
                    };
                    let read_limit = limit.read_limit().holding(delta_bytes)?;
                    let generation_bytes =
                        if C::ACCOUNTS && !Arc::ptr_eq(&snap.generation, &live.generation) {
                            snap.generation.retained_bytes_with(&read_limit)?
                        } else {
                            0
                        };
                    read_limit.check(generation_bytes)?;
                    m.hits += 1;
                    Ok((
                        snap,
                        r,
                        history_limited::SnapshotCharge {
                            delta_bytes,
                            generation_bytes,
                        },
                    ))
                }
                None => {
                    drop(m);
                    let name = match at {
                        crate::history::At::Snapshot(n) => Some(n.clone()),
                        _ => None,
                    };
                    if self.starts_at(seq) {
                        return Err(self.inherited_with(at, seq, &limit)?);
                    }
                    match self.state_from_log(seq, &r, limit, live)? {
                        reconstruct::LogState::Read(snap, charge) => Ok((snap, r, charge)),
                        reconstruct::LogState::Gone(why) => Err(why.explain(self.mem_gone_with(
                            seq,
                            r.head,
                            name,
                            Some(r.commit),
                            &limit,
                        )?)),
                    }
                }
            };
        }
        let (Some(_), Some(hist)) = (&self.root, &self.history) else {
            return Err(Error::HistoryUnsupported(
                "point-in-time reads need a persistent dataset".into(),
            ));
        };
        let current = commit::generation_number(&live.generation.name);
        let snapshot_name = match at {
            crate::history::At::Snapshot(n) => Some(n.clone()),
            _ => None,
        };
        // The history lock is held only to look a state up, to register a reconstruction
        // and to publish it. The log replay itself runs outside it, so readers of other
        // states, writers and collectors do not wait for it. Concurrent readers of the
        // same state wait on its flight and share the one reconstruction.
        let mut h = limit.read_limit().lock(hist)?;
        let limit = limit.narrowed(h.budget.capacity());
        let mut shared: Option<Arc<Snapshot>> = None;
        // A prefix reader may legitimately stop before its bound. An exact
        // snapshot cannot replay a cursor-readable but unproven transaction.
        let require_commit = |owner: u32, through: u64| {
            if through < seq {
                return Err(Error::Corrupt(format!(
                    "retained generation {owner} proves through commit {through}, requested {seq}"
                )));
            }
            Ok(())
        };
        let owner = loop {
            let Some(owner) = h.owner_with(seq, current, r.head, &limit)? else {
                if self.starts_at(seq) {
                    drop(h);
                    return Err(self.inherited_with(at, seq, &limit)?);
                }
                // The change log is read, and another state built, outside the lock.
                drop(h);
                let why = match self.state_from_log(seq, &r, limit, live)? {
                    reconstruct::LogState::Read(snap, charge) => return Ok((snap, r, charge)),
                    reconstruct::LogState::Gone(why) => why,
                };
                let h = limit.read_limit().lock(hist)?;
                return Err(why.explain(self.history_gone_with(
                    &h,
                    seq,
                    r.head,
                    snapshot_name,
                    Some(r.commit),
                    &limit,
                )?));
            };
            let mut cached = None;
            for (index, entry) in h.cache.iter().enumerate() {
                limit.check(0)?;
                if entry.generation == owner && entry.seq == seq {
                    cached = Some(index);
                    break;
                }
            }
            // A cached state or completed flight may predate sealing or a
            // loss of evidence. Recheck under history exclusion, with the
            // snapshot's own charge held alongside the proof buffers.
            let verify_reuse = |h: &crate::history::HistoryState, bytes: u64| {
                let read = limit.read_limit().holding(bytes)?;
                let through = branching::readonly::authenticate_retained_generation(
                    self,
                    &h.gens[&owner],
                    &read,
                    seq,
                )?;
                require_commit(owner, through)
            };
            if let Some(i) = cached {
                let generation_bytes =
                    if C::ACCOUNTS && !Arc::ptr_eq(&h.cache[i].snap.generation, &live.generation) {
                        h.cache[i].snap.generation.retained_bytes_with(&limit)?
                    } else {
                        0
                    };
                limit.check(generation_bytes)?;
                let bytes = generation_bytes.saturating_add(history_limited::SHARED_SNAPSHOT_BYTES);
                limit.check(bytes)?;
                // A completed flight may have populated this cache entry.
                drop(shared.take());
                if owner != current && limit.read_limit().options.require_retained_prefix() {
                    verify_reuse(&h, bytes)?;
                }
                let mut e = h.cache.remove(i);
                e.snap.refresh_historical_indexes(live);
                let snap = e.snap.clone();
                h.cache.insert(0, e);
                h.hits += 1;
                return Ok((
                    snap,
                    r,
                    history_limited::SnapshotCharge {
                        delta_bytes: history_limited::SHARED_SNAPSHOT_BYTES,
                        generation_bytes,
                    },
                ));
            }
            // A wait releases history exclusion. Never validate a different
            // owner's completion with the proof for the newly selected one.
            if let Some(mut snap) = shared.take().filter(|snap| {
                snap.commit == seq && commit::generation_number(&snap.generation.name) == owner
            }) {
                // Another reader built the state, and the cache did not keep it. This
                // reader holds the shared state as its own and is charged for all of it.
                let recheck =
                    owner != current && limit.read_limit().options.require_retained_prefix();
                if !recheck {
                    h.hits += 1;
                }
                let history = recheck.then_some(h);
                let delta_bytes = if C::ACCOUNTS {
                    history_limited::preparation_delta_bytes(&snap.delta)
                        .max(history_limited::SHARED_SNAPSHOT_BYTES)
                } else {
                    history_limited::SHARED_SNAPSHOT_BYTES
                };
                let read_limit = limit.read_limit().holding(delta_bytes)?;
                let generation_bytes =
                    if C::ACCOUNTS && !Arc::ptr_eq(&snap.generation, &live.generation) {
                        snap.generation.retained_bytes_with(&read_limit)?
                    } else {
                        0
                    };
                read_limit.check(generation_bytes)?;
                if let Some(mut history) = history {
                    verify_reuse(&history, delta_bytes.saturating_add(generation_bytes))?;
                    history.hits += 1;
                }
                snap.refresh_historical_indexes(live);
                return Ok((
                    snap,
                    r,
                    history_limited::SnapshotCharge {
                        delta_bytes,
                        generation_bytes,
                    },
                ));
            }
            // The flight table's lock is taken under the reader's controls too, so a
            // `no_wait` reader never parks on it. A flight that a `no_wait` leader settled
            // without the table's lock is retired here.
            let in_flight = {
                let mut f = limit.read_limit().lock(&*h.flights)?;
                match f.inflight.get(&(owner, seq)).cloned() {
                    Some(flight) => match flight.settled() {
                        None => Some(flight),
                        Some(outcome) => {
                            f.retire((owner, seq), &flight);
                            if let crate::history::FlightOutcome::Built(snap) = outcome {
                                shared = Some(snap);
                                continue;
                            }
                            None
                        }
                    },
                    None => None,
                }
            };
            let Some(flight) = in_flight else {
                break owner;
            };
            if limit.read_limit().options.no_wait() {
                return Err(Error::invalid(
                    "controlled view preparation would wait (no_wait)",
                ));
            }
            drop(h);
            match flight.wait(|| limit.check(0))? {
                crate::history::FlightOutcome::Built(snap) => shared = Some(snap),
                // the reader that led it failed: try again, perhaps as the leader
                crate::history::FlightOutcome::Failed | crate::history::FlightOutcome::Pending => {}
            }
            h = limit.read_limit().lock(hist)?;
        };
        h.misses += 1;
        // Snapshot/entry/path metadata remains live beside replay's owned buffers.
        let limit = limit.holding(16 << 10)?;
        let entry = h.gens[&owner].clone();
        let (generation, through) =
            self.history_generation_with_proven(&mut h, owner, current, live, &entry, seq, &limit)?;
        require_commit(owner, through)?;
        let (limit, generation_bytes) =
            if C::ACCOUNTS && !Arc::ptr_eq(&generation, &live.generation) {
                let retained = generation.retained_bytes_with(&limit)?;
                (limit.holding(retained)?, retained)
            } else {
                (limit, 0)
            };
        let mut lead = LeadFlight::register(&h, owner, seq, &limit.read_limit())?;
        drop(h);
        self.failpoint("history-replay");
        let t0 = std::time::Instant::now();
        let (delta, end) = self.materialize(hist, owner, &entry, &generation, live, seq, &limit)?;
        let delta_charge = if C::ACCOUNTS {
            let bytes = history_limited::preparation_delta_bytes(&delta)
                .max(history_limited::SHARED_SNAPSHOT_BYTES);
            limit.check(bytes)?;
            bytes
        } else {
            limit.check(0)?;
            0
        };
        let took = t0.elapsed().as_nanos() as u64;
        let bytes = delta_bytes(&delta);
        let dvocab_len = generation.dvocab.len_with(&limit)?;
        #[cfg(test)]
        self.failpoint("history-after-vocabulary-length");
        let snap =
            SnapshotBuilder::of_generation_with_len(self.shared(), generation, seq, dvocab_len)
                .delta(delta)
                .index_failures(live.index_failures.clone())
                .geo(live.historical_geo())
                .historical(true)
                .build();
        let charge = history_limited::SnapshotCharge {
            delta_bytes: delta_charge,
            generation_bytes,
        };
        // Publishing takes the lock under the reader's controls, so a `no_wait` reader
        // does not park behind a collection and a deadline still ends the wait. A reader
        // that cannot take it hands the state to its waiters without caching it, through
        // the flight table's own lock, and fails as its controls say.
        let mut h = match limit.read_limit().lock(hist) {
            Ok(h) => h,
            Err(e) => {
                lead.settle(crate::history::FlightOutcome::Built(Arc::new(snap)));
                return Err(e);
            }
        };
        h.materializations += 1;
        h.materialize_nanos += took;
        // A generation that left the table while the log was replayed (a replication
        // replacement supersedes it) serves no later read, so its state is not cached.
        let current_entry = h.gens.get(&owner).is_some_and(|g| g.dir == entry.dir);
        if C::ACCOUNTS {
            let snap = if current_entry {
                Self::cache_limited_snapshot(
                    &mut h,
                    snap,
                    owner,
                    seq,
                    bytes,
                    end,
                    &limit.read_limit(),
                )?
            } else {
                Arc::new(snap)
            };
            lead.settle(crate::history::FlightOutcome::Built(snap.clone()));
            return Ok((snap, r, charge));
        }
        let snap = if current_entry {
            Self::cache_snapshot(&mut h, snap, owner, seq, bytes, end, current, r.head)
        } else {
            Arc::new(snap)
        };
        lead.settle(crate::history::FlightOutcome::Built(snap.clone()));
        Ok((snap, r, charge))
    }

    /// Keep `snap`, commit `seq` as generation `owner` serves it, in the history cache
    /// when the shared budget has room for its `bytes` once colder states are evicted.
    #[allow(clippy::too_many_arguments)]
    fn cache_snapshot(
        h: &mut crate::history::HistoryState,
        mut snap: Snapshot,
        owner: u32,
        seq: u64,
        bytes: u64,
        end: wal::WalPoint,
        current: u32,
        head: u64,
    ) -> Arc<Snapshot> {
        // Charge the shared history budget before evicting so states still pinned
        // by active controlled views or derived masks stay accounted through eviction.
        let hold = if bytes > 0 {
            caches::BudgetHold::new(h.budget.clone(), bytes)
        } else {
            None
        };
        let warm: Vec<(u32, u64)> = h
            .pins
            .values()
            .filter(|p| p.warm)
            .filter_map(|p| h.owner(p.seq, current, head).map(|o| (o, p.seq)))
            .collect();
        let new_is_warm = warm.contains(&(owner, seq));
        while h.budget.over() && !h.cache.is_empty() {
            if let Some(i) = (0..h.cache.len())
                .rev()
                .find(|&i| !warm.contains(&(h.cache[i].generation, h.cache[i].seq)))
            {
                h.cache.remove(i);
            } else if new_is_warm {
                h.cache.pop();
            } else {
                break;
            }
        }
        // Other stores' caches, warm pins, or evicted states still pinned by active
        // views can leave the shared budget over capacity; do not cache the new state.
        if h.budget.over() || (bytes > 0 && hold.is_none()) {
            drop(hold);
            return Arc::new(snap);
        }
        snap.history_charge = hold;
        let snap = Arc::new(snap);
        h.cache.insert(
            0,
            crate::history::Cached {
                generation: owner,
                seq,
                snap: snap.clone(),
                bytes,
                end,
            },
        );
        snap
    }

    /// Materialize the warm pins' states that the history cache does not hold (a
    /// persistent store's; an in-memory store keeps its pinned states). Returns how many
    /// were built; a state that cannot be built is logged and skipped.
    pub fn warm_snapshots(&self) -> usize {
        let Some(hist) = &self.history else {
            return 0;
        };
        let warm: Vec<(String, u64)> = hist
            .lock()
            .pins
            .iter()
            .filter(|(_, p)| p.warm)
            .map(|(n, p)| (n.clone(), p.seq))
            .collect();
        let mut built = 0;
        for (name, seq) in warm {
            let before = hist.lock().materializations;
            match self.snapshot_at(&crate::history::At::Commit(seq), &Default::default()) {
                Ok(_) => built += usize::from(hist.lock().materializations > before),
                Err(e) => {
                    tracing::warn!(target: "sparkles::store", "warm snapshot {name} (commit {seq}): {e}")
                }
            }
        }
        built
    }

    /// Generation `owner`, open for reading: the live one if it is current, else from
    /// the open-generations list (at most two sealed generations stay open). Call with
    /// the history lock held, so collection cannot remove it while it is being opened.
    pub(crate) fn history_generation(
        &self,
        h: &mut crate::history::HistoryState,
        owner: u32,
        current: u32,
        live: &Snapshot,
        entry: &crate::history::GenEntry,
        through: u64,
    ) -> Result<Arc<Generation>> {
        self.history_generation_with(
            h,
            owner,
            current,
            live,
            entry,
            through,
            &crate::budgeted::Unlimited,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn history_generation_with<C: crate::budgeted::Control>(
        &self,
        h: &mut crate::history::HistoryState,
        owner: u32,
        current: u32,
        live: &Snapshot,
        entry: &crate::history::GenEntry,
        through: u64,
        limit: &C,
    ) -> Result<Arc<Generation>> {
        Ok(self
            .history_generation_with_proven(h, owner, current, live, entry, through, limit)?
            .0)
    }

    /// Like [`Self::history_generation_with`], also returning the highest commit
    /// sequence actually proven in the retained generation's WAL (`through` for the live
    /// generation; `entry.base.seq` if a sealed generation's WAL is missing or empty).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn history_generation_with_proven<C: crate::budgeted::Control>(
        &self,
        h: &mut crate::history::HistoryState,
        owner: u32,
        current: u32,
        live: &Snapshot,
        entry: &crate::history::GenEntry,
        through: u64,
        limit: &C,
    ) -> Result<(Arc<Generation>, u64)> {
        limit.check(0)?;
        if owner == current {
            return Ok((live.generation.clone(), through));
        }
        let proven_through = branching::readonly::authenticate_retained_generation(
            self,
            entry,
            &limit.read_limit(),
            through,
        )?;
        if let Some(i) = h.open.iter().position(|(n, _)| *n == owner) {
            if C::ACCOUNTS {
                h.open[i].1.retained_bytes_with(limit)?;
            }
            let e = h.open.remove(i);
            let g = e.1.clone();
            h.open.insert(0, e);
            limit.check(0)?;
            return Ok((g, proven_through));
        }
        let (generation, charge) = if C::ACCOUNTS {
            let mut budget = cold::ColdBudget::new(limit.read_limit())?;
            let loaded = match link::read_link_with(&entry.dir, &mut budget)? {
                Some(file) => Generation::open_linked_with(
                    &entry.dir,
                    &entry.name,
                    self.root.as_deref().ok_or_else(|| {
                        Error::HistoryUnsupported("linked history needs a persistent origin".into())
                    })?,
                    file,
                    true,
                    &self.cache,
                    &mut budget,
                )?,
                None => Generation::open_sealed_with(&entry.dir, &entry.name, None, &mut budget)?,
            };
            (Arc::new(loaded.value), loaded.charge)
        } else {
            let g = match (link::read_link(&entry.dir)?, &self.root) {
                (Some(f), Some(root)) => Arc::new(Generation::open_linked(
                    &entry.dir,
                    &entry.name,
                    root,
                    f,
                    true,
                    &self.cache,
                )?),
                _ => Arc::new(Generation::open_sealed(&entry.dir, &entry.name)?),
            };
            (g, 0)
        };
        if C::ACCOUNTS {
            // Caching the backing generation is optional. Do not grow an unrelated
            // shared vector outside this request's remaining preparation allowance.
            if h.open.capacity() < 2 {
                let relocating = (h.open.capacity() + 2) as u64
                    * std::mem::size_of::<(u32, Arc<Generation>)>() as u64;
                let fits = match limit.check(charge.saturating_add(relocating)) {
                    Ok(()) => true,
                    Err(Error::BudgetExceeded(_)) => false,
                    Err(error) => return Err(error),
                };
                if !fits || h.open.try_reserve_exact(2 - h.open.len()).is_err() {
                    limit.check(charge)?;
                    return Ok((generation, proven_through));
                }
            }
            while h.open.len() >= 2 {
                h.open.pop();
            }
            h.open.insert(0, (owner, generation.clone()));
            limit.check(charge)?;
        } else {
            h.open.insert(0, (owner, generation.clone()));
            h.open.truncate(2);
        }
        Ok((generation, proven_through))
    }

    /// The delta of commit `seq` in generation `owner`, and where the commit ends in
    /// its log. The state starts from whichever known state of the generation is
    /// nearest in the log: its base, a cached past state, or (in the current
    /// generation) the live state. Later states are reached by replaying the log
    /// forward, earlier ones by undoing it backward. An accounting control starts only
    /// from a state whose copy fits what it still admits.
    ///
    /// The caller holds the generation against collection (see [`LeadFlight`]) and not
    /// the history lock: the lock is taken only for the moment it takes to choose and
    /// copy a cached starting state, and the log is read and replayed without it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn materialize<C: crate::budgeted::Control>(
        &self,
        hist: &Mutex<crate::history::HistoryState>,
        owner: u32,
        entry: &crate::history::GenEntry,
        generation: &Arc<Generation>,
        live: &Snapshot,
        seq: u64,
        limit: &C,
    ) -> Result<(Delta, wal::WalPoint)> {
        let fits = |delta: &Delta| {
            !C::ACCOUNTS || history_limited::preparation_delta_bytes(delta) <= limit.remaining()
        };
        let path = entry.dir.join("wal.log");
        let target = wal_point_with(generation, entry, seq, limit)?;
        let base = wal::WalPoint {
            seq: entry.base.seq,
            offset: 0,
        };
        // (cost, start, its delta): the base, the live state, cached states
        let base_delta = generation.link.as_ref().map(|l| &l.base_delta);
        let mut best: (u64, wal::WalPoint, Option<&Delta>) = (
            if base_delta.is_none_or(fits) {
                target.offset
            } else {
                u64::MAX
            },
            base,
            base_delta,
        );
        if Arc::ptr_eq(&live.generation, generation) && !live.historical && fits(&live.delta) {
            let p = wal_point_with(generation, entry, live.commit, limit)?;
            let cost = p.offset.abs_diff(target.offset);
            if cost < best.0 {
                best = (cost, p, Some(&live.delta));
            }
        }
        // A cached state nearer than the base or the live state is copied under the
        // history lock; the copy shares its structure with the cached one. The lock is
        // taken under the reader's controls, and a `no_wait` reader that finds it held
        // starts from the base or the live state rather than wait.
        let cached: Option<(wal::WalPoint, Delta)> = 'seed: {
            let read_limit = limit.read_limit();
            let h = if read_limit.options.no_wait() {
                read_limit.check(0)?;
                match hist.try_lock() {
                    Some(h) => h,
                    None => break 'seed None,
                }
            } else {
                read_limit.lock(hist)?
            };
            // A sealed proof stops at seq. Undoing a later cached state
            // would read outside that prefix and can fail on an unrelated tail.
            let prefix_only = !Arc::ptr_eq(&live.generation, generation)
                && read_limit.options.require_retained_prefix();
            let mut nearest: Option<(u64, usize)> = None;
            for (i, c) in h.cache.iter().enumerate() {
                if c.generation != owner {
                    continue;
                }
                if C::ACCOUNTS {
                    limit.check(0)?;
                }
                if prefix_only && c.seq > seq {
                    continue;
                }
                let cost = c.end.offset.abs_diff(target.offset);
                if cost < nearest.map_or(best.0, |(n, _)| n) && fits(&c.snap.delta) {
                    nearest = Some((cost, i));
                }
            }
            nearest.map(|(_, i)| (h.cache[i].end, h.cache[i].snap.delta.clone()))
        };
        let (from, start) = match &cached {
            Some((end, delta)) => (*end, Some(delta)),
            None => (best.1, best.2),
        };
        if C::ACCOUNTS {
            limit.check(start.map_or(0, history_limited::preparation_delta_bytes))?;
        }
        let mut delta = start.cloned().unwrap_or_default();
        drop(cached);
        if from.offset <= target.offset {
            wal::apply_forward(
                &path,
                generation,
                &self.cache,
                &mut delta,
                from,
                target,
                limit,
            )?;
        } else {
            wal::apply_backward(
                &path,
                generation,
                &self.cache,
                &mut delta,
                target,
                from,
                limit,
            )?;
        }
        Ok((delta, target))
    }

    fn named(
        &self,
        h: &crate::history::HistoryState,
        name: &str,
        p: &crate::history::Pin,
        current: u32,
        head: u64,
    ) -> crate::history::NamedSnapshot {
        let owner = h.owner(p.seq, current, head);
        crate::history::NamedSnapshot {
            name: name.to_string(),
            seq: p.seq,
            commit: self.catalog.lock().get(p.seq),
            created_ms: p.created_ms,
            note: p.note.clone(),
            expires_ms: p.expires_ms,
            generation: owner.and_then(|o| h.gens.get(&o)).map(|g| g.name.clone()),
            reconstructable: owner.is_some(),
            warm: p.warm,
            text_bytes: p.text_bytes,
        }
    }

    /// Visit the sequence numbers only, without materializing names, notes or
    /// other snapshot metadata. The visitor runs under the history lock and
    /// must not call into the store.
    #[doc(hidden)]
    pub fn visit_snapshot_sequences(&self, mut visit: impl FnMut(u64) -> Result<()>) -> Result<()> {
        if let Some(history) = &self.history {
            for pin in history.lock().pins.values() {
                visit(pin.seq)?;
            }
        } else if let Some(history) = &self.mem_history {
            for (pin, _) in history.lock().pins.values() {
                visit(pin.seq)?;
            }
        }
        Ok(())
    }

    /// The named snapshots, by commit then name.
    pub fn snapshots(&self) -> Vec<crate::history::NamedSnapshot> {
        let Some(hist) = &self.history else {
            return self.mem_snapshots();
        };
        let head = self.head_commit().seq;
        let current = commit::generation_number(&self.snapshot().generation.name);
        let h = hist.lock();
        let mut v: Vec<_> = h
            .pins
            .iter()
            .map(|(n, p)| self.named(&h, n, p, current, head))
            .collect();
        v.sort_by(|a, b| (a.seq, &a.name).cmp(&(b.seq, &b.name)));
        v
    }

    pub fn named_snapshot(&self, name: &str) -> Option<crate::history::NamedSnapshot> {
        self.snapshots().into_iter().find(|s| s.name == name)
    }

    /// Pin commit `at` under `name`. Returns the snapshot and whether it was created
    /// (`false`: the name already pinned that commit). The pin is durable on return.
    pub fn create_snapshot(
        &self,
        name: &str,
        at: &crate::history::At,
        note: Option<String>,
    ) -> Result<(crate::history::NamedSnapshot, bool)> {
        self.create_snapshot_with(name, at, note, None)
    }

    /// [`create_snapshot`](Self::create_snapshot) with an expiry: the pin lapses at
    /// `expires_ms` (milliseconds since the epoch), at the next
    /// [`history_tick`](Self::history_tick).
    pub fn create_snapshot_with(
        &self,
        name: &str,
        at: &crate::history::At,
        note: Option<String>,
        expires_ms: Option<i64>,
    ) -> Result<(crate::history::NamedSnapshot, bool)> {
        self.create_snapshot_opts(
            name,
            at,
            &crate::history::SnapshotOptions {
                note,
                expires_ms,
                warm: false,
            },
        )
    }

    /// Pin commit `at` under `name` with options (a note, an expiry, warm). A warm pin's
    /// state is materialized before this returns.
    pub fn create_snapshot_opts(
        &self,
        name: &str,
        at: &crate::history::At,
        o: &crate::history::SnapshotOptions,
    ) -> Result<(crate::history::NamedSnapshot, bool)> {
        let r = self.create_snapshot_inner(name, at, o)?;
        if o.warm && r.1 {
            self.warm_snapshots();
        }
        Ok(r)
    }

    fn create_snapshot_inner(
        &self,
        name: &str,
        at: &crate::history::At,
        o: &crate::history::SnapshotOptions,
    ) -> Result<(crate::history::NamedSnapshot, bool)> {
        self.create_snapshot_selected(name, at, o, None, None)
    }

    /// Keep a full-text index for this named snapshot in a persistent dataset.
    pub fn create_snapshot_with_text(
        &self,
        name: &str,
        at: &crate::history::At,
        o: &crate::history::SnapshotOptions,
    ) -> Result<(crate::history::NamedSnapshot, bool)> {
        self.create_snapshot_with_text_controlled(name, at, o, &Default::default())
    }

    /// Create an indexed pin with cancellation and an absolute build deadline.
    pub fn create_snapshot_with_text_controlled(
        &self,
        name: &str,
        at: &crate::history::At,
        o: &crate::history::SnapshotOptions,
        controls: &crate::history::HistoryOptions,
    ) -> Result<(crate::history::NamedSnapshot, bool)> {
        if !cfg!(feature = "text") {
            return Err(crate::text::not_built());
        }
        if self.root.is_none() {
            return Err(Error::HistoryUnsupported(
                "a snapshot text index needs a persistent dataset".into(),
            ));
        }
        let result = self.create_snapshot_selected(name, at, o, None, Some(controls))?;
        if o.warm && result.1 {
            self.warm_snapshots();
        }
        Ok(result)
    }

    fn create_snapshot_selected(
        &self,
        name: &str,
        at: &crate::history::At,
        o: &crate::history::SnapshotOptions,
        selected: Option<&crate::history::PinnedConfiguration>,
        text: Option<&crate::history::HistoryOptions>,
    ) -> Result<(crate::history::NamedSnapshot, bool)> {
        let (note, expires_ms) = (o.note.clone(), o.expires_ms);
        if !crate::history::valid_name(name) {
            return Err(Error::invalid(format!(
                "invalid snapshot name {name:?}: letters, digits, '.', '_' and '-', 1 to 64, starting with a letter or digit"
            )));
        }
        if note.as_ref().is_some_and(|n| n.len() > 1024) {
            return Err(Error::invalid("the note is longer than 1024 bytes"));
        }
        if expires_ms.is_some_and(|expiry| {
            commit::parse_rfc3339_ms(&commit::rfc3339_ms(expiry)) != Some(expiry)
        }) {
            return Err(Error::invalid(
                "snapshot expiry is outside the supported timestamp range",
            ));
        }
        if self.mem_history.is_some() {
            return self.mem_create_snapshot_selected(name, at, o, selected);
        }
        let (Some(root), Some(hist)) = (&self.root, &self.history) else {
            return Err(Error::HistoryUnsupported(
                "named snapshots need a persistent dataset".into(),
            ));
        };
        // Drain pending commits and exclude generation switches while establishing the pin.
        let w = match text {
            Some(controls) => self.text_pin_writer(controls)?,
            None => self.admitted_writer()?,
        };
        let head = w.head;
        let r = self.resolve_with(at, head)?;
        let seq = r.commit.seq;
        let current = commit::generation_number(&self.snapshot().generation.name);
        let h = hist.lock();
        if let Some(p) = h.pins.get(name) {
            if p.seq == seq
                && (text.is_none() || p.text_index.is_some())
                && selected.is_none_or(|selected| {
                    p.configuration
                        .as_ref()
                        .is_some_and(|existing| existing.binding == selected.binding)
                })
            {
                return Ok((self.named(&h, name, p, current, head.seq), false));
            }
            if p.seq == seq && text.is_some() && p.text_index.is_none() {
                return Err(Error::Conflict(format!(
                    "snapshot '{name}' already pins commit {seq} without a full-text index. Use PUT /$/snapshots/{{ds}}/{{name}}/text to add one"
                )));
            }
            return Err(Error::Conflict(format!(
                "snapshot '{name}' already pins commit {}",
                p.seq
            )));
        }
        if h.pins.len() >= self.opts.max_snapshots {
            return Err(Error::Conflict(format!(
                "history-limit: at most {} snapshots",
                self.opts.max_snapshots
            )));
        }
        drop(h);
        let preparation = managed_history::administrative_preparation()?;
        let configuration = match selected {
            Some(selected) => {
                selected.validate(self.owner_dataset_id())?;
                Some(selected.clone())
            }
            None => self.pin_configuration_at(at, seq, &preparation)?,
        };
        #[cfg(feature = "text")]
        let (w, staged, _lease) = if let Some(controls) = text {
            // Keep the RDF cut reconstructable even if a writer compacts or
            // replaces the head while the detached index is being built.
            let config = self.active_text_pin_config()?;
            let live = self.snapshot();
            let (snapshot, _, _) = self.materialize_snapshot(
                at,
                crate::history::ReadLimit {
                    options: controls,
                    memory: Some(self.history_cache_capacity()),
                    held: crate::history::READ_METADATA_BYTES,
                },
                r.clone(),
                &live,
            )?;
            let lease = {
                let mut h = hist.lock();
                let generation = h
                    .owner(seq, current, head.seq)
                    .ok_or_else(|| self.history_gone(&h, seq, head.seq, None, Some(r.commit)))?;
                let label = format!("index snapshot {name}");
                let id = h.lease(generation, &label);
                let collector = self.collector();
                LeaseGuard {
                    generation,
                    label,
                    release: Some(Box::new(move || {
                        if let Some(c) = collector {
                            c.release(id);
                        }
                    })),
                }
            };
            drop(w);
            let staged = self.build_text_pin(&snapshot, config, controls)?;
            (
                self.text_pin_writer(controls)?,
                Some((staged, controls)),
                Some(lease),
            )
        } else {
            (w, None, None)
        };
        let head = w.head;
        let current = commit::generation_number(&self.snapshot().generation.name);
        let mut h = hist.lock();
        if h.pins.contains_key(name) || h.pins.len() >= self.opts.max_snapshots {
            return Err(Error::Conflict(format!(
                "snapshot '{name}' or snapshot limit changed during build"
            )));
        }
        let Some(owner) = h.owner(seq, current, head.seq) else {
            return Err(self.history_gone(&h, seq, head.seq, None, Some(r.commit)));
        };
        // the generations pins will hold: a pin inside the current generation (not at
        // its head) holds it once it is compacted away
        let mut held: std::collections::BTreeSet<u32> = h
            .pins
            .values()
            .filter_map(|p| h.owner(p.seq, current, head.seq))
            .collect();
        held.insert(owner);
        let pinned_current = h.pins.values().any(|p| p.seq != head.seq) || seq != head.seq;
        let count = held.iter().filter(|n| **n != current).count()
            + usize::from(held.contains(&current) && pinned_current);
        if count > self.opts.history_max_generations {
            return Err(Error::Conflict(format!(
                "history-limit: pins may hold at most {} generations",
                self.opts.history_max_generations
            )));
        }
        #[cfg(feature = "text")]
        let (text_index, text_bytes) = if let Some((staged, controls)) = staged {
            drop(h);
            let (id, bytes) = self.install_text_pin(staged, None, controls)?;
            h = hist.lock();
            (Some(id), bytes)
        } else {
            (None, 0)
        };
        #[cfg(not(feature = "text"))]
        let (text_index, text_bytes) = (None, 0);
        let pin = crate::history::Pin {
            seq,
            created_ms: self.now_ms(),
            note,
            expires_ms,
            warm: o.warm,
            configuration,
            text_index,
            text_bytes,
        };
        h.pins.insert(name.to_string(), pin.clone());
        if let Err(e) = crate::history::write_file(
            root,
            self.dataset_id(),
            &h.pins,
            h.retention,
            &h.schedules,
            h.catalog,
        ) {
            h.pins.remove(name);
            // A failed directory sync can follow the metadata rename. Keep the staged
            // UUID for startup to reconcile against the durable history file.
            return Err(e);
        }
        drop(w);
        Ok((self.named(&h, name, &pin, current, head.seq), true))
    }

    /// Remove a named snapshot and collect the generations only it held. Returns
    /// whether it existed.
    pub fn delete_snapshot(&self, name: &str) -> Result<bool> {
        let (Some(root), Some(hist)) = (&self.root, &self.history) else {
            return Ok(self.mem_delete_snapshot(name));
        };
        let w = self.admitted_writer()?;
        let current = commit::generation_number(&self.snapshot().generation.name);
        let mut h = hist.lock();
        let Some(pin) = h.pins.remove(name) else {
            return Ok(false);
        };
        if let Err(e) = crate::history::write_file(
            root,
            self.dataset_id(),
            &h.pins,
            h.retention,
            &h.schedules,
            h.catalog,
        ) {
            h.pins.insert(name.to_string(), pin);
            return Err(e);
        }
        self.remove_text_pin(pin.text_index);
        self.collect_locked(&mut h, current, w.head.seq);
        Ok(true)
    }

    pub fn retention(&self) -> crate::history::Retention {
        if let Some(m) = &self.mem_history {
            return m.lock().retention;
        }
        self.history
            .as_ref()
            .map(|h| h.lock().retention)
            .unwrap_or_default()
    }

    /// Set the retention window (durable), then collect what it no longer needs.
    pub fn set_retention(
        &self,
        r: crate::history::Retention,
    ) -> Result<crate::history::HistoryStatus> {
        if self.mem_history.is_some() {
            self.mem_set_retention(r)?;
            return Ok(self.history());
        }
        let (Some(root), Some(hist)) = (&self.root, &self.history) else {
            return Err(Error::HistoryUnsupported(
                "retention needs a persistent dataset".into(),
            ));
        };
        {
            let w = self.admitted_writer()?;
            let current = commit::generation_number(&self.snapshot().generation.name);
            let mut h = hist.lock();
            let old = h.retention;
            h.retention = r;
            if let Err(e) = crate::history::write_file(
                root,
                self.dataset_id(),
                &h.pins,
                r,
                &h.schedules,
                h.catalog,
            ) {
                h.retention = old;
                return Err(e);
            }
            self.collect_locked(&mut h, current, w.head.seq);
        }
        Ok(self.history())
    }

    /// Set how long the commit catalog keeps the metadata of commits that can no longer
    /// be read ([`CatalogHorizon`](crate::history::CatalogHorizon)), durably, and prune
    /// what it no longer keeps.
    pub fn set_catalog_horizon(
        &self,
        c: crate::history::CatalogHorizon,
    ) -> Result<crate::history::HistoryStatus> {
        let (Some(root), Some(hist)) = (&self.root, &self.history) else {
            return Err(Error::HistoryUnsupported(
                "a catalog horizon needs a persistent dataset (an in-memory one keeps a ring of commits)".into(),
            ));
        };
        {
            let _w = self.admitted_writer()?;
            let mut h = hist.lock();
            let old = h.catalog;
            h.catalog = c;
            if let Err(e) = crate::history::write_file(
                root,
                self.dataset_id(),
                &h.pins,
                h.retention,
                &h.schedules,
                c,
            ) {
                h.catalog = old;
                return Err(e);
            }
        }
        self.prune_commits()?;
        Ok(self.history())
    }

    /// Prune the commit records (and annotations) the catalog horizon no longer keeps:
    /// those of commits older than both the readable history and the horizon. Returns
    /// the records dropped (0 when the horizon is off).
    pub fn prune_commits(&self) -> Result<u64> {
        self.prune_commits_with(true)
    }

    /// [`prune_commits`](Self::prune_commits); unless `force`, only once at least 1,024
    /// records, and an eighth of them, can go, so a file is not rewritten for a few.
    pub(crate) fn prune_commits_with(&self, force: bool) -> Result<u64> {
        let Some(hist) = &self.history else {
            return Ok(0);
        };
        let w = self.admitted_writer()?;
        let head = w.head.seq;
        let now = self.now_ms();
        let cutoff = {
            let current = commit::generation_number(&self.snapshot().generation.name);
            let h = hist.lock();
            let cat = self.catalog.lock();
            let Some(by_horizon) = h.catalog.cutoff(head, now, &|ms| cat.first_at_or_after(ms))
            else {
                return Ok(0);
            };
            let oldest = h
                .reconstructable(current, head)
                .first()
                .map_or(head, |r| r.0);
            let cutoff = by_horizon.min(oldest).min(head);
            let first = cat.first().map_or(head, |c| c.seq);
            let n = cutoff.saturating_sub(first);
            let held = head.saturating_sub(first) + 1;
            if n == 0 || (!force && (n < 1024 || n < held / 8)) {
                return Ok(0);
            }
            cutoff
        };
        // Fence older readers and publish the source bindings before either
        // log can lose the evidence needed to compute them.
        if let Some(current) = self.checkpoint_sources(cutoff)? {
            self.publish_source_checkpoint(current)?;
        }
        let n = self.catalog.lock().prune_before(cutoff)?;
        {
            let mut a = self.annotations.lock();
            let pruned = a.prune_before(cutoff, self.dataset_id(), |seq, message| {
                self.pending_request_marker(seq, message)
            });
            let (_, now) = a.take_prealloc();
            self.quota.account_annotations(self.dataset_id(), now, None);
            pruned?;
        }
        drop(w);
        if n > 0 {
            self.quota.invalidate();
            tracing::info!(target: "sparkles::store", pruned = n, first = cutoff, "pruned the commit catalog");
        }
        Ok(n)
    }

    /// Retained generations, readable commits, retention and cache counters.
    pub fn history(&self) -> crate::history::HistoryStatus {
        use crate::history::{HistoryGeneration, HistoryStatus, Hold};
        let head = self.head_commit().seq;
        let current = commit::generation_number(&self.snapshot().generation.name);
        let Some(hist) = &self.history else {
            let m = self.mem_history.as_ref().map(|m| m.lock());
            return HistoryStatus {
                head,
                reconstructable: m
                    .as_ref()
                    .map_or_else(|| vec![(head, head)], |m| m.reconstructable(head)),
                generations: Vec::new(),
                bytes: 0,
                retention: m.as_ref().map(|m| m.retention).unwrap_or_default(),
                snapshots: m.as_ref().map_or(0, |m| m.pins.len()),
                catalog: Default::default(),
                first_commit: self.catalog.lock().first().map_or(head, |c| c.seq),
                cache_entries: m.as_ref().map_or(0, |m| m.window.len()),
                cache_bytes: 0,
                hits: m.as_ref().map_or(0, |m| m.hits),
                misses: 0,
                materializations: 0,
                materialize_seconds: 0.0,
            };
        };
        let mut h = hist.lock();
        self.refresh_branch_holds(&mut h);
        let now = self.now_ms();
        let needed = {
            let cat = self.catalog.lock();
            let ts = |s: u64| cat.get(s).map(|c| c.timestamp_ms);
            h.needed(current, head, now, &ts, self.opts.history_max_generations)
        };
        let mut seen = std::collections::HashSet::new();
        if let Some(g) = h.gens.get(&current) {
            g.additional_bytes(&mut seen);
        }
        let generations: Vec<HistoryGeneration> = h
            .gens
            .iter()
            .map(|(no, g)| HistoryGeneration {
                name: g.name.clone(),
                base_seq: g.base.seq,
                end_seq: if *no == current { head } else { g.end },
                bytes: g.additional_bytes(&mut seen),
                current: *no == current,
                held_by: if *no == current {
                    std::iter::once(Hold::Head)
                        .chain(h.lease_holds(*no))
                        .collect()
                } else {
                    needed.get(no).cloned().unwrap_or_default()
                },
            })
            .collect();
        HistoryStatus {
            head,
            reconstructable: h.reconstructable(current, head),
            bytes: generations
                .iter()
                .filter(|g| !g.current)
                .map(|g| g.bytes)
                .chain(h.pins.values().map(|pin| pin.text_bytes))
                .try_fold(0u64, u64::checked_add)
                .unwrap_or(u64::MAX),
            generations,
            retention: h.retention,
            snapshots: h.pins.len(),
            catalog: h.catalog,
            first_commit: self.catalog.lock().first().map_or(head, |c| c.seq),
            cache_entries: h.cache.len(),
            cache_bytes: h.cache.iter().map(|e| e.bytes).sum(),
            hits: h.hits,
            misses: h.misses,
            materializations: h.materializations,
            materialize_seconds: h.materialize_nanos as f64 / 1e9,
        }
    }

    /// Write the quads of the state at `at` as N-Quads.
    pub fn dump_nquads_at(&self, at: &crate::history::At, w: impl Write) -> Result<u64> {
        let (snap, _) = self.snapshot_at(at, &Default::default())?;
        dump_snapshot(&snap.without_cache_fill(), w)
    }

    /// The latest commit. While the write transaction waits for application code, it is
    /// the latest published one.
    pub fn head_commit(&self) -> CommitInfo {
        loop {
            if let Ok(w) = self.admitted_writer() {
                return w.head;
            }
            if let Some(head) = self.published_head() {
                return head;
            }
        }
    }

    fn published_head(&self) -> Option<CommitInfo> {
        let published = self.current.load().commit;
        self.catalog.lock().get(published)
    }

    /// [`published_head`](Self::published_head) under the controls of `limit`, which it
    /// checks again after the wait for the writer lock and for the catalog.
    fn published_head_under<C: crate::budgeted::Control>(
        &self,
        limit: &C,
    ) -> Result<Option<CommitInfo>> {
        limit.check(0)?;
        let published = self.current.load().commit;
        let head = limit.lock(&self.catalog)?.get(published);
        limit.check(0)?;
        Ok(head)
    }

    /// [`head_commit`](Self::head_commit), waiting for the writer lock only until `o`
    /// is cancelled or past its deadline (see
    /// [`WriteOptions::check`](crate::guard::WriteOptions::check)).
    pub fn head_commit_until(&self, o: &crate::guard::WriteOptions) -> Result<CommitInfo> {
        if o.cancel.is_none() && o.cancellation.is_none() && o.deadline.is_none() {
            return Ok(self.head_commit());
        }
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        let mut w = loop {
            o.check()?;
            if let Some(w) = self.try_lock_writer_mutex_for(std::time::Duration::from_millis(20)) {
                break w;
            }
            // this wait is a read's, so `writers_waiting` does not count it
            self.failpoint("head-commit-waiting");
            if self.check_writer_callbacks().is_err()
                && let Some(head) = self.published_head_under(o)?
            {
                return Ok(head);
            }
        };
        // A pending group commit is waited for under the same controls, and a head the
        // wait was stopped before is not answered. The read leads no fence of a live
        // committer, which would write and synchronize past those controls. It leads
        // only a queue whose committers have all unwound (see `await_led`).
        if self.settle_group(&mut w, o).is_err() {
            o.check()?;
        }
        Ok(w.head)
    }

    /// Install the dataset's optional QL profile check. Publication is
    /// serialized. The check may read the supplied snapshot only and must
    /// never wait on a writer or change the result of an already durable write.
    #[doc(hidden)]
    pub fn set_terminology_check(&self, check: Option<TerminologyCheck>) {
        self.terminology_check.store(check.map(Arc::new));
    }

    /// A receiver that sees each newly published commit's number (the newest only, as
    /// a watch channel does). Change feeds wait on it for new commits.
    pub fn subscribe_commits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.commits.subscribe()
    }

    /// The message and change digest recorded for commit `seq`, if it has either.
    pub fn annotation(&self, seq: u64) -> Option<crate::annotations::Annotation> {
        self.annotations.lock().get(seq).cloned()
    }

    /// Whether a retained source manifest annotation exists at or before the cut.
    pub fn has_source_manifest(&self, through: u64) -> bool {
        self.annotations.lock().has_source_manifest(through)
    }

    /// Commit numbers with source manifests, newest first, through the given commit.
    #[doc(hidden)]
    pub fn source_manifest_commits(&self, through: u64, limit: usize) -> Vec<u64> {
        self.annotations
            .lock()
            .source_manifest_commits(through, limit)
    }

    /// Whether the writer has seen a source manifest, including before in-process pruning.
    #[doc(hidden)]
    pub fn saw_source_manifest(&self) -> bool {
        self.annotations.lock().saw_source_manifest()
    }

    /// This store computes a change digest for every WAL commit
    /// ([`StoreOptions::commit_digests`]).
    pub fn commit_digests(&self) -> bool {
        self.annotations.lock().digests()
    }

    /// Record the annotation of commit `c`, which is about to become durable (writer lock
    /// held): its message, and when digests are on and `changes` can tell them, its
    /// change digest. `changes` gives the deleted and inserted quads as N-Quads lines; it
    /// returns `None` for a commit whose change set is not at hand (bulk commits).
    fn annotate(
        &self,
        c: &CommitInfo,
        message: Option<Arc<str>>,
        changes: impl FnOnce() -> Option<(Vec<String>, Vec<String>)>,
    ) -> Result<crate::annotations::Annotation> {
        self.annotate_checked(c, message, changes)
            .map_err(|(e, _)| e)
    }

    /// Like [`Self::annotate`], returning `(error, rollback_failed)` on failure where
    /// `rollback_failed` is true when cutting/syncing `annotations.bin` back also failed
    /// (meaning an abandoned record for `c.seq` may remain on disk and the writer must
    /// remain poisoned).
    fn annotate_checked(
        &self,
        c: &CommitInfo,
        message: Option<Arc<str>>,
        changes: impl FnOnce() -> Option<(Vec<String>, Vec<String>)>,
    ) -> std::result::Result<crate::annotations::Annotation, (Error, bool)> {
        let mut a = self.annotations.lock();
        let ann = self.annotation_of(&a, c, message, changes);
        let measures = self.quota.measures();
        let written = a.append_checked(c.seq, ann.clone(), self.dataset_id(), || {
            self.annotation_prealloc()
        });
        let (_, padding) = a.take_prealloc();
        match written {
            Ok(Some(w)) => {
                self.quota
                    .account_annotations(self.dataset_id(), padding, Some((w.grew, measures)))
            }
            Ok(None) => {}
            Err((e, rollback_failed)) => {
                self.quota
                    .account_annotations(self.dataset_id(), padding, None);
                return Err((e, rollback_failed));
            }
        }
        Ok(ann)
    }

    /// How far `annotations.bin` may grow ahead of its records: nothing when the log
    /// preallocates nothing, or when the free-space reserve cannot hold the growth.
    pub(crate) fn annotation_prealloc(&self) -> u64 {
        let p = crate::annotations::MAX_PREALLOC;
        if self.opts.wal_prealloc_bytes == 0
            || self
                .check_disk((p + 4096).saturating_add(self.quota.unwritten()))
                .is_err()
        {
            return 0;
        }
        p
    }

    /// Take back the annotation of commit `seq`, which did not happen (see
    /// [`Annotations::undo`](crate::annotations::Annotations::undo)).
    fn undo_annotation(&self, seq: u64) -> Result<()> {
        let mut a = self.annotations.lock();
        let undone = a.undo(seq);
        let (_, now) = a.take_prealloc();
        self.quota.account_annotations(self.dataset_id(), now, None);
        undone
    }

    /// [`annotate`](Self::annotate) for a commit of a group: the record is queued for
    /// the commit's fence, which writes it before the commit is acknowledged.
    fn annotate_queued(
        &self,
        c: &CommitInfo,
        message: Option<Arc<str>>,
        changes: impl FnOnce() -> Option<(Vec<String>, Vec<String>)>,
    ) -> Result<(
        crate::annotations::Annotation,
        Option<crate::annotations::Queued>,
    )> {
        let mut a = self.annotations.lock();
        let ann = self.annotation_of(&a, c, message, changes);
        let header = if !ann.is_empty() {
            a.pending_header()
        } else {
            0
        };
        let measures = (header > 0).then(|| self.quota.measures());
        // a grouped commit never takes its record back
        let queued = a.append_queued(c.seq, ann.clone(), self.dataset_id());
        drop(a);
        if let Some(measures) = measures {
            match &queued {
                Ok(_) => self
                    .quota
                    .account_append(self.dataset_id(), header, measures),
                Err(_) => self.quota.invalidate(),
            }
        }
        Ok((ann, queued?))
    }

    fn annotation_of(
        &self,
        a: &crate::annotations::Annotations,
        c: &CommitInfo,
        message: Option<Arc<str>>,
        changes: impl FnOnce() -> Option<(Vec<String>, Vec<String>)>,
    ) -> crate::annotations::Annotation {
        let digest = if a.digests() {
            changes().map(|(deleted, inserted)| {
                let parent = c.parent().and_then(|p| a.get(p)).and_then(|p| p.digest);
                crate::annotations::change_digest(
                    self.dataset_id(),
                    c,
                    parent.as_ref(),
                    deleted,
                    inserted,
                )
            })
        } else {
            None
        };
        crate::annotations::Annotation { message, digest }
    }

    /// In-memory stores retain catalog annotations and pending merge request proofs.
    fn forget_annotations(&self, commit: &CommitInfo) {
        if self.root.is_none()
            && let Some(first) = self.catalog.lock().first()
        {
            self.annotations
                .lock()
                .forget_before(first.seq, commit, |seq, message| {
                    self.pending_request_marker(seq, message)
                });
        }
    }

    /// The digest of an empty `create` root commit, when digests are on and it has none.
    fn digest_root(&self, root: &CommitInfo) {
        if root.seq != 0 || root.kind != CommitKind::Create || root.inserted != 0 {
            return;
        }
        let a = self.annotations.lock();
        if !a.digests() || a.get(0).is_some_and(|a| a.digest.is_some()) {
            return;
        }
        drop(a);
        if let Err(e) = self.annotate(root, None, || Some((Vec::new(), Vec::new()))) {
            tracing::warn!(target: "sparkles::store", error = %e, "could not record the root commit's change digest");
        }
    }

    /// Metadata of one commit, if it exists and is retained.
    pub fn commit(&self, seq: u64) -> Option<CommitInfo> {
        if let Some(c) = self.catalog.lock().get(seq) {
            return Some(c);
        }
        self.mem_history.as_ref()?.lock().kept_commit(seq)
    }

    /// Like [`commit`](Self::commit), bounding catalog and in-memory history locks to
    /// `o`'s deadline, cancellation, and `no_wait` controls.
    pub(crate) fn commit_until(
        &self,
        seq: u64,
        o: &crate::guard::WriteOptions,
    ) -> Result<Option<CommitInfo>> {
        o.check()?;
        if let Some(c) = crate::budgeted::Control::lock(o, &self.catalog)?.get(seq) {
            return Ok(Some(c));
        }
        let Some(mem) = self.mem_history.as_ref() else {
            return Ok(None);
        };
        Ok(crate::budgeted::Control::lock(o, mem)?.kept_commit(seq))
    }

    /// Monotonic revision that advances on every change to query-affecting store settings
    /// (prefixes, DESCRIBE options, aggregate error mode), including changes that restore
    /// a previous value.
    pub fn query_config_revision(&self) -> u64 {
        self.query_config_revision.load(Ordering::Acquire)
    }

    pub(crate) fn bump_query_config_revision(&self) {
        self.query_config_revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Whether a commit after `after`, up to and including `at`, may have changed the
    /// default graph. Commits that changed named graphs alone do not count. A commit
    /// whose record is no longer retained, or was written before the flag existed,
    /// counts as a change.
    pub fn default_graph_changed(&self, after: u64, at: u64) -> bool {
        self.catalog.lock().default_graph_changed(after, at)
    }

    /// The most recent merge, replay or gap in retained commit provenance in
    /// `(after, through]`. A pruned prefix ends immediately before the first record.
    pub fn latest_provenance_break(&self, after: u64, through: u64) -> Option<u64> {
        let catalog_break = self.catalog.lock().latest_provenance_break(after, through);
        let merge_break = self.branching.merges.lock().latest_in(after, through);
        match (catalog_break, merge_break) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// A page of the commit catalog.
    pub fn commits(&self, range: CommitRange, limit: usize) -> CommitPage {
        self.catalog.lock().page(range, limit)
    }

    /// Replace the wall clock used for commit timestamps (tests).
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn set_clock(&self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        *self.clock.lock() = Some(clock);
    }

    /// Inject a vocabulary sync error after writing the terms (tests).
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn fail_next_vocab_sync(&self) {
        self.snapshot().generation.dvocab.fail_next_sync();
    }

    // ------------------------------------------------------------ full-text ------

    /// Open the active full-text index and resume an interrupted configuration or recovery.
    fn open_text(&self, wal: &[(u64, Vec<[Id; 4]>)]) -> Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        #[cfg(feature = "text")]
        {
            let cfg = crate::text::imp_read_config(root)?;
            let mut pending = crate::text::read_pending_config(root)?;
            if pending
                .as_ref()
                .is_some_and(|intent| !intent.applies_to(cfg.as_ref()))
            {
                // A later active settings edit supersedes this intent.
                text_recovery::remove_pending(root)?;
                pending = None;
            }
            let refresh = |cfg: &crate::text::TextConfig| {
                if cfg.dictionaries.is_empty() {
                    return cfg.clone();
                }
                match cfg.clone().with_dictionaries() {
                    Ok(refreshed) => refreshed,
                    Err(e) => {
                        tracing::error!(target: "sparkles::store", "{}: full-text dictionary: {e}", root.display());
                        cfg.clone()
                    }
                }
            };
            if let Some(intent) = pending.as_mut() {
                let refreshed = refresh(&intent.config);
                if refreshed != intent.config {
                    intent.config = refreshed;
                    write_atomic(
                        &root.join("text.pending.json"),
                        &crate::formats::settings_to_vec("text.pending.json", intent)?,
                    )?;
                }
            }
            let cfg = cfg.map(|config| -> Result<_> {
                let refreshed = refresh(&config);
                if pending.is_none() && refreshed != config {
                    tracing::warn!(target: "sparkles::store", "{}: an installed text dictionary changed; rebuilding the full-text index", root.display());
                    write_atomic(
                        &root.join("text.json"),
                        &crate::formats::settings_to_vec("text.json", &refreshed)?,
                    )?;
                }
                Ok(refreshed)
            }).transpose()?;
            if cfg.is_none() && pending.is_none() {
                if root.join("text.configure").exists() {
                    crate::text::cleanup_staging(root)?;
                }
                return Ok(());
            }
            let snap = self.snapshot();
            let first_wal_seq = snap
                .generation
                .linked()
                .and_then(|link| link.file.segments.iter().find(|s| s.end_seq > s.base_seq))
                .and_then(|segment| segment.base_seq.checked_add(1))
                .or_else(|| wal.first().map(|(seq, _)| *seq));
            let load_wal = || {
                let Some(link) = snap.generation.linked() else {
                    return Ok(std::borrow::Cow::Borrowed(wal));
                };
                let mut touched = Vec::new();
                let dataset_root = link::dataset_root_of(root)?;
                for segment in &link.file.segments {
                    let path = segment.dir(&dataset_root).join("wal.log");
                    let from = wal::WalPoint {
                        seq: segment.base_seq,
                        offset: 0,
                    };
                    let mut cursor = wal::WalCursor::open(&path, from)?;
                    while cursor.position().offset < segment.wal_end {
                        let Some((seq, bytes)) = cursor.next()? else {
                            return Err(Error::Corrupt("inherited text replay ends early".into()));
                        };
                        touched.push((
                            seq,
                            bytes
                                .as_chunks::<WAL_REC>()
                                .0
                                .iter()
                                .filter(|record| wal_is_quad(record[0]))
                                .map(|r| wal::record_quad(r))
                                .collect(),
                        ));
                    }
                    if cursor.position().offset != segment.wal_end {
                        return Err(Error::Corrupt(
                            "inherited text replay is not at a commit boundary".into(),
                        ));
                    }
                }
                touched.extend_from_slice(wal);
                Ok(std::borrow::Cow::Owned(touched))
            };
            // A new linked branch starts from a copy of its upstream's checkpoint when
            // that checkpoint is at or before the fork point, and catches up from the
            // inherited WAL below. A checkpoint after the fork point may hold upstream
            // commits that the branch does not have, so it is never copied. Without a usable checkpoint the index recovers in the background.
            if snap.generation.linked().is_some()
                && !root.join("text").exists()
                && let Some(cfg) = &cfg
                && let (Some(ident), Some(set)) = (&self.branching.ident, self.branch_set())
                && let Some(source) = set.current_of(ident.from.branch_id)
                && let Some(view) = &source.text
                && let Err(e) =
                    crate::text::seed_branch(view, root, cfg, ident.from.seq.min(snap.commit))
            {
                tracing::warn!(target: "sparkles::store", "cannot reuse upstream text index: {e}; recovering in the background");
            }
            let reuse = |cfg: &crate::text::TextConfig| match crate::text::TextIndex::open_ready(
                root,
                cfg.clone(),
                &snap,
                first_wal_seq,
                load_wal,
            ) {
                Ok(Some((ti, view))) => {
                    self.text.store(Some(Arc::new(ti)));
                    let mut snapshot = (*snap).clone();
                    snapshot.text = Some(view);
                    self.current.store(Arc::new(snapshot));
                    true
                }
                Ok(None) => false,
                Err(e) => {
                    tracing::error!(target: "sparkles::store", "full-text startup: {e}; recovering");
                    false
                }
            };
            if let Some(intent) = pending {
                if reuse(&intent.config) {
                    // An interrupted publication already installed the desired index.
                    // Serving it is safe even if settings cannot be promoted yet.
                    if let Err(error) = text_recovery::promote_pending(root, &intent.config) {
                        tracing::warn!(target: "sparkles::store", %error, "could not promote the recovered text configuration");
                    }
                } else {
                    if let Some(cfg) = &cfg
                        && cfg != &intent.config
                    {
                        reuse(cfg);
                    }
                    self.register_text_recovery(intent.config, true);
                }
            } else if let Some(cfg) = cfg
                && !reuse(&cfg)
            {
                self.register_text_recovery(cfg, false);
            }
        }
        #[cfg(not(feature = "text"))]
        let _ = wal;
        #[cfg(not(feature = "text"))]
        if root.join("text.json").exists() || root.join("text.pending.json").exists() {
            return Err(crate::text::not_built());
        }
        Ok(())
    }

    /// Whether a solo commit must maintain the full-text index directly at publication
    /// instead of staging documents before the fence (during recovery at open or an
    /// online rebuild).
    #[cfg(feature = "text")]
    pub(super) fn text_needs_direct_maintain(&self) -> bool {
        self.text_recovery
            .load()
            .as_ref()
            .is_some_and(|job| self.text_recovery_excludes_group(job))
            || self
                .text
                .load()
                .as_ref()
                .is_some_and(|t| t.rebuilding() || t.retirement_failed())
    }

    #[cfg(feature = "text")]
    fn text_recovery_excludes_group(&self, job: &text_recovery::Recovery) -> bool {
        job.pending() && (!job.failed_configuration() || self.text.load().is_none())
    }

    /// Apply a WAL commit's changes to the full-text index and give `snap` its view.
    fn maintain_text(&self, snap: &mut Snapshot, log: &[(u8, [Id; 4])]) {
        #[cfg(feature = "text")]
        {
            let recovery = self.text_recovery.load_full().filter(|j| j.pending());
            if let Some(job) = &recovery {
                job.record(snap, log);
            }
            if let Some(ti) = self.text.load_full() {
                let prev = snap.text.take();
                snap.text = ti.apply_commit(snap, log, prev.as_ref());
            } else if let Some(job) = recovery {
                snap.text = Some(job.view(snap.commit));
            }
        }
        #[cfg(not(feature = "text"))]
        let _ = (snap, log);
    }

    /// For a grouped commit, under the writer lock: compute the commit's full-text
    /// changes against `snap`, its speculative snapshot, and give `snap` a view that waits
    /// for the commit's publication. Nothing reaches the live index until the leader of
    /// the commit's fence applies the returned changes (X09 section 17.2).
    #[cfg(feature = "text")]
    fn stage_text(
        &self,
        snap: &mut Snapshot,
        log: &[(u8, [Id; 4])],
    ) -> Option<crate::text::Staged> {
        assert!(
            self.text_recovery
                .load()
                .as_ref()
                .is_none_or(|job| !self.text_recovery_excludes_group(job)),
            "a grouped commit while full-text recovery is recording"
        );
        let ti = self.text.load_full()?;
        self.failpoint("group-staging-text");
        let prev = snap.text.take();
        let (staged, view) = ti.stage(snap, log, prev.as_ref());
        snap.text = Some(view);
        Some(staged)
    }

    /// After a bulk commit from `old`: bring the full-text index to the new snapshot,
    /// by the documents that differ when they are few, else by a rebuild (on failure the
    /// previous view stays, and text queries report the index as stale).
    fn rebuild_text_locked(&self, snap: &mut Snapshot, old: &Snapshot) {
        #[cfg(feature = "text")]
        {
            let recovery = self.text_recovery.load_full().filter(|j| j.pending());
            if let Some(job) = &recovery {
                job.changed_generation();
            }
            if let Some(ti) = self.text.load_full() {
                let incremental = ti.apply_bulk(old, snap).unwrap_or_else(|e| {
                    tracing::warn!(target: "sparkles::store", "full-text index after a bulk commit: {e}; rebuilding");
                    None
                });
                // an online rebuild that runs meanwhile builds the index again once it is
                // done, since the generation changed: until then the index is behind
                let view = match incremental {
                    Some(v) => Ok(Some(v)),
                    None => ti.try_rebuild(snap),
                };
                snap.text = match view {
                    Ok(Some(v)) => Some(v),
                    Ok(None) => old.text.clone(),
                    Err(e) => {
                        tracing::error!(target: "sparkles::store", "full-text rebuild after a bulk commit failed: {e}");
                        old.text.clone()
                    }
                };
            } else if let Some(job) = recovery {
                snap.text = Some(job.view(snap.commit));
            }
        }
        #[cfg(not(feature = "text"))]
        let _ = (snap, old);
    }

    /// Enable or reconfigure full-text search online. This call waits for publication.
    /// A previous active index continues to serve during the build.
    #[cfg(feature = "text")]
    pub fn enable_text(&self, cfg: crate::text::TextConfig) -> Result<crate::text::TextStatus> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let cfg = cfg.with_dictionaries()?;
        self.check_writer_callbacks()?;
        let job = {
            let _lifecycle = self.text_lifecycle.lock();
            #[cfg(test)]
            if let Some(root) = &self.root {
                text_recovery::hook(root, "configure-admission");
            }
            let w = self.admitted_writer()?;
            if w.poisoned {
                return Err(Error::Poisoned);
            }
            if w.closed {
                return Err(Error::Cancelled);
            }
            // A refused call leaves the recovery running. A job that waits for the writer
            // lock checks for its cancellation, so stopping it under the lock ends.
            self.stop_text_recovery();
            if let Some(ti) = self.text.load_full()
                && ti.config() == &cfg
            {
                let snap = self.snapshot();
                let status = ti.status(snap.text.as_deref(), snap.commit);
                if status.state == "ready" {
                    if let Some(root) = &self.root {
                        // A successful swap may have left its settings promotion pending.
                        text_recovery::promote_pending(root, &cfg)?;
                    }
                    return Ok(status);
                }
            }
            if let Some(root) = &self.root {
                let base = crate::text::imp_read_config(root)?
                    .as_ref()
                    .map(crate::text::config_hash);
                write_atomic(
                    &root.join("text.pending.json"),
                    &crate::formats::settings_to_vec(
                        "text.pending.json",
                        &crate::text::PendingTextConfig {
                            base,
                            config: cfg.clone(),
                        },
                    )?,
                )?;
            }
            self.register_text_recovery(cfg, true)
        };
        job.clone().execute()?;
        job.wait()?;
        let _lifecycle = self.text_lifecycle.lock();
        if !self
            .text_recovery
            .load()
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &job))
        {
            return Err(Error::Cancelled);
        }
        self.text_status().ok_or(Error::Cancelled)
    }

    /// Turn full-text search off and delete its index. Cancels and joins startup
    /// recovery before removing its configuration and derived files.
    #[cfg(feature = "text")]
    pub fn disable_text(&self) -> Result<()> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        self.check_writer_callbacks()?;
        let _lifecycle = self.text_lifecycle.lock();
        #[cfg(test)]
        if let Some(root) = &self.root {
            text_recovery::hook(root, "configure-admission");
        }
        // A refused call leaves the recovery running. A job that waits for the writer lock
        // checks for its cancellation, so stopping it under the lock ends.
        let _w = self.admitted_writer()?;
        self.stop_text_recovery();
        // The recovery may have installed this index until it stopped. An online rebuild
        // waits for the writer lock with its own lock held, but it also holds the
        // lifecycle lock, so none runs here and this does not wait for one.
        let current = self.text.load_full();
        let _rebuild = current.as_ref().map(|t| t.lock_rebuild());
        if let Some(current) = &current {
            current.retire()?;
        }
        if let Some(root) = &self.root {
            text_recovery::remove_pending(root)?;
            match std::fs::remove_file(root.join("text.json")) {
                Ok(()) => sync_dir(root)?,
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        self.text.store(None);
        let mut s = (*self.snapshot()).clone();
        s.text = None;
        s.clear_index_failure(AuxiliaryIndex::Text);
        self.current.store(Arc::new(s));
        if let Some(root) = &self.root {
            let _ = std::fs::remove_dir_all(root.join("text"));
            let _ = std::fs::remove_dir_all(root.join("text.configure"));
            let _ = std::fs::remove_file(root.join("text.dirty"));
        }
        Ok(())
    }

    /// Rebuild the full-text index from the current state. The index is built while
    /// writes go on and the current index serves searches; the commits made meanwhile
    /// are then applied to it, and it takes the current index's place. Writes wait only
    /// for that last step, unless a compaction or bulk commit changed the store's
    /// generation meanwhile: the index is then built again with writes waiting.
    ///
    /// During startup recovery, this synchronous method joins the queued/running
    /// recovery, or retries a failed attempt. The join releases the lifecycle lock
    /// so another caller can disable/reconfigure and cancel it. This method has no
    /// per-waiter cancellation token; cancelling an HTTP task retains the existing
    /// synchronous rebuild behavior. Store close and disable/reconfigure cancel the
    /// automatic job, joining any admitted directory publication fence.
    #[cfg(feature = "text")]
    pub fn rebuild_text(&self) -> Result<crate::text::TextStatus> {
        self.snapshot().check_index_config(AuxiliaryIndex::Text)?;
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let lifecycle = self.text_lifecycle.lock();
        if let Some(job) = self.retry_text_recovery() {
            // Joining a queued global-worker job must never prevent another caller
            // from disabling/reconfiguring this dataset and cancelling the join.
            drop(lifecycle);
            #[cfg(test)]
            if let Some(root) = &self.root {
                text_recovery::hook(root, "manual-join");
            }
            job.wait()?;
            let _lifecycle = self.text_lifecycle.lock();
            if !self
                .text_recovery
                .load()
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &job))
            {
                return Err(Error::Cancelled);
            }
            return self.text_status().ok_or(Error::Cancelled);
        }
        let _lifecycle = lifecycle;
        let ti = self
            .text
            .load_full()
            .ok_or_else(|| Error::invalid("full-text search is not enabled"))?;
        // before the writer lock, which a rebuild holding this waits for
        let guard = ti.lock_rebuild();
        let start = {
            let _w = self.admitted_writer()?;
            // A refused call keeps what an earlier configuration left to report.
            if let Some(job) = self.text_recovery.load_full() {
                if job.failed_configuration() {
                    if let Some(root) = &self.root {
                        text_recovery::remove_pending(root)?;
                    }
                    self.stop_text_recovery();
                } else if !job.pending() && job.message().is_some() {
                    if let Some(root) = &self.root {
                        text_recovery::promote_pending(root, ti.config())?;
                    }
                    self.stop_text_recovery();
                }
            }
            ti.start_journal(&guard);
            self.snapshot()
        };
        let built = ti.build(&guard, &start)?;
        let _w = self.admitted_writer()?;
        if !self
            .text
            .load()
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, &ti))
        {
            return Err(Error::invalid(
                "full-text search was disabled or reconfigured during the rebuild",
            ));
        }
        let head = self.snapshot();
        let view = if head.generation.uid == start.generation.uid {
            ti.install(&guard, built, &head)?
        } else {
            drop(built);
            ti.rebuild_held(&guard, &head)?
        };
        let mut s = (*head).clone();
        s.text = Some(view.clone());
        self.current.store(Arc::new(s));
        Ok(ti.status(Some(&view), head.commit))
    }

    /// Full-text status (`None`: not enabled).
    #[cfg(feature = "text")]
    pub fn text_status(&self) -> Option<crate::text::TextStatus> {
        let recovery = self.text_recovery.load_full();
        // Recovery publishes the index and its view before marking itself ready.
        // Sample pending first so a poll that misses the index still sees recovery.
        let pending = recovery.as_ref().filter(|job| job.pending());
        let snap = self.snapshot();
        let index = self.text.load_full();
        #[cfg(test)]
        if index.is_none()
            && recovery.is_some()
            && let Some(root) = &self.root
        {
            text_recovery::hook(root, "status-before-recovery-fallback");
        }
        if let Some(ti) = index {
            let mut status = ti.status(snap.text.as_deref(), snap.commit);
            if let Some(job) = pending {
                status.pending_config = Some(job.config().clone());
            }
            if status.message.is_none() {
                status.message = recovery.and_then(|job| job.message());
            }
            return Some(status);
        }
        pending.map(|job| job.status(snap.commit))
    }

    /// The part of a running full-text build that is done, in `[0, 1]`: of
    /// [`enable_text`](Self::enable_text), of [`rebuild_text`](Self::rebuild_text) or of
    /// a recovery. `None` when none of them runs.
    #[cfg(feature = "text")]
    pub fn text_build_progress(&self) -> Option<f32> {
        let recovery = self.text_recovery.load_full();
        match recovery.filter(|job| job.pending()) {
            Some(job) => Some(job.progress()),
            None => self.text.load().as_ref()?.rebuild_progress(),
        }
    }

    /// Whether full-text search is enabled.
    pub fn text_enabled(&self) -> bool {
        #[cfg(feature = "text")]
        if self.text_recovery.load().is_some() {
            return true;
        }
        self.text.load().is_some()
    }

    /// Test hook: make the next full-text update fail.
    #[cfg(all(feature = "text", any(test, feature = "failpoints")))]
    #[doc(hidden)]
    pub fn fail_next_text_commit(&self) {
        if let Some(ti) = self.text.load_full() {
            ti.fail_next_commit();
        }
    }

    /// Test hook: checkpoint the full-text index now, as its background tick does about
    /// once a second, so that a short run writes checkpoints that name its commits.
    #[cfg(all(feature = "text", any(test, feature = "failpoints")))]
    #[doc(hidden)]
    pub fn checkpoint_text(&self) -> Result<()> {
        match self.text.load_full() {
            Some(ti) => ti.checkpoint(),
            None => Ok(()),
        }
    }

    /// Test hook: drive a due full-text background checkpoint even with its timer
    /// paused, returning whether it attempted directory synchronization.
    #[cfg(all(feature = "text", feature = "failpoints"))]
    #[doc(hidden)]
    pub fn checkpoint_text_background_for_test(&self) -> bool {
        self.text
            .load_full()
            .is_some_and(|ti| ti.checkpoint_background_for_test())
    }

    /// Test hook: run after the snapshot of each unlocked background checkpoint,
    /// before its I/O. Pause the timer and use one explicit checkpoint driver first.
    #[cfg(all(feature = "text", feature = "failpoints"))]
    #[doc(hidden)]
    pub fn set_text_checkpoint_hook_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Some(ti) = self.text.load_full() {
            ti.set_checkpoint_hook_for_test(hook);
        }
    }

    /// Test hook: stop the full-text index's segment merges.
    #[cfg(all(feature = "text", feature = "failpoints"))]
    #[doc(hidden)]
    pub fn stop_text_merges_for_test(&self) {
        if let Some(ti) = self.text.load_full() {
            ti.stop_merges_for_test();
        }
    }

    /// Test hook: the background full-text checkpoint passes that held the live writer
    /// lock, those of them that cleared the index's marker, and the background passes of
    /// any kind that cleared it.
    #[cfg(all(feature = "text", feature = "failpoints"))]
    #[doc(hidden)]
    pub fn text_background_checkpoints_for_test(&self) -> [u64; 3] {
        self.text
            .load_full()
            .map_or([0; 3], |ti| ti.background_checkpoints_for_test())
    }

    /// Test hook: pause (or resume) the full-text index's background tick, so staged
    /// documents stay uncommitted until a search, compaction or close.
    #[cfg(all(feature = "text", any(test, feature = "failpoints")))]
    #[doc(hidden)]
    pub fn set_text_ticks(&self, on: bool) {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        if let Some(ti) = self.text.load_full() {
            ti.set_ticks(on);
        }
    }

    /// Timestamp for the commit after `head`: the clock, never before the head's.
    fn commit_time(&self, head: &CommitInfo) -> i64 {
        let now = match &*self.clock.lock() {
            Some(c) => c(),
            None => commit::now_ms(),
        };
        now.max(head.timestamp_ms)
    }

    pub fn is_persistent(&self) -> bool {
        self.root.is_some()
    }
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }
    pub fn options(&self) -> &StoreOptions {
        &self.opts
    }
    /// The block cache a store opened with `opts` reads through: its dataset's share of
    /// the shared one, or one of its own.
    fn block_cache_for(opts: &StoreOptions) -> Arc<BlockCache> {
        match &opts.shared {
            Some(s) => s.block_cache(),
            None => Arc::new(BlockCache::new(opts.cache_bytes)),
        }
    }

    fn result_cache_for(opts: &StoreOptions) -> Arc<crate::sparql::cache::ResultCache> {
        let c = match &opts.shared {
            Some(s) => s.result_cache(opts.result_cache_min_ms),
            None => Arc::new(crate::sparql::cache::ResultCache::with_service(
                opts.result_cache_bytes,
                opts.result_cache_min_ms,
                opts.service_cache_bytes,
            )),
        };
        c.service.set_ttl(opts.service_cache_ttl);
        c
    }

    pub fn cache(&self) -> &Arc<BlockCache> {
        &self.cache
    }
    pub fn result_cache(&self) -> &Arc<crate::sparql::cache::ResultCache> {
        &self.results
    }

    fn writer_cleanup_context(&self) -> WriterCleanupContext {
        WriterCleanupContext {
            cleanup: self.branching.writer_cleanup.clone(),
            current: Arc::downgrade(&self.current),
            catalog: Arc::downgrade(&self.catalog),
            group: self.group.as_ref().map(Arc::downgrade),
        }
    }

    fn wrap_writer_guard<'a>(&'a self, guard: MutexGuard<'a, WriterState>) -> WriterLockGuard<'a> {
        WriterLockGuard {
            _local: self.tier_binding.as_ref().map(|_| tier::LocalOnly::enter()),
            store: self,
            guard: Some(guard),
        }
    }

    fn lock_writer_mutex(&self) -> WriterLockGuard<'_> {
        self.wrap_writer_guard(self.writer.lock())
    }

    /// Take the writer mutex, or fail with [`Error::WriterBusy`] when its holder waits for
    /// application code, also when that code starts during the wait. The code may be
    /// waiting for this thread, and then neither would go on.
    fn wait_writer_mutex(&self) -> Result<WriterLockGuard<'_>> {
        loop {
            if let Some(w) = self.try_lock_writer_mutex_for(std::time::Duration::from_millis(50)) {
                return Ok(w);
            }
            self.check_writer_callbacks()?;
        }
    }

    /// Whether the holder of the writer lock waits for application code. A binding that
    /// queues its writers in front of the lock refuses them with [`Error::WriterBusy`]
    /// then, as the store does for those that wait for the lock itself.
    #[doc(hidden)]
    pub fn writer_waits_for_callback(&self) -> bool {
        self.check_writer_callbacks().is_err()
    }

    fn check_writer_callbacks(&self) -> Result<()> {
        match self.writer_callbacks.load(Ordering::SeqCst) {
            0 => Ok(()),
            _ => Err(Error::WriterBusy),
        }
    }

    pub(crate) fn writer_callbacks(&self) -> &Arc<AtomicUsize> {
        &self.writer_callbacks
    }

    fn try_lock_writer_mutex(&self) -> Option<WriterLockGuard<'_>> {
        self.writer.try_lock().map(|guard| WriterLockGuard {
            _local: self.tier_binding.as_ref().map(|_| tier::LocalOnly::enter()),
            store: self,
            guard: Some(guard),
        })
    }

    fn try_lock_writer_mutex_for(
        &self,
        timeout: std::time::Duration,
    ) -> Option<WriterLockGuard<'_>> {
        self.writer
            .try_lock_for(timeout)
            .map(|guard| WriterLockGuard {
                _local: self.tier_binding.as_ref().map(|_| tier::LocalOnly::enter()),
                store: self,
                guard: Some(guard),
            })
    }

    /// Reconcile `w` after branch deletion or retirement (or an abandoned compaction
    /// tap): poison on deletion, drop any inactive or closed-branch compaction tap, and
    /// release any speculative `w.staged` / restore `w.head` to the durable snapshot
    /// once the group coordinator has drained or failed.
    fn apply_branch_writer_cleanup(&self, w: &mut WriterState) {
        let deleted = self.branching.deleted.load(Ordering::Acquire);
        let retired = self.branching.retired.load(Ordering::Acquire);
        if deleted {
            w.poisoned = true;
            w.tap = None;
        } else if retired
            || w.tap
                .as_ref()
                .is_some_and(|tap| !tap.active.load(Ordering::Acquire))
        {
            w.tap = None;
        }
        if (deleted || retired)
            && let Some(group) = &self.group
            && group.drained()
        {
            if group.failed() {
                if deleted {
                    w.poisoned = true;
                }
                let durable = self.current.load().commit;
                if let Some(head) = self.catalog.lock().get(durable) {
                    w.head = head;
                }
            }
            w.staged = None;
        }
    }

    /// Request race-free writer cleanup after setting `deleted`, `retired`, or marking a
    /// compaction tap inactive. Drains immediately if the writer mutex is free; otherwise
    /// the current holder's `WriterLockGuard::drop` (or `PublishedWriter::drop`) observes
    /// `pending` after unlocking and drains it.
    fn request_writer_cleanup(&self) {
        let cleanup = &self.branching.writer_cleanup;
        if self.branching.deleted.load(Ordering::Acquire) {
            cleanup.deleted.store(true, Ordering::Release);
        }
        if self.branching.retired.load(Ordering::Acquire) {
            cleanup.retired.store(true, Ordering::Release);
        }
        cleanup.pending.store(true, Ordering::SeqCst);
        self.drain_writer_cleanup_if_free();
    }

    fn drain_writer_cleanup_if_free(&self) {
        while self.branching.writer_cleanup.pending.load(Ordering::SeqCst) {
            let Some(mut w) = self.writer.try_lock() else {
                return;
            };
            self.branching
                .writer_cleanup
                .pending
                .store(false, Ordering::SeqCst);
            self.apply_branch_writer_cleanup(&mut w);
            drop(w);
        }
    }

    fn guarded_writer(&self) -> WriterLockGuard<'_> {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        let mut w = self.lock_writer_mutex();
        self.drain_group(&mut w, None).ok();
        w
    }

    /// [`guarded_writer`](Self::guarded_writer) for an operation that can fail, which
    /// does not wait for application code (see
    /// [`wait_writer_mutex`](Self::wait_writer_mutex)).
    fn admitted_writer(&self) -> Result<WriterLockGuard<'_>> {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        let mut w = self.wait_writer_mutex()?;
        self.drain_group(&mut w, None).ok();
        Ok(w)
    }

    /// Run `opts.before_publish` under the scoped lock hierarchy:
    /// 1. Ordinary hooks (`PublishHook::new`) run before `metadata_publish_gate`, so
    ///    hold-taking hooks (jobs, evidence) never invert lock order with branch deletion.
    /// 2. Only when a branch-metadata phase (`PublishHook::branch_metadata`) is present is
    ///    `BranchSet::metadata_publish_gate.read_arc()` acquired and returned to be held
    ///    across publication, keeping ordinary `CommitGuard::committed` and preview
    ///    callbacks outside the family-wide metadata gate.
    pub(crate) fn check_publish_gated(
        &self,
        opts: &crate::guard::WriteOptions,
    ) -> Result<Option<parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, ()>>> {
        opts.check()?;
        if let Some(hook) = &opts.before_publish {
            hook.run_ordinary()?;
            opts.check()?;
        }
        let has_branch_metadata = opts
            .before_publish
            .as_ref()
            .is_some_and(|h| h.has_branch_metadata());
        if !has_branch_metadata {
            self.check_branch_writable()?;
            return Ok(None);
        }
        let gate = self
            .branching
            .set()
            .map(|s| s.metadata_publish_gate.read_arc());
        self.check_branch_writable()?;
        if let Some(hook) = &opts.before_publish {
            hook.run_branch_metadata()?;
        }
        opts.check()?;
        Ok(gate)
    }

    /// The check of the planner's mapped statistics that the first query would otherwise
    /// run, for a server to run on another thread. `None` when the current generation has
    /// none mapped or they are checked already. It asks its argument now and then whether to
    /// stop, and returns whether the statistics are valid, or `None` when it stopped. It keeps
    /// neither the store nor its generation alive.
    pub fn statistics_check(
        &self,
    ) -> Option<impl FnOnce(&dyn Fn() -> bool) -> Option<bool> + Send + use<>> {
        self.snapshot().generation.stats.sets_check()
    }

    /// Current read snapshot.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        self.current.load_full()
    }

    pub fn prefixes(&self) -> BTreeMap<String, String> {
        self.prefixes.lock().clone()
    }

    /// Copy the dataset prefixes after `admit` accepts a bound on the bytes of the copy.
    pub(crate) fn prefixes_admitted(
        &self,
        admit: impl FnOnce(u64) -> Result<()>,
    ) -> Result<BTreeMap<String, String>> {
        let prefixes = self.prefixes.lock();
        let text: u64 = prefixes
            .iter()
            .map(|(name, iri)| (name.len() + iri.len()) as u64)
            .sum();
        let nodes = sparkles_budget::sizes::btree_map_bytes::<String, String>(prefixes.len());
        admit(text.saturating_add(nodes as u64))?;
        Ok(prefixes.clone())
    }

    /// Copy the dataset prefixes under the caller's preparation controls.
    /// Admission runs before each copy while the prefix map is locked.
    pub fn prefixes_with(
        &self,
        preparation: &crate::access::Preparation,
        mut admit: impl FnMut(&str, &str) -> Result<()>,
    ) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for (name, iri) in preparation.lock(&self.prefixes)?.iter() {
            admit(name, iri)?;
            out.insert(name.clone(), iri.clone());
        }
        Ok(out)
    }

    /// Copy query parameter prefixes under the same admission as the bindings.
    pub(crate) fn binding_prefixes(
        &self,
        held: &mut crate::access::Reservation,
    ) -> Result<BTreeMap<String, String>> {
        // The fixed standard prefix set has eleven short entries.
        held.grow_by(4096)?;
        let mut prefixes = crate::io::standard_prefixes();
        let prep = held.preparation().clone();
        for (name, ns) in prep.lock(&self.prefixes)?.iter() {
            held.grow_by((128 + name.len() + ns.len()) as u64)?;
            prefixes.insert(name.clone(), ns.clone());
        }
        Ok(prefixes)
    }
}

type PublishReadGuard = parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, ()>;
pub(super) struct BranchPublishFence {
    _guard: PublishReadGuard,
    _local: Option<tier::LocalOnly>,
}

/// Read guards held across a commit's durable write point and dropped immediately
/// afterward (before `CommitGuard::committed` or waiting on an earlier publishing
/// group prefix). Field order guarantees `liveness` (`publish_fence`) drops before
/// `metadata` (`metadata_publish_gate`), reversing acquisition order.
#[derive(Default)]
struct PublishFences {
    liveness: Option<BranchPublishFence>,
    _metadata: Option<PublishReadGuard>,
}

/// Outcome of evaluating `Store::prefix_filter` outside store/branch locks on a single
/// snapshot of currently unbound and unremoved candidate keys.
pub(super) struct PrefixFilterEval {
    filter_gen: u64,
    filtered: bool,
    allowed: BTreeSet<String>,
    rejected: BTreeSet<String>,
}

impl Store {
    /// Phase 1 of `before_publish`: run `opts.check()` and any ordinary (non-metadata-gated)
    /// hook without holding `metadata_publish_gate` or `publish_fence`, and fail fast if
    /// the branch is already deleted or retired.
    fn check_publish_ordinary(&self, opts: &crate::guard::WriteOptions) -> Result<()> {
        opts.check()?;
        if let Some(hook) = &opts.before_publish {
            hook.run_ordinary()?;
            opts.check()?;
        }
        self.check_branch_writable()?;
        Ok(())
    }

    /// Phase 2 of `before_publish`: acquire `metadata_publish_gate` (only when a
    /// branch-metadata phase is present), verify branch writability, run the
    /// branch-metadata phase, and acquire this branch's `publish_fence` when
    /// `lock_liveness` is true. On `Err`, neither lock remains held.
    fn lock_publish_fences(
        &self,
        opts: &crate::guard::WriteOptions,
        lock_liveness: bool,
    ) -> Result<PublishFences> {
        let has_branch_metadata = opts
            .before_publish
            .as_ref()
            .is_some_and(|h| h.has_branch_metadata());
        let metadata = if has_branch_metadata {
            let gate = self
                .branching
                .set()
                .map(|s| s.metadata_publish_gate.read_arc());
            self.check_branch_writable()?;
            if let Some(hook) = &opts.before_publish {
                hook.run_branch_metadata()?;
            }
            opts.check()?;
            gate
        } else {
            None
        };
        let liveness = if lock_liveness {
            self.lock_branch_publish_fence()?
        } else {
            self.check_branch_writable()?;
            None
        };
        Ok(PublishFences {
            liveness,
            _metadata: metadata,
        })
    }

    /// Acquire this branch's per-branch publish fence (a no-op `None` on `main` /
    /// standalone stores) and verify the branch is still writable.
    pub(super) fn lock_branch_publish_fence(&self) -> Result<Option<BranchPublishFence>> {
        if self.branching.ident.is_none() {
            return Ok(None);
        }
        let guard = self.branch_publish_fence();
        self.check_branch_writable()?;
        Ok(Some(guard))
    }

    /// [`lock_branch_publish_fence`](Self::lock_branch_publish_fence), waited for in
    /// steps of `poll` for as long as `check` passes.
    pub(super) fn lock_branch_publish_fence_with(
        &self,
        poll: std::time::Duration,
        check: impl Fn() -> Result<()>,
    ) -> Result<Option<BranchPublishFence>> {
        if self.branching.ident.is_none() {
            return Ok(None);
        }
        let guard = loop {
            check()?;
            if let Some(guard) = self.branching.publish_fence.try_read_arc_for(poll) {
                break guard;
            }
        };
        let fence = BranchPublishFence {
            _guard: guard,
            _local: self.tier_binding.as_ref().map(|_| tier::LocalOnly::enter()),
        };
        self.check_branch_writable()?;
        Ok(Some(fence))
    }

    fn branch_publish_fence(&self) -> BranchPublishFence {
        BranchPublishFence {
            _guard: self.branching.publish_fence.read_arc(),
            _local: self.tier_binding.as_ref().map(|_| tier::LocalOnly::enter()),
        }
    }

    /// Evaluate `self.prefix_filter` for candidate prefix keys in `p` that are not
    /// already bound or removed, using a single snapshot of `removed_prefixes` and
    /// `prefixes`, without holding `metadata_publish_gate`, `publish_fence`,
    /// `removed_prefixes`, or `prefixes` across the callback.
    pub(super) fn evaluate_prefix_filter(&self, p: &BTreeMap<String, String>) -> PrefixFilterEval {
        if p.is_empty() {
            return PrefixFilterEval {
                filter_gen: 0,
                filtered: false,
                allowed: BTreeSet::new(),
                rejected: BTreeSet::new(),
            };
        }
        let (filter_gen, filter) = {
            let slot = self.prefix_filter.lock();
            (slot.0, slot.1.clone())
        };
        let Some(f) = filter else {
            return PrefixFilterEval {
                filter_gen,
                filtered: false,
                allowed: BTreeSet::new(),
                rejected: BTreeSet::new(),
            };
        };
        let candidates: Vec<String> = {
            let removed = self.removed_prefixes.lock();
            let cur = self.prefixes.lock();
            p.keys()
                .filter(|k| !cur.contains_key(*k) && !removed.contains(*k))
                .cloned()
                .collect()
        };
        let mut allowed = BTreeSet::new();
        let mut rejected = BTreeSet::new();
        for k in candidates {
            if f(&k) {
                allowed.insert(k);
            } else {
                rejected.insert(k);
            }
        }
        PrefixFilterEval {
            filter_gen,
            filtered: true,
            allowed,
            rejected,
        }
    }

    /// Add the prefixes of loaded data, keeping the ones already defined. A name that the
    /// runtime layer removes, or that the [prefix filter](Self::set_prefix_filter) keeps
    /// for the settings, is left out. Past [`StoreOptions::max_prefixes`], or with a name
    /// or IRI past its length limit, a prefix is left out too (the data is not refused
    /// over its prefixes).
    pub fn add_prefixes(&self, p: BTreeMap<String, String>) -> Result<()> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        self.check_branch_writable()?;
        if p.is_empty() {
            let _fence = self.lock_branch_publish_fence()?;
            if self.prefixes_poisoned.load(Ordering::Acquire) {
                return Err(Error::Poisoned);
            }
            return Ok(());
        }
        // Run user-supplied filter callbacks outside `publish_fence` and prefix locks.
        // If a previously bound name is removed concurrently between filtering and
        // admission (or a filter is newly installed), release locks and re-evaluate so
        // no name can slip past `prefix_filter`.
        const MAX_FILTER_RETRIES: usize = 8;
        for attempt in 0..=MAX_FILTER_RETRIES {
            let eval = self.evaluate_prefix_filter(&p);
            let _fence = self.lock_branch_publish_fence()?;
            let prepared = self.prepare_added_prefixes_checked(
                &p,
                &BTreeSet::new(),
                &eval,
                attempt < MAX_FILTER_RETRIES,
            )?;
            let Some(PreparedPrefixes {
                staged_fence: _,
                _removed,
                mut cur,
                next,
                skipped,
            }) = prepared
            else {
                continue;
            };
            if let Some(next) = next {
                self.save_prefixes(&next)?;
                *cur = next;
                self.bump_query_config_revision();
            }
            drop(cur);
            drop(_removed);
            self.warn_skipped_prefixes(skipped);
            return Ok(());
        }
        Ok(())
    }

    /// Add prefixes whose `prefix_filter` evaluation already ran outside
    /// `metadata_publish_gate` and `publish_fence`. Pass the load kind only
    /// when a transactional source load deferred its protection check.
    pub(super) fn add_prefixes_pre_filtered(
        &self,
        p: &BTreeMap<String, String>,
        filter_eval: &PrefixFilterEval,
        source_load_kind: Option<CommitKind>,
    ) -> Result<()> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let _fence = self.lock_branch_publish_fence()?;
        self.add_prefixes_inner(p, filter_eval, source_load_kind)
    }

    /// Internal counterpart for compaction's generation switch, where liveness is already
    /// held under `publish_fence` and `writer` and `prefix_filter` has been pre-evaluated.
    pub(super) fn add_prefixes_already_fenced(
        &self,
        p: &BTreeMap<String, String>,
        filter_eval: &PrefixFilterEval,
    ) -> Result<()> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        self.add_prefixes_inner(p, filter_eval, None)
    }

    fn add_prefixes_inner(
        &self,
        p: &BTreeMap<String, String>,
        filter_eval: &PrefixFilterEval,
        source_load_kind: Option<CommitKind>,
    ) -> Result<()> {
        if p.is_empty() {
            if self.prefixes_poisoned.load(Ordering::Acquire) {
                return Err(Error::Poisoned);
            }
            return Ok(());
        }
        let PreparedPrefixes {
            staged_fence: _,
            _removed,
            mut cur,
            next,
            skipped,
        } = self.prepare_added_prefixes_with_eval(p, &BTreeSet::new(), filter_eval)?;
        // An otherwise unchanged load may repeat exact source bindings on a
        // protected branch. Compare every declaration while the prefix locks
        // still cover both admission and installation. A filtered or conflicting
        // declaration can leave next empty without being an exact match.
        if let Some(kind) = source_load_kind
            && p.iter().any(|(name, iri)| cur.get(name) != Some(iri))
        {
            self.check_protected(kind)?;
        }
        if let Some(next) = next {
            self.save_prefixes(&next)?;
            *cur = next;
            self.bump_query_config_revision();
        }
        drop(cur);
        drop(_removed);
        self.warn_skipped_prefixes(skipped);
        Ok(())
    }

    pub(super) fn prepare_added_prefixes_with_eval(
        &self,
        p: &BTreeMap<String, String>,
        required: &BTreeSet<String>,
        filter_eval: &PrefixFilterEval,
    ) -> Result<PreparedPrefixes<'_>> {
        Ok(self
            .prepare_added_prefixes_checked(p, required, filter_eval, false)?
            .expect("retry_on_unchecked=false always returns Some"))
    }

    fn prepare_added_prefixes_checked(
        &self,
        p: &BTreeMap<String, String>,
        required: &BTreeSet<String>,
        filter_eval: &PrefixFilterEval,
        retry_on_unchecked: bool,
    ) -> Result<Option<PreparedPrefixes<'_>>> {
        // Acquire `removed_prefixes` before `prefixes` (matching `set_prefix` and
        // `set_prefix_layer`) and retain both guards through admission and publication.
        // User-supplied `prefix_filter` callbacks were evaluated outside all locks.
        let removed = self.removed_prefixes.lock();
        let cur = self.prefixes.lock();
        if self.prefixes_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        // Check the live filter generation and presence (never invoking the callback
        // under lock) so a filter installed or replaced after `evaluate_prefix_filter`
        // ran cannot be bypassed.
        let (live_gen, has_live_filter) = {
            let slot = self.prefix_filter.lock();
            (slot.0, slot.1.is_some())
        };
        let filter_stale = live_gen != filter_eval.filter_gen;
        let mut next: Option<BTreeMap<String, String>> = None;
        let mut skipped = 0usize;
        let required = required.iter().map(|k| (k, &p[k], true));
        let optional = p.iter().map(|(k, v)| (k, v, false));
        for (k, v, required) in required.chain(optional) {
            let map = next.as_ref().unwrap_or(&*cur);
            if let Some(old) = map.get(k) {
                if required && old != v {
                    return Err(Error::Conflict(format!(
                        "prefix {k} is already bound to {old}"
                    )));
                }
                continue;
            }
            if removed.contains(k) {
                if required {
                    return Err(Error::NotPermitted(format!(
                        "prefix {k} is removed or controlled by settings"
                    )));
                }
                continue;
            }
            if has_live_filter {
                if filter_stale {
                    // The installed filter was set or replaced after
                    // `evaluate_prefix_filter` ran; never admit unchecked.
                    if retry_on_unchecked {
                        return Ok(None);
                    }
                    if required {
                        return Err(Error::NotPermitted(format!(
                            "prefix {k} is removed or controlled by settings"
                        )));
                    }
                    continue;
                }
                debug_assert!(filter_eval.filtered);
                if filter_eval.rejected.contains(k) {
                    if required {
                        return Err(Error::NotPermitted(format!(
                            "prefix {k} is removed or controlled by settings"
                        )));
                    }
                    continue;
                }
                if !filter_eval.allowed.contains(k) {
                    // `k` was bound or removed when `evaluate_prefix_filter` ran and
                    // became newly eligible before admission; never admit unchecked.
                    if retry_on_unchecked {
                        return Ok(None);
                    }
                    if required {
                        return Err(Error::NotPermitted(format!(
                            "prefix {k} is removed or controlled by settings"
                        )));
                    }
                    continue;
                }
            }
            if self.prefixes_full(map.len() + removed.len())
                || k.len() > MAX_PREFIX_NAME_BYTES
                || v.len() > MAX_PREFIX_IRI_BYTES
            {
                if required {
                    return Err(Error::invalid(format!(
                        "installing prefix {k} would exceed the prefix limit"
                    )));
                }
                skipped += 1;
                continue;
            }
            next.get_or_insert_with(|| cur.clone())
                .insert(k.clone(), v.clone());
        }
        Ok(Some(PreparedPrefixes {
            staged_fence: None,
            _removed: removed,
            cur,
            next,
            skipped,
        }))
    }

    fn preflight_prefixes_target(&self) -> Result<()> {
        if let Some(root) = &self.root {
            for name in ["prefixes.json", "prefixes.tmp"] {
                let path = root.join(name);
                match std::fs::symlink_metadata(&path) {
                    Ok(meta) if !meta.file_type().is_file() => {
                        return Err(Error::Io(std::io::Error::new(
                            std::io::ErrorKind::IsADirectory,
                            format!("{}: not a regular file", path.display()),
                        )));
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    pub(super) fn stage_prefixes_for_commit(
        &self,
        commit_seq: u64,
        control_seq: Option<u64>,
        next: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.preflight_prefixes_target()?;
        if let Some(root) = &self.root {
            let bytes = if let Some(cseq) = control_seq {
                // Raise `dataset.json`'s `minimumReader` BEFORE writing a v2 staged sidecar
                // so older binaries encounter the compatibility fence before WAL repair or
                // catalog open.
                commit::require_reader(root, STAGED_PREFIXES_V2_READER)?;
                let staged = StagedPrefixesFileV2 {
                    format_version: STAGED_PREFIXES_FORMAT_VERSION,
                    commit_seq,
                    control_seq: cseq,
                    prefixes: next.clone(),
                };
                serde_json::to_vec_pretty(&staged).unwrap()
            } else {
                let staged = StagedPrefixesFileV1 {
                    format_version: STAGED_PREFIXES_FORMAT_VERSION_V1,
                    commit_seq,
                    prefixes: next.clone(),
                };
                serde_json::to_vec_pretty(&staged).unwrap()
            };
            crate::fsutil::write_atomic_via(
                &root.join(STAGED_PREFIXES_FILE),
                &root.join(STAGED_PREFIXES_WRITE_TMP),
                &bytes,
            )?;
            #[cfg(test)]
            staged_prefix_test_hooks::after_stage_rename()?;
            self.failpoint("prefixes-staged");
        }
        Ok(())
    }

    pub(super) fn clear_staged_prefixes(&self) -> Result<()> {
        if let Some(root) = &self.root {
            #[cfg(test)]
            staged_prefix_test_hooks::before_clear_staged()?;
            for name in [STAGED_PREFIXES_WRITE_TMP, STAGED_PREFIXES_FILE] {
                match std::fs::remove_file(root.join(name)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            sync_dir(root)?;
        }
        Ok(())
    }

    pub(super) fn install_staged_prefixes(&self, next: &BTreeMap<String, String>) -> Result<()> {
        self.failpoint("prefixes-before-install");
        self.save_prefixes(next)?;
        self.clear_staged_prefixes()?;
        Ok(())
    }

    fn warn_skipped_prefixes(&self, skipped: usize) {
        if skipped > 0 {
            tracing::warn!(
                target: "sparkles::store",
                "{skipped} prefixes of the loaded data were not added (at most {} per dataset, names of {MAX_PREFIX_NAME_BYTES} bytes, IRIs of {MAX_PREFIX_IRI_BYTES})",
                self.opts.max_prefixes
            );
        }
    }

    /// Set (or replace) one prefix, and clear a removal of its name. Prefixes are
    /// metadata: no commit is made. A new prefix past [`StoreOptions::max_prefixes`] is
    /// refused.
    pub fn set_prefix(&self, prefix: &str, iri: &str) -> Result<()> {
        self.check_writable_role()?;
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        check_prefix(prefix, iri)?;
        let _fence = self.lock_branch_publish_fence()?;
        let mut removed = self.removed_prefixes.lock();
        let mut cur = self.prefixes.lock();
        if self.prefixes_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        if cur.get(prefix).map(String::as_str) == Some(iri) && !removed.contains(prefix) {
            return Ok(());
        }
        let grows = !cur.contains_key(prefix) && !removed.contains(prefix);
        if grows && self.prefixes_full(cur.len() + removed.len()) {
            return Err(Error::invalid(format!(
                "the dataset has {} prefixes, the most allowed; remove one first",
                cur.len() + removed.len()
            )));
        }
        let mut next = cur.clone();
        next.insert(prefix.to_string(), iri.to_string());
        if removed.contains(prefix) {
            let mut r = removed.clone();
            r.remove(prefix);
            self.save_removed_prefixes(&r)?;
            *removed = r;
        }
        self.save_prefixes(&next)?;
        *cur = next;
        self.bump_query_config_revision();
        Ok(())
    }

    /// Remove one prefix binding; returns whether it was bound. A removal of the name
    /// (spec C20) is left as it is.
    pub fn remove_prefix(&self, prefix: &str) -> Result<bool> {
        self.check_writable_role()?;
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let _fence = self.lock_branch_publish_fence()?;
        let mut cur = self.prefixes.lock();
        if self.prefixes_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        if !cur.contains_key(prefix) {
            return Ok(false);
        }
        let mut next = cur.clone();
        next.remove(prefix);
        self.save_prefixes(&next)?;
        *cur = next;
        self.bump_query_config_revision();
        Ok(true)
    }

    /// The prefix names the runtime layer removes (spec C20 §3.2).
    pub fn removed_prefixes(&self) -> BTreeSet<String> {
        self.removed_prefixes.lock().clone()
    }

    /// Replace the runtime layer of the prefixes: the bindings and the removed names
    /// (spec C20 §3.2). A name in both is refused, and so are names and IRIs that
    /// [`set_prefix`](Self::set_prefix) refuses, and a layer of more than
    /// [`StoreOptions::max_prefixes`] entries.
    pub fn set_prefix_layer(
        &self,
        bindings: BTreeMap<String, String>,
        removed: BTreeSet<String>,
    ) -> Result<()> {
        self.check_writable_role()?;
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        for (p, iri) in &bindings {
            check_prefix(p, iri)?;
            if removed.contains(p) {
                return Err(Error::invalid(format!(
                    "the prefix {p:?} is both bound and removed"
                )));
            }
        }
        for p in &removed {
            if p.len() > MAX_PREFIX_NAME_BYTES || !valid_prefix_name(p) {
                return Err(Error::invalid(format!("invalid prefix name {p:?}")));
            }
        }
        let n = bindings.len() + removed.len();
        if self.opts.max_prefixes > 0 && n > self.opts.max_prefixes {
            return Err(Error::invalid(format!(
                "{n} prefixes and removals are more than the {} allowed",
                self.opts.max_prefixes
            )));
        }
        let _fence = self.lock_branch_publish_fence()?;
        let mut cur_removed = self.removed_prefixes.lock();
        let mut cur = self.prefixes.lock();
        if self.prefixes_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        let removals_changed = *cur_removed != removed;
        if removals_changed {
            self.save_removed_prefixes(&removed)?;
            *cur_removed = removed;
        }
        if *cur != bindings {
            // Once removals are visible, a second-file failure is a partial
            // publication even if the filesystem has become read-only.
            self.save_prefixes(&bindings).map_err(|e| match e {
                Error::Io(io) if removals_changed => Error::Io(std::io::Error::other(format!(
                    "prefix removals published but saving bindings failed: {io}"
                ))),
                other => other,
            })?;
            *cur = bindings;
            self.bump_query_config_revision();
        }
        Ok(())
    }

    /// Set which prefix names loaded data may bind (spec C20 §3.4): the server keeps the
    /// names its settings file declares or locks for the dataset.
    pub fn set_prefix_filter(&self, filter: Option<PrefixFilter>) {
        // Release `prefix_filter` before dropping the replaced closure so a destructor
        // that touches this store cannot re-enter the mutex or stall concurrent writers.
        let _old = {
            let mut slot = self.prefix_filter.lock();
            slot.0 = slot.0.wrapping_add(1);
            std::mem::replace(&mut slot.1, filter)
        };
    }

    /// Whether loaded data may bind `prefix`: it is not removed and the filter allows it.
    pub(crate) fn data_may_bind(&self, prefix: &str) -> bool {
        if self.removed_prefixes.lock().contains(prefix) {
            return false;
        }
        let filter = self.prefix_filter.lock().1.clone();
        filter.is_none_or(|f| f(prefix))
    }

    /// Whether `n` prefixes leave no room for another.
    fn prefixes_full(&self, n: usize) -> bool {
        self.opts.max_prefixes > 0 && n >= self.opts.max_prefixes
    }

    fn save_removed_prefixes(&self, p: &BTreeSet<String>) -> Result<()> {
        if let Some(root) = &self.root {
            let path = root.join(REMOVED_PREFIXES_FILE);
            if p.is_empty() {
                match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            } else {
                crate::fsutil::write_setting(&path, &serde_json::to_vec_pretty(p).unwrap())?;
            }
        }
        Ok(())
    }

    fn save_prefixes(&self, p: &BTreeMap<String, String>) -> Result<()> {
        if self.prefixes_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        if let Some(root) = &self.root {
            crate::fsutil::write_setting(
                &root.join("prefixes.json"),
                &serde_json::to_vec_pretty(p).unwrap(),
            )?;
        }
        Ok(())
    }

    /// Begin the (single) write transaction; blocks while another writer is active.
    pub fn write(&self) -> WriteTxn<'_> {
        self.write_as(CommitKind::Transaction)
    }

    /// Begin the write transaction, recording its commit as `kind`.
    pub fn write_as(&self, kind: CommitKind) -> WriteTxn<'_> {
        self.write_with(kind, Default::default())
    }

    /// [`write_as`](Self::write_as) with options for the write guard.
    pub fn write_with(&self, kind: CommitKind, opts: crate::guard::WriteOptions) -> WriteTxn<'_> {
        self.write_acquiring(kind, opts, || Ok(self.lock_writer_mutex()))
            .expect("the writer lock is waited for")
    }

    /// [`write_with`](Self::write_with), which fails with [`Error::WriterBusy`] instead of
    /// waiting for a transaction that itself waits for application code.
    #[doc(hidden)]
    pub fn write_admitted(
        &self,
        kind: CommitKind,
        opts: crate::guard::WriteOptions,
    ) -> Result<WriteTxn<'_>> {
        self.write_acquiring(kind, opts, || self.wait_writer_mutex())
    }

    fn write_acquiring<'a>(
        &'a self,
        kind: CommitKind,
        opts: crate::guard::WriteOptions,
        lock: impl Fn() -> Result<WriterLockGuard<'a>>,
    ) -> Result<WriteTxn<'a>> {
        let waiting = Waiting::new(&self.writers_waiting);
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        let acquire = || -> Result<WriterGuard<'a>> {
            let family = Arc::new(
                self.family
                    .gate
                    .enter(&Default::default())
                    .expect("uncancellable family entry"),
            );
            Ok(WriterGuard {
                guard: lock()?,
                family,
                timing: None,
                range_pins: Vec::new(),
            })
        };
        // Infallible admission still permits local operations if the
        // backend is down. Any missing validation read fails locally.
        let mut guard = self
            .admit_writer(&opts, false, acquire)
            .or_else(|_| acquire())?;
        let idle_group = self.clear_idle_group(&mut guard);
        if !idle_group && !self.speculative_base(kind, &opts, &guard) {
            self.drain_group(&mut guard, None).ok();
        }
        drop(waiting);
        Ok(self.begin(guard, kind, opts, idle_group))
    }

    /// Write transactions waiting for the writer lock right now. A long holder of the
    /// lock, such as an automatic reasoning run, can give way to them.
    pub fn writers_waiting(&self) -> usize {
        self.writers_waiting.load(Ordering::Relaxed)
    }

    /// [`write_with`](Self::write_with), but a write whose `opts` are cancelled or past
    /// their deadline stops waiting for the writer lock (see
    /// [`WriteOptions::check`](crate::guard::WriteOptions::check)).
    pub fn try_write_with(
        &self,
        kind: CommitKind,
        opts: crate::guard::WriteOptions,
    ) -> Result<WriteTxn<'_>> {
        self.check_writable_role()?;
        self.try_write_inner(kind, opts, false)
    }

    fn try_write_inner(
        &self,
        kind: CommitKind,
        opts: crate::guard::WriteOptions,
        pattern: bool,
    ) -> Result<WriteTxn<'_>> {
        self.check_branch_writable()?;
        let mut guard = self.admit_writer(&opts, pattern, || self.raw_writer(&opts))?;
        self.check_branch_writable()?;
        let idle_group = self.clear_idle_group(&mut guard);
        if idle_group {
            if self.group.is_some() {
                opts.check()?;
            }
        } else {
            // A no-wait write needs a durable base and must not park behind a fence.
            // Recheck idle here because a previous fence may have finished since the
            // first check.
            if opts.no_wait
                && let Some(g) = &self.group
            {
                if g.failed() {
                    return Err(Error::Poisoned);
                }
                if !g.idle() {
                    return Err(Error::WriterBusy);
                }
            }
            if !self.speculative_base(kind, &opts, &guard) {
                self.drain_group(&mut guard, Some(&opts))?;
            }
        }
        self.check_write_options(&opts, &mut guard)?;
        if guard.poisoned {
            return Err(Error::Poisoned);
        }
        Ok(self.begin(guard, kind, opts, idle_group))
    }

    /// A healthy idle group stays idle while this caller holds the writer lock and
    /// before it queues its own commit. Only the writer can enqueue, and with no
    /// queued or running fence there is no leader that can fail the group.
    fn clear_idle_group(&self, w: &mut WriterState) -> bool {
        if self.group.as_ref().is_some_and(|g| !g.idle()) {
            return false;
        }
        // Keep the published snapshot as the base after a completed fence.
        w.staged = None;
        true
    }

    /// Enter before any branch writer or lifecycle table lock. Internal shutdown
    /// and nested branch capture use guarded_writer without entering a second time.
    fn shared_family(&self, o: &crate::guard::WriteOptions) -> Result<family::FamilyPermit> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        self.family.gate.enter(o)
    }

    /// The family and writer locks, waited for under the same request controls.
    fn raw_writer(&self, o: &crate::guard::WriteOptions) -> Result<WriterGuard<'_>> {
        self.raw_writer_inner(o, false)
    }

    fn raw_writer_inner(
        &self,
        o: &crate::guard::WriteOptions,
        stop_on_retired: bool,
    ) -> Result<WriterGuard<'_>> {
        let family = Arc::new(self.shared_family(o)?);
        let is_branch = self.branching.ident.is_some();
        let closed = || {
            self.branching.deleted.load(Ordering::Acquire)
                || (stop_on_retired && self.branching.retired.load(Ordering::Acquire))
        };
        let mut w = {
            // counted while it waits, so a long holder of the lock can give way
            let _waiting = Waiting::new(&self.writers_waiting);
            #[cfg(any(test, feature = "failpoints"))]
            self.failpoint("writer-acquiring");
            if o.no_wait {
                o.check()?;
                if closed() {
                    return Err(crate::branch::no_such_branch(&self.branch_name()));
                }
                self.try_lock_writer_mutex().ok_or(Error::WriterBusy)?
            } else if !is_branch
                && o.cancel.is_none()
                && o.cancellation.is_none()
                && o.deadline.is_none()
            {
                self.wait_writer_mutex()?
            } else {
                let poll = if is_branch {
                    std::time::Duration::from_millis(5)
                } else {
                    std::time::Duration::from_millis(20)
                };
                loop {
                    o.check()?;
                    if closed() {
                        return Err(crate::branch::no_such_branch(&self.branch_name()));
                    }
                    if let Some(w) = self.try_lock_writer_mutex_for(poll) {
                        break w;
                    }
                    self.check_writer_callbacks()?;
                }
            }
        };
        if closed() {
            self.apply_branch_writer_cleanup(&mut w);
            return Err(crate::branch::no_such_branch(&self.branch_name()));
        }
        Ok(WriterGuard {
            guard: w,
            family,
            timing: None,
            range_pins: Vec::new(),
        })
    }

    fn lock_writer(&self, o: &crate::guard::WriteOptions) -> Result<WriterGuard<'_>> {
        let mut w = self.raw_writer(o)?;
        self.drain_group(&mut w, Some(o))?;
        self.check_write_options(o, &mut w)?;
        Ok(w)
    }

    /// Bulk publication runs the guard against both the current head and
    /// the rebuilt generation, without first creating a WriteTxn.
    fn bulk_writer(&self, o: &crate::guard::WriteOptions) -> Result<WriterGuard<'_>> {
        let mut w = self.admit_writer(o, false, || self.raw_writer(o))?;
        self.drain_group(&mut w, Some(o))?;
        self.check_write_options(o, &mut w)?;
        Ok(w)
    }

    /// Like [`lock_writer`](Self::lock_writer), but aborts the writer wait immediately
    /// when a branch is retired as well as deleted.
    fn lock_writer_writable(&self, o: &crate::guard::WriteOptions) -> Result<WriterGuard<'_>> {
        let mut w = self.raw_writer_inner(o, true)?;
        self.drain_group(&mut w, Some(o))?;
        self.check_write_options(o, &mut w)?;
        Ok(w)
    }

    /// The write's precondition, checked against the head the transaction starts from:
    /// the speculative head, when group commit has commits written but not yet synced. A
    /// refusal never rests on state that a failed sync could still take back, so one that
    /// the speculative head causes waits for the queue to become durable and is checked
    /// again against the durable head. If the sync fails instead, the write is refused as
    /// poisoned, not as a failed precondition.
    fn check_write_options(
        &self,
        o: &crate::guard::WriteOptions,
        w: &mut WriterState,
    ) -> Result<()> {
        // a dry run reports the precondition with the rest of its preview
        if let Some(p) = &o.precondition
            && o.dry_run.is_none()
        {
            match w.staged.clone() {
                None => p.check(&self.snapshot())?,
                Some(speculative) => {
                    if p.check(&speculative).is_err() {
                        self.drain_group(w, Some(o))?;
                        p.check(&self.snapshot())?;
                    }
                }
            }
        }
        if let Some(m) = &o.message {
            crate::annotations::validate_message(m)?;
        }
        Ok(())
    }

    /// Whether this store groups commits
    /// ([`StoreOptions::group_commit`] on a persistent store).
    pub fn groups_commits(&self) -> bool {
        self.opts.group_commit && self.root.is_some()
    }

    /// The error of a write that may have started from the speculative head of a group
    /// commit, once it is known to rest on durable state: it waits until the commits in
    /// flight are durable, and answers [`Error::Poisoned`] when their sync failed, so a
    /// client is never told that a graph exists, or that its patch does not apply, because
    /// of state that a failed sync took back. Errors that say nothing about the data pass
    /// through at once.
    #[doc(hidden)]
    pub fn after_refusal(&self, e: Error, o: Option<&crate::guard::WriteOptions>) -> Error {
        let Some(group) = &self.group else {
            return e;
        };
        if matches!(
            e,
            Error::Poisoned | Error::Cancelled | Error::Timeout | Error::WriterBusy
        ) {
            return e;
        }
        match group.drain(self, o) {
            Ok(()) => e,
            Err(_) if group.failed() => Error::Poisoned,
            Err(drain) => drain,
        }
    }

    fn drain_group(
        &self,
        w: &mut WriterState,
        o: Option<&crate::guard::WriteOptions>,
    ) -> Result<()> {
        self.finish_group(w, |group| group.drain(self, o))
    }

    /// [`drain_group`](Self::drain_group) that waits for the committers to lead their
    /// fences ([`group::Coordinator::await_led`]) instead of leading one, unless every
    /// committer of the queue has unwound.
    fn settle_group(&self, w: &mut WriterState, o: &crate::guard::WriteOptions) -> Result<()> {
        self.finish_group(w, |group| group.await_led(self, o))
    }

    fn finish_group(
        &self,
        w: &mut WriterState,
        wait: impl FnOnce(&group::Coordinator) -> Result<()>,
    ) -> Result<()> {
        if let Some(group) = &self.group {
            if let Err(e) = wait(group) {
                if group.failed() {
                    w.poisoned = true;
                    let durable = self.current.load().commit;
                    if let Some(head) = self.catalog.lock().get(durable) {
                        w.head = head;
                    }
                    w.staged = None;
                }
                return Err(e);
            }
            w.staged = None;
        }
        Ok(())
    }

    /// Whether a new write transaction may start from the speculative head that group
    /// commit has written but not yet synced. SPARQL updates, Graph Store writes,
    /// uploads and RDF Patches may do so. An update's caller
    /// sees nothing of the state it reads, and its commit fails with its predecessor's.
    /// An explicit transaction hands that state to its caller through
    /// [`WriteTxn::view`] and queries, and could be dropped without committing, so the
    /// caller would have seen data that a failed sync then lost. It waits for the
    /// pending sync instead, and its own commit can still join a group.
    fn speculative_base(
        &self,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        w: &WriterState,
    ) -> bool {
        Self::speculative_kind(kind)
            && self.group_admission(kind, o, w)
            // a guard that keeps one state only is told of each commit before the next is
            // checked, which a speculative chain does not do
            && self.guard().is_none_or(|g| g.speculative())
    }

    /// The writes whose result a caller sees only after the commit is acknowledged, so
    /// that a transaction of this kind can start from the speculative head: SPARQL
    /// Updates, Graph Store writes, uploads and RDF Patches.
    fn speculative_kind(kind: CommitKind) -> bool {
        matches!(
            kind,
            CommitKind::Update
                | CommitKind::GspPut
                | CommitKind::GspPost
                | CommitKind::GspDelete
                | CommitKind::Upload
                | CommitKind::Patch
        )
    }

    fn group_admission(
        &self,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        w: &WriterState,
    ) -> bool {
        self.group_check(kind, o, w, false).is_ok()
    }

    /// `Ok` when a commit with these options may join a group. `Err(None)` when group
    /// commit does not apply (it is off, the store has no WAL, or the write is a dry
    /// run), and `Err(Some(why))` with the first condition that sends the commit down
    /// the ordinary path.
    fn group_check(
        &self,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        w: &WriterState,
        idle_group: bool,
    ) -> std::result::Result<(), Option<Fallback>> {
        use Fallback::*;
        if !self.opts.group_commit || w.wal.is_none() || o.dry_run.is_some() {
            return Err(None);
        }
        let first =
            if w.poisoned || (!idle_group && self.group.as_ref().is_some_and(|g| g.failed())) {
                Some(Poisoned)
            } else if !(kind == CommitKind::Transaction || Self::speculative_kind(kind)) {
                Some(Kind)
            } else if self.active_commit_views().is_some() {
                // the passes need the state before the commit published and their
                // result belongs to this commit alone
                Some(View)
            } else {
                self.index_fallback()
            };
        first.map_or(Ok(()), |f| Err(Some(f)))
    }

    /// Why an index keeps commits out of a group right now (X09 section 17.3). A full-text
    /// index stages each grouped commit's changes and applies them at publication, a
    /// spatial view is carried in each speculative snapshot, and embedding work is
    /// scheduled at publication, so an index in its steady state admits grouping. Its
    /// recovery at open, an online rebuild and a spatial build install a view of their
    /// own, and commits made meanwhile take the ordinary path until they finish.
    fn index_fallback(&self) -> Option<Fallback> {
        #[cfg(feature = "text")]
        {
            if self
                .text_recovery
                .load()
                .as_ref()
                .is_some_and(|job| self.text_recovery_excludes_group(job))
            {
                return Some(Fallback::TextRecovering);
            }
            if let Some(index) = self.text.load().as_ref() {
                if index.retirement_failed() {
                    return Some(Fallback::TextRecovering);
                }
                if index.rebuilding() {
                    return Some(Fallback::TextRebuilding);
                }
            }
        }
        if self.geo.load().is_some() {
            let unavailable = self.current.load().geo.as_ref().is_none_or(|v| {
                matches!(
                    v.state(),
                    crate::geo::IndexState::Building(_) | crate::geo::IndexState::Failed
                )
            });
            if unavailable {
                return Some(Fallback::GeoUnavailable);
            }
        }
        None
    }

    /// A generation holds a volume reservation throughout its build. Check
    /// cancellation and deadlines at every interrupt, but sample external
    /// disk pressure only on the first and every 2,048th subsequent poll
    /// (65,536 rows at the encoder's cadence). Growing the reservation still
    /// checks the ledger immediately, as does the final check before handoff.
    fn build_interrupt(
        &self,
        o: &crate::guard::WriteOptions,
        dir: &Path,
    ) -> Option<crate::builder::InterruptFn> {
        let o = (o.cancel.is_some() || o.cancellation.is_some() || o.deadline.is_some())
            .then(|| o.clone());
        let reserve = self
            .root
            .as_ref()
            .map(|_| self.opts.min_free_disk_bytes.unwrap_or(0));
        if o.is_none() && reserve.is_none() {
            return None;
        }
        let polls = AtomicUsize::new(0);
        let dir = dir.to_path_buf();
        Some(Arc::new(move || {
            if let Some(o) = &o {
                o.check()?;
            }
            if let Some(floor) = reserve
                && polls.fetch_add(1, Ordering::Relaxed).is_multiple_of(2048)
            {
                drop(crate::disk::Reservation::new(&dir, floor, 0)?);
            }
            Ok(())
        }))
    }

    fn check_build_finished(&self, o: &crate::guard::WriteOptions, dir: &Path) -> Result<()> {
        o.check()?;
        // An in-memory store also builds on disk. Other writers can hold
        // reservations on that temporary volume even when our floor is zero.
        let floor = self.opts.min_free_disk_bytes.unwrap_or(0);
        drop(crate::disk::Reservation::new(dir, floor, 0)?);
        Ok(())
    }

    fn reserve_disk(&self, need: u64) -> Result<Option<crate::disk::Reservation>> {
        self.root
            .as_ref()
            .map(|root| {
                crate::disk::Reservation::new(
                    root,
                    self.opts.min_free_disk_bytes.unwrap_or(0),
                    need,
                )
            })
            .transpose()
    }

    /// Persistent stores keep [`StoreOptions::min_free_disk_bytes`] free: `StorageFull`
    /// when writing `need` more bytes would go below it.
    fn check_disk(&self, need: u64) -> Result<()> {
        match (&self.root, self.opts.min_free_disk_bytes) {
            (Some(root), Some(reserve)) => crate::disk::check_reserve(root, reserve, need, true),
            _ => Ok(()),
        }
    }

    /// Before `quads` parsed quads are encoded into a transaction of an in-memory store
    /// (which adds their terms to its vocabulary even if the commit is refused later):
    /// `StorageFull` when their delta alone would pass the limit. A dry run writes
    /// nothing and rolls its terms back, so it is not refused here: the check that first
    /// refuses it, which runs at `stage` among the write's checks, is kept in `early`, and
    /// `with_early_refusal` puts it in the preview, which then reports the refusal and the
    /// sizes the write itself would get.
    fn check_memory_before(
        &self,
        quads: usize,
        reifier_keys: usize,
        o: &crate::guard::WriteOptions,
        stage: crate::preview::RefusalStage,
        early: &mut Option<crate::preview::StorageCheck>,
    ) -> Result<()> {
        if self.root.is_some() || self.opts.max_memory_bytes.is_none() || early.is_some() {
            return Ok(());
        }
        let snap = self.snapshot();
        let now = self.state_memory(&snap.generation, &snap.delta);
        let size = now
            .saturating_add((quads as u64).saturating_mul(DELTA_QUAD_BYTES))
            .saturating_add((reifier_keys as u64).saturating_mul(DELTA_REIFIER_KEY_BYTES));
        // one reading of the configuration's history serves the check and the preview
        let total = self.memory_with_configuration(size)?;
        match self.check_memory_total(total) {
            Err(e) if o.dry_run.is_some() => {
                *early = Some(crate::preview::StorageCheck {
                    refused: Some(e),
                    limit: self.opts.max_memory_bytes,
                    used: None,
                    projected: Some(total),
                    stage,
                });
                Ok(())
            }
            r => r,
        }
    }

    /// The estimated memory of the state of this store that has `delta` over `generation`.
    /// An overlay answers from its own account, and takes the room that its vocabulary
    /// has allocated rather than what its entries fill.
    fn state_memory(&self, generation: &Generation, delta: &Delta) -> u64 {
        let index = generation.disk_bytes();
        let (delta, vocab) = match &self.overlay {
            Some(allocated) => (
                allocated.bytes(),
                generation.dvocab.with(|v| v.physical_bytes()),
            ),
            None => (
                delta_bytes(delta),
                generation.dvocab.with(|v| v.bytes()) as u64,
            ),
        };
        index.saturating_add(delta).saturating_add(vocab)
    }

    /// `size` bytes of data with the retained history of the managed configuration, which
    /// an in-memory store's limit also counts.
    fn memory_with_configuration(&self, size: u64) -> Result<u64> {
        let history = self.family.managed.load();
        let configuration = match history.state.as_deref() {
            Some(crate::managed::ManagedState::Installed(i)) => {
                i.history_memory.as_ref().map_or(0, |m| m.retained())
            }
            _ => 0,
        };
        size.checked_add(configuration)
            .ok_or_else(|| Error::invalid("dataset memory size overflow"))
    }

    /// In-memory stores stay within [`StoreOptions::max_memory_bytes`]: `StorageFull`
    /// when a commit would make the data about `size` bytes.
    fn check_memory(&self, size: u64) -> Result<()> {
        self.check_memory_total(self.memory_with_configuration(size)?)
    }

    /// `StorageFull` when an in-memory store's data with its configuration's history,
    /// `size` bytes, would pass its limit.
    fn check_memory_total(&self, size: u64) -> Result<()> {
        self.admit_private_storage(size)?;
        let size = size.saturating_sub(self.shared_bytes);
        match self.opts.max_memory_bytes {
            Some(max) if self.root.is_none() && size > max => {
                let h = crate::error::human_bytes;
                Err(Error::StorageFull(format!(
                    "the in-memory dataset would grow to about {}, over its limit of {}",
                    h(size),
                    h(max)
                )))
            }
            _ => Ok(()),
        }
    }

    fn begin<'a>(
        &'a self,
        mut guard: WriterGuard<'a>,
        kind: CommitKind,
        opts: crate::guard::WriteOptions,
        idle_group: bool,
    ) -> WriteTxn<'a> {
        if kind == CommitKind::Reason {
            let sample = Arc::new(AtomicU64::new(0));
            *self.reasoning_sample.lock() = Some(sample.clone());
            guard.timing = Some(ReasonWriterTime(
                &self.reasoning_writer_ns,
                std::time::Instant::now(),
                sample,
            ));
        }
        let base = guard.staged.clone().unwrap_or_else(|| self.snapshot());
        // Keep the predecessor's reservation boundary even if this transaction
        // drains the group before admission. Abandoned terms beyond it remain
        // addressable by existing transaction views and need a new reservation.
        let reserved = guard.staged.as_ref().map_or(0, |s| s.dvocab_len);
        let mark = base.generation.dvocab.mark_with_reserved_prefix(reserved);
        let start_bnode = guard.next_bnode;
        WriteTxn {
            _callback_owner: crate::sparql::extensions::WriterOwner::enter(self),
            store: self,
            delta: base.delta.clone(),
            base,
            mark,
            start_bnode,
            private_load: false,
            guard: TxnGuard(Some(guard)),
            idle_group,
            log: Vec::new(),
            bulk: Vec::new(),
            bulk_runs: Vec::new(),
            bulk_runs_rev: 0,
            bulk_drop_graphs: Vec::new(),
            bulk_drop_set: Default::default(),
            bulk_index: None,
            bulk_drop_net_del: 0,
            kind,
            net_ins: 0,
            net_del: 0,
            requested: opts
                .graphs
                .as_ref()
                .and_then(|a| a.triples.as_ref())
                .is_some_and(|t| t.limits_writes())
                .then(Vec::new),
            base_check: None,
            opts,
            writable: Default::default(),
            layer: None,
            force: false,
            merge: None,
            managed: None,
            configuration: crate::history::ConfigurationBinding::LegacyUnbound,
            gate_records_start: None,
            request_marker: None,
            managed_admission: None,
            configuration_expected: matches!(self.family.managed.load().state.as_deref(),
                Some(crate::managed::ManagedState::Installed(i)) if i.configuration_history.is_some()),
            stamp: None,
            control: None,
            staged_prefixes: BTreeMap::new(),
            source_prefixes_only: false,
            prefix_edits: None,
        }
    }

    /// Install (or remove) the write guard run before every commit.
    ///
    /// Call this before any writer exists, or while holding the writer lock through a
    /// drained transaction, as validation configuration changes do. This keeps a
    /// speculative transaction on the guard it began with until its check completes.
    /// If the guard's clean-close callback panics, shutdown revokes retained writers
    /// and finishes buffered output before resuming that panic.
    pub fn set_guard(&self, g: Option<Arc<dyn crate::guard::CommitGuard>>) {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        *self.guard.write() = g;
    }

    pub fn guard(&self) -> Option<Arc<dyn crate::guard::CommitGuard>> {
        self.guard.read().clone()
    }

    /// Install (or remove) the observer told the outcome of every guard decision; it
    /// stays when the guard itself is replaced.
    pub fn set_guard_observer(&self, o: Option<Arc<dyn crate::guard::GuardObserver>>) {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        *self.guard_observer.write() = o;
    }

    /// The dataset's `validation.json` requires a write guard.
    pub fn guard_required(&self) -> bool {
        self.guard_required.load(Ordering::Relaxed)
    }

    /// Say why the guard this dataset requires could not be installed (such as a build
    /// without the validator's feature). Commits refused for want of the guard then
    /// fail with [`Error::GuardMissing`] carrying this reason.
    pub fn set_guard_missing_reason(&self, reason: Option<String>) {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        *self.guard_missing_reason.write() = reason;
    }

    /// Why the guard this dataset requires could not be installed, if it could not.
    pub fn guard_missing_reason(&self) -> Option<String> {
        self.guard_missing_reason.read().clone()
    }

    /// Mark whether this dataset requires a guard (set with its configuration).
    pub fn set_guard_required(&self, required: bool) {
        crate::sparql::extensions::assert_family(self.owner_dataset_id());
        self.guard_required.store(required, Ordering::Relaxed);
    }

    /// Install (or remove) the merge gate checked on merge candidates of branches with
    /// required gate suites (spec C31, roadmap item 1136). A merge looks for the gate on
    /// the dataset's own store and then on the target branch's store, and refuses with
    /// `gate-missing` when a required suite finds neither. The write guard's
    /// `bypass_validation` does not reach this gate.
    pub fn set_merge_gate(&self, g: Option<Arc<dyn crate::guard::MergeGate>>) {
        *self.merge_gate.write() = g;
    }

    /// The installed merge gate, if any.
    pub fn merge_gate(&self) -> Option<Arc<dyn crate::guard::MergeGate>> {
        self.merge_gate.read().clone()
    }

    /// Run the write guard on a candidate commit (writer lock held): `Ok(None)` when no
    /// guard applies, the summary when it passes, [`Error::Rejected`] when it rejects.
    fn run_guard(
        &self,
        base: &Snapshot,
        view: impl FnOnce() -> Arc<Snapshot>,
        kind: CommitKind,
        changes: crate::guard::Changes<'_>,
        opts: &crate::guard::WriteOptions,
        head: u64,
    ) -> Result<Option<Arc<crate::guard::ValidationSummary>>> {
        use crate::guard::{GuardLanguage, GuardMode, GuardStatus, Severity, ValidationSummary};
        let g = self.guard();
        let observer = self.guard_observer.read().clone();
        let language = g.as_ref().map_or(GuardLanguage::Shacl, |g| g.language());
        // a store opened to write without its required guard bypasses it on every write
        let unguarded = g.is_none() && self.guard_required() && self.opts.unvalidated_writes;
        if opts.bypass_validation || unguarded {
            let summary = g.as_ref().map_or_else(
                || {
                    ValidationSummary::empty(
                        GuardStatus::Bypassed,
                        GuardMode::Off,
                        Severity::Violation,
                    )
                },
                |guard| guard.bypass_summary(),
            );
            // a dry run bypasses nothing: the guard, the metrics and the log see no write
            if opts.dry_run.is_some() {
                return Ok(Some(Arc::new(summary)));
            }
            if let Some(g) = &g {
                g.bypassed(head + 1);
            }
            if let Some(o) = &observer
                && (g.is_some() || self.guard_required())
            {
                o.observe(language, kind, Ok(&summary), std::time::Duration::ZERO);
            }
            tracing::warn!(target: "sparkles::store", "a write bypassed write-time validation");
            return Ok(Some(Arc::new(summary)));
        }
        let Some(g) = g else {
            if self.guard_required() && !self.opts.unvalidated_writes {
                return Err(Error::GuardMissing(
                    match self.guard_missing_reason.read().as_deref() {
                        Some(why) => format!(
                            "dataset requires write-time validation (validation.json), and its guard could not be installed: {why}"
                        ),
                        None => "dataset requires write-time validation (validation.json); install its guard (sparkles_shacl::guard::install or sparkles_shex::guard::install) or allow unvalidated writes".into(),
                    },
                ));
            }
            return Ok(None);
        };
        let view = view();
        let t0 = std::time::Instant::now();
        let checked = g.check(&crate::guard::Candidate {
            base,
            view,
            kind,
            changes,
            opts,
        });
        if let Some(o) = &observer
            && opts.dry_run.is_none()
        {
            o.observe(language, kind, checked.as_ref(), t0.elapsed());
        }
        let summary = checked?;
        if summary.status == GuardStatus::Rejected {
            return Err(Error::Rejected(Box::new(crate::guard::Rejection {
                summary,
                head,
                kind,
            })));
        }
        Ok(Some(Arc::new(summary)))
    }

    /// Tell the guard a commit it checked was published.
    fn guard_committed(&self, seq: u64) {
        if let Some(g) = self.guard() {
            g.committed(seq);
        }
    }

    /// Load RDF sources. Small loads, including the first, insert into the delta.
    /// Large loads rebuild the base generation. Use [`compact`](Self::compact) to
    /// build base statistics and segments from a transactional load.
    /// Returns the number of new quads.
    pub fn load(&self, sources: &[Source]) -> Result<u64> {
        let r = self.load_as(sources, CommitKind::Load)?;
        Ok(if r.committed { r.commit.inserted } else { 0 })
    }

    /// [`load`](Self::load), recording the commit as `kind`.
    pub fn load_as(&self, sources: &[Source], kind: CommitKind) -> Result<Receipt> {
        self.load_with(sources, kind, &Default::default())
    }

    /// [`load_as`](Self::load_as) with options for the write guard. The options'
    /// [`load_progress`](crate::guard::WriteOptions::load_progress) observes the load.
    pub fn load_with(
        &self,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
    ) -> Result<Receipt> {
        self.load_counted_with(sources, kind, o)
            .map(|(_, receipt)| receipt)
    }

    /// [`load_with`](Self::load_with) under `ctl` as well. Its flag cancels the load, its
    /// deadline applies unless `o` has an earlier one, and its progress receives the
    /// fraction done with a message that names the phase. An observer that `o` already has
    /// stays in place when `ctl` has no progress.
    pub fn load_with_control(
        &self,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        ctl: &crate::task::Control,
    ) -> Result<Receipt> {
        let cancel = crate::task::Cancellation::from_flags([ctl.cancel.flag()]);
        let mut o = o.clone();
        o.cancellation = Some(match &o.cancellation {
            Some(other) => other.combine(&cancel),
            None => cancel,
        });
        o.deadline = match (o.deadline, ctl.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if ctl.progress.is_some() {
            o.load_progress = Some(crate::task::LoadObserver::from_progress(
                ctl.progress.clone(),
            ));
        }
        self.load_with(sources, kind, &o)
    }

    /// Load the sources and return their parsed quad count, including duplicates,
    /// alongside the receipt. Only a committed receipt counts new insertions.
    pub fn load_counted_with(
        &self,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
    ) -> Result<(u64, Receipt)> {
        self.check_writable_role()?;
        self.load_with_entry_classified(load_plan::Entry::Load, sources, kind, o, None)
            .map_err(SparqlLoadError::into_inner)
    }

    /// Plan a single generated document like the equivalent N-Quads file.
    /// The producer runs once and must not reenter the store. Once the
    /// file estimate selects a rebuild the builder consumes the rest directly.
    #[doc(hidden)]
    pub fn load_mapped_with(
        &self,
        graph: Option<&NamedNode>,
        o: &crate::guard::WriteOptions,
        produce: impl FnOnce(&mut dyn FnMut(Quad) -> Result<()>) -> Result<()>,
    ) -> Result<(u64, Receipt)> {
        self.check_writable_role()?;
        if o.graphs.is_some() || o.dry_run.is_some() {
            return Err(Error::invalid(
                "mapped bulk input requires unrestricted, non-preview writes",
            ));
        }
        // The producer has no size, so there is no fraction before it ends.
        o.track_load(crate::task::LoadInput::default, |o| {
            self.load_mapped(graph, o, produce)
        })
    }

    fn load_mapped(
        &self,
        graph: Option<&NamedNode>,
        o: &crate::guard::WriteOptions,
        produce: impl FnOnce(&mut dyn FnMut(Quad) -> Result<()>) -> Result<()>,
    ) -> Result<(u64, Receipt)> {
        // A rendezvous bounds queued output even while the builder starts.
        // Only an explicit successful end can publish. A producer error or
        // channel disconnect aborts the candidate, including its last batch.
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::sync_channel(0);
            let consumer = scope.spawn(move || self.load_mapped_batches(graph, o, rx));
            let mut batch = Vec::new();
            let mut bytes = 0u64;
            let result = produce(&mut |q| {
                crate::nesting::check_triple_term(&q.object)?;
                bytes = bytes.saturating_add(sparkles_io::jena_formats::nquads_len(&q));
                batch.push(q);
                if batch.len() >= 1024 || bytes >= 256 << 10 {
                    o.check()?;
                    tx.send(Ok((std::mem::take(&mut batch), bytes)))
                        .map_err(|_| Error::Cancelled)?;
                    bytes = 0;
                }
                Ok(())
            });
            if result.is_ok() && !batch.is_empty() {
                let _ = tx.send(Ok((batch, bytes)));
            }
            let _ = tx.send(result.map(|()| (Vec::new(), 0)));
            drop(tx);
            consumer
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    fn load_mapped_batches(
        &self,
        graph: Option<&NamedNode>,
        o: &crate::guard::WriteOptions,
        rx: std::sync::mpsc::Receiver<Result<(Vec<Quad>, u64)>>,
    ) -> Result<(u64, Receipt)> {
        use std::io::Seek;
        struct Size(u64);
        impl load_plan::Sizes for Size {
            fn estimate(&mut self) -> u64 {
                self.0 / load_plan::BYTES_PER_QUAD
            }
            fn exceeds(&mut self, _: u64) -> Result<bool> {
                unreachable!("generated files have a known size")
            }
        }

        let inputs = load_plan::LoadInputs {
            empty_head: self.snapshot().is_empty(),
            sources: 1,
            ..load_plan::LoadInputs::new(load_plan::Entry::Load, self.opts.bulk_threshold)
        };
        // Keep only the undecided prefix, spilling above one MiB even for
        // a very high configured threshold. Count bytes before graph remapping.
        let format = crate::io::RdfFormat::NQuads;
        let mut prefix = oxrdfio::RdfSerializer::from_format(format)
            .for_writer(std::io::BufWriter::new(tempfile::spooled_tempfile(1 << 20)));
        let mut size = Size(0);
        let next = || rx.recv().map_err(|_| Error::Cancelled)?;
        loop {
            let (batch, bytes) = next()?;
            size.0 = size.0.saturating_add(bytes);
            let plan = LoadPlan::choose(&inputs, &mut size)?;
            if plan != LoadPlan::Bulk && !batch.is_empty() {
                for q in batch {
                    prefix.serialize_quad(&q)?;
                }
                continue;
            }
            let mut spool = prefix.finish()?;
            spool.rewind()?;
            let reader = spool.into_inner().map_err(|e| e.into_error())?;
            if plan != LoadPlan::Bulk {
                let source = Source::from_decoded_reader(reader, format, graph.cloned());
                control_streams(std::slice::from_ref(&source), o)?;
                return self
                    .load_planned(
                        load_plan::Entry::Load,
                        &[source],
                        CommitKind::Load,
                        o,
                        None,
                        plan,
                    )
                    .map_err(SparqlLoadError::into_inner);
            }
            return self.load_mapped_bulk(graph, o, |emit| {
                let source = Source::from_decoded_reader(reader, format, None);
                crate::io::parse_source_into(&source, &mut *emit)?;
                let mut rows = batch;
                while !rows.is_empty() {
                    for q in rows {
                        emit(q)?;
                    }
                    rows = next()?.0;
                }
                Ok(())
            });
        }
    }

    fn load_mapped_bulk(
        &self,
        graph: Option<&NamedNode>,
        o: &crate::guard::WriteOptions,
        produce: impl FnOnce(&mut dyn FnMut(Quad) -> Result<()>) -> Result<()>,
    ) -> Result<(u64, Receipt)> {
        crate::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
            let mut w = self.bulk_writer(o)?;
            if w.poisoned {
                return Err(Error::Poisoned);
            }
            let snap = self.snapshot().asserted();
            let bulk = BulkCommit {
                hook: None,
                kind: CommitKind::Load,
                net_del: 0,
                start_len: snap.len(),
                default_graph: graph.is_none(),
                admission: None,
                skip_if_unchanged: false,
                staged_prefixes: BTreeMap::new(),
                required_prefixes: BTreeSet::new(),
                prefix_edits: None,
                drop_all: false,
            };
            let mapped: MappedInput<'_> = Box::new(move |builder| {
                builder.mapped(|emit| produce(&mut |mut q| {
                    if let Some(g) = graph {
                        if q.graph_name.is_default_graph() { q.graph_name = GraphName::NamedNode(g.clone()); }
                    } else if matches!(&q.graph_name, GraphName::NamedNode(n) if n.as_str() == crate::guard::RUNS_GRAPH) {
                        return Ok(());
                    }
                    emit(q)
                }))
            });
            let (rows, receipt, _) = self
                .rebuild_locked_classified(
                    &mut w,
                    &snap,
                    &[],
                    Some(mapped),
                    Vec::new(),
                    Vec::new(),
                    &[],
                    bulk,
                    (None, o),
                )
                .map_err(SparqlLoadError::into_inner)?;
            Ok((rows, receipt))
        })
    }

    /// Load trusted, single-graph N-Triples spools. A resolver can link
    /// blanks produced by a query on this store to their original ids.
    /// Never use a resolver on labels supplied by an RDF client. Other
    /// blanks have the ordinary per-source scope. No transaction view or
    /// newly allocated id escapes before publication.
    pub fn load_graph_with_blank_nodes(
        &self,
        sources: &[Source],
        o: &crate::guard::WriteOptions,
        replace: bool,
        graph: Option<&NamedNode>,
        resolve: impl Fn(&BlankNode) -> Option<Id>,
    ) -> Result<Receipt> {
        self.check_writable_role()?;
        if let Some(access) = &o.graphs {
            match graph {
                Some(n) if !access.writable_iri(n.as_str()) => {
                    return Err(crate::access::GraphAccess::refused_iri(n.as_str()));
                }
                None if !access.writable(None) => {
                    return Err(crate::access::GraphAccess::refused(None));
                }
                _ => {}
            }
        }
        o.track_load(
            || crate::task::LoadInput::of(sources),
            |o| self.load_graph_tracked(sources, o, replace, graph, resolve),
        )
    }

    fn load_graph_tracked(
        &self,
        sources: &[Source],
        o: &crate::guard::WriteOptions,
        replace: bool,
        graph: Option<&NamedNode>,
        resolve: impl Fn(&BlankNode) -> Option<Id>,
    ) -> Result<Receipt> {
        let tracker = o.load_tracker().map(|t| &**t);
        let bulk_add = !replace && self.load_rebuilds(sources, o)?;
        let mut txn = self.try_write_with(CommitKind::Load, o.clone())?;
        let mut early = None;
        let mut prepare = || -> Result<()> {
            let mut target = match graph {
                Some(n) => txn.base.lookup_term(&Term::NamedNode(n.clone())),
                None => Some(Id::DEFAULT_GRAPH),
            };
            if let Some(g) = target {
                txn.check_graph_writable(g)?;
            }
            let mut runs = (replace || bulk_add).then(SortedQuadSpooler::with_defaults);
            let mut parsed = 0usize;
            // the parsed quads that the tracker knows of
            let mut counted = 0usize;
            let mut keys = 0usize;
            for source in sources {
                o.check()?;
                let file = tracker.and_then(|t| t.file(source));
                let mut labels = std::collections::HashMap::new();
                crate::io::parse_source_tracked(source, tracker, |q| {
                    o.check()?;
                    parsed = parsed
                        .checked_add(1)
                        .ok_or_else(|| Error::invalid("load input count overflow"))?;
                    if let Some(t) = tracker
                        && parsed - counted >= TRACK_QUADS
                    {
                        t.encoded((parsed - counted) as u64, file);
                        counted = parsed;
                    }
                    keys = keys
                        .checked_add(parsed_quad_reifier_keys(&q))
                        .ok_or_else(|| Error::invalid("load reifier count overflow"))?;
                    self.check_memory_before(
                        parsed,
                        keys,
                        o,
                        crate::preview::RefusalStage::Parse,
                        &mut early,
                    )?;
                    if q.graph_name.as_ref()
                        != graph.map_or(oxrdf::GraphNameRef::DefaultGraph, |n| n.as_ref().into())
                    {
                        return Err(Error::invalid("lookup source has an unexpected graph"));
                    }
                    let mut remember = |b: &BlankNode| -> Result<()> {
                        if let Some(id) = resolve(b) {
                            txn.check_stored_bnode(id)?;
                            labels.insert(b.as_str().to_owned(), id);
                        }
                        Ok(())
                    };
                    let (mut subject, mut object) = (&q.subject, &q.object);
                    loop {
                        if let NamedOrBlankNode::BlankNode(b) = subject {
                            remember(b)?;
                        }
                        match object {
                            Term::Triple(triple) => {
                                subject = &triple.subject;
                                object = &triple.object;
                            }
                            Term::BlankNode(b) => {
                                remember(b)?;
                                break;
                            }
                            _ => break,
                        }
                    }
                    let ids = txn.encode_quad(&q, &mut labels)?;
                    if target.is_none() {
                        txn.check_graph_writable(ids[3])?;
                        target = Some(ids[3]);
                    }
                    if let Some(spool) = &mut runs {
                        txn.check_base_labels(&ids)?;
                        spool.push_checked(ids, || o.check())?;
                    } else {
                        txn.insert(ids)?;
                    }
                    Ok(())
                })?;
                if let Some(t) = tracker {
                    t.encoded((parsed - counted) as u64, file);
                    counted = parsed;
                }
            }
            if let Some(t) = tracker {
                // Runs can still go through a rebuild, which reports its own phases.
                if runs.is_none() {
                    t.begin(LoadPhase::Writing);
                }
            }
            if let (Some(spool), Some(g)) = (runs, target) {
                let runs = spool.finish_checked(|| o.check())?;
                if replace {
                    txn.replace_graph_runs(g, runs)?;
                } else if !runs.is_empty() {
                    // Append the sorted input without staging a graph drop.
                    // load_rebuilds excludes graph/triple-restricted loads.
                    txn.bulk_runs.push((g, runs));
                    txn.bulk_runs_rev += 1;
                }
            }
            o.check()
        };
        if let Err(error) = prepare() {
            txn.discard_terms()?;
            return Err(error);
        }
        txn.private_load = true;
        with_early_refusal(txn.commit(), early)
    }

    /// Whether [`load_with`](Self::load_with) would load `sources` by a rebuild of the
    /// dataset rather than in a transaction, by the plan it chooses now (spec X16, phase
    /// 4). Streams among the sources are given their decoders and read ahead as far as
    /// the plan needs, as `load_with` reads them, and the bytes read ahead stay in each
    /// source for the parse that follows. A binding that inserts the quads of a small
    /// load itself asks this first, so that it takes the loader's path for a large one.
    pub fn load_rebuilds(
        &self,
        sources: &[Source],
        o: &crate::guard::WriteOptions,
    ) -> Result<bool> {
        Ok(self.source_plan(load_plan::Entry::Load, sources, o, false)? == LoadPlan::Bulk)
    }

    /// [`load_rebuilds`](Self::load_rebuilds) for bytes that a binding holds whole and
    /// loads as it loads a stream. Into an empty dataset, an uncompressed bytes source
    /// counts as a stream whose decoded length is its length, so the plan sizes it without
    /// reading it ahead or copying it. Into a dataset that holds data, every bytes source
    /// is sized as `load_rebuilds` sizes it. A compressed bytes source is sized by its length and its codec's
    /// expansion estimate, as `load_rebuilds` sizes it, and a binding that wants its
    /// decoded length offers it as a stream instead.
    pub fn load_rebuilds_held(
        &self,
        sources: &[Source],
        o: &crate::guard::WriteOptions,
    ) -> Result<bool> {
        Ok(self.source_plan(load_plan::Entry::Load, sources, o, true)? == LoadPlan::Bulk)
    }

    /// Execute a single-operation SPARQL `LOAD` through [`LoadPlan::choose`]: a large
    /// unrestricted load takes the bulk rebuild path and smaller or graph-restricted
    /// loads stay transactional (spec X16, item 846). Returns [`SparqlLoadError`] so the
    /// caller can suppress only source read/decode/parse failures under `LOAD SILENT`.
    pub(crate) fn load_sparql(
        &self,
        source: &Source,
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
    ) -> std::result::Result<Receipt, SparqlLoadError> {
        self.check_writable_role().map_err(SparqlLoadError::Store)?;
        self.load_with_entry_classified(
            load_plan::Entry::SparqlLoad,
            std::slice::from_ref(source),
            kind,
            o,
            hook,
        )
        .map(|(_, receipt)| receipt)
    }

    fn load_with_entry_classified(
        &self,
        entry: load_plan::Entry,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
    ) -> std::result::Result<(u64, Receipt), SparqlLoadError> {
        let allow_source_io = sources
            .iter()
            .all(|s| matches!(s.data, crate::io::SourceData::File(_)));
        o.track_load(
            || crate::task::LoadInput::of(sources),
            |o| {
                let plan = self
                    .source_plan(entry, sources, o, false)
                    .map_err(|e| classify_source_error(e, allow_source_io))?;
                self.load_planned(entry, sources, kind, o, hook, plan)
            },
        )
    }

    /// Seed a test that inspects base files, statistics, or generation-relative
    /// IDs without changing the bulk threshold for the writes under test.
    #[cfg(test)]
    pub(crate) fn load_base(&self, sources: &[Source]) -> Result<u64> {
        self.check_writable_role()?;
        let opts = crate::guard::WriteOptions::default();
        control_streams(sources, &opts)?;
        let (_, receipt) = self
            .load_planned(
                load_plan::Entry::Load,
                sources,
                CommitKind::Load,
                &opts,
                None,
                LoadPlan::Bulk,
            )
            .map_err(SparqlLoadError::into_inner)?;
        Ok(receipt.commit.inserted)
    }

    fn load_planned(
        &self,
        entry: load_plan::Entry,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
        plan: LoadPlan,
    ) -> std::result::Result<(u64, Receipt), SparqlLoadError> {
        if plan == LoadPlan::Bulk {
            // Staging, retries and rollback all release leases. A waiter may
            // synchronously reenter this writer, so defer it past every guard.
            crate::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
                let mut hook = hook;
                if let Some(receipt) = self.load_bulk_staged(entry, sources, kind, o, &mut hook)? {
                    return Ok(receipt);
                }
                if let Some(t) = o.load_tracker() {
                    // A stage that was given up may have read the sources already.
                    t.restart();
                }
                let mut w = self.bulk_writer(o).map_err(SparqlLoadError::Store)?;
                if w.poisoned {
                    return Err(SparqlLoadError::Store(Error::Poisoned));
                }
                let snap = self.snapshot().asserted();
                let bulk = BulkCommit {
                    hook,
                    kind,
                    net_del: 0,
                    start_len: snap.len(),
                    default_graph: sources_reach_default_graph(sources),
                    admission: None,
                    skip_if_unchanged: entry == load_plan::Entry::SparqlLoad,
                    staged_prefixes: BTreeMap::new(),
                    required_prefixes: BTreeSet::new(),
                    prefix_edits: None,
                    drop_all: false,
                };
                let check = (None, o);
                let (input, receipt, _) = self.rebuild_locked_classified(
                    &mut w,
                    &snap,
                    sources,
                    None,
                    Vec::new(),
                    Vec::new(),
                    &[],
                    bulk,
                    check,
                )?;
                Ok((input, receipt))
            })
        } else {
            self.load_transactional(sources, kind, o, hook, plan == LoadPlan::FirstLoad)
        }
    }

    /// A load that stays transactional (small or graph-restricted). The sources are
    /// parsed, and up to [`staged::MAX_STAGED_QUADS`] of their quads prepared, before
    /// the writer lock is taken, so the lock is held to encode and insert them and to
    /// commit (spec R4, Wave 2 item 6). A load with more quads, or whose prepared terms
    /// would pass [`staged::MAX_STAGED_BYTES`], takes the lock once the staging buffer is
    /// full and handles the rest as it reads them, as it did before, so what it buffers
    /// stays bounded. A source that fails to parse still takes the writer and inserts the
    /// quads read before the error, so that a refusal of the write (a poisoned store, a
    /// closed branch, a quad the store refuses) is reported before the source error, as
    /// the unstaged path reports it, and is then rolled back.
    fn load_transactional<'s>(
        &'s self,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
        first_load: bool,
    ) -> std::result::Result<(u64, Receipt), SparqlLoadError> {
        let tracker = o.load_tracker().map(|t| &**t);
        let mut txn: Option<WriteTxn<'s>> = None;
        let mut staged = staged::StagedQuads::new(self);
        let mut labels: Vec<std::collections::HashMap<String, Id>> = Vec::new();
        // the stored blank nodes the sources name, checked before the commit
        let mut stored = std::collections::HashSet::new();
        let mut prefixes = BTreeMap::new();
        let mut parsed = 0usize;
        // the parsed quads that the tracker knows of
        let mut counted = 0usize;
        let mut parsed_reifier_keys = 0usize;
        let mut early = None;
        // a refusal to take the writer lock returns as it is, as it did before staging
        let lock_failed = std::cell::Cell::new(false);
        // Take the writer lock, then encode and insert the staged quads in it, each with
        // the blank node labels of its own source.
        let open = |txn: &mut Option<WriteTxn<'s>>,
                    staged: &mut staged::StagedQuads,
                    labels: &mut Vec<std::collections::HashMap<String, Id>>,
                    staged_sources: &[usize]|
         -> Result<()> {
            if txn.is_none() {
                match self.try_write_with(kind, o.clone()) {
                    Ok(t) => *txn = Some(t),
                    Err(e) => {
                        lock_failed.set(true);
                        return Err(e);
                    }
                }
            }
            let t = txn.as_mut().expect("opened above");
            let same = staged.same_generation(&t.base.generation);
            for (i, q) in staged.quads.iter().enumerate() {
                if i % 4096 == 4095 {
                    o.check()?;
                }
                let ids = t.encode_staged(q, same, &mut labels[staged_sources[i]])?;
                t.insert(ids)?;
            }
            staged.clear();
            Ok(())
        };
        // the source of each staged quad, for its labels
        let mut staged_sources: Vec<usize> = Vec::new();
        let prepared = (|| -> std::result::Result<(), SparqlLoadError> {
            for (n, s) in sources.iter().enumerate() {
                o.check().map_err(SparqlLoadError::Store)?;
                labels.push(std::collections::HashMap::new());
                let file = tracker.and_then(|t| t.file(s));
                let mut sink_err: Option<Error> = None;
                let res = crate::io::parse_source_tracked(s, tracker, |mut q| {
                    let step = (|| -> Result<()> {
                        if s.skip_dump_record(&q) {
                            return o.check();
                        }
                        // An id of another kind is refused here, before the quad can be
                        // inserted with it. Whether the store issued a node is known
                        // only under the writer lock, so that is checked at the end.
                        let mut kinds = Ok(());
                        s.link_stored(&mut q, |label, id| {
                            if kinds.is_ok() {
                                kinds = check_stored_kind(id);
                            }
                            stored.insert(id);
                            if !labels[n].contains_key(label) {
                                labels[n].insert(label.to_owned(), id);
                            }
                        });
                        kinds?;
                        parsed = parsed
                            .checked_add(1)
                            .ok_or_else(|| Error::invalid("load input count overflow"))?;
                        parsed_reifier_keys = parsed_reifier_keys
                            .checked_add(parsed_quad_reifier_keys(&q))
                            .ok_or_else(|| Error::invalid("load reifier count overflow"))?;
                        if parsed % 65_536 == 1 {
                            o.check()?;
                        }
                        if let Some(t) = tracker
                            && parsed - counted >= TRACK_QUADS
                        {
                            t.encoded((parsed - counted) as u64, file);
                            counted = parsed;
                        }
                        let stage = if txn.is_none() {
                            crate::preview::RefusalStage::Prepare
                        } else {
                            crate::preview::RefusalStage::Parse
                        };
                        self.check_memory_before(
                            parsed,
                            parsed_reifier_keys,
                            o,
                            stage,
                            &mut early,
                        )?;
                        if txn.is_none() {
                            // A quad whose borrowed terms already take the batch past the
                            // byte cap is not prepared, so its terms are not copied.
                            let prepared = staged.prepare_within_cap(&q);
                            if let Some(prepared) = prepared {
                                staged.push_prepared(prepared);
                                staged_sources.push(n);
                                if staged.len() >= staged::MAX_STAGED_QUADS {
                                    open(&mut txn, &mut staged, &mut labels, &staged_sources)?;
                                    staged_sources.clear();
                                }
                                return Ok(());
                            }
                            // the quad would take the prepared terms past their byte
                            // cap: it and the rest go through the transaction
                            open(&mut txn, &mut staged, &mut labels, &staged_sources)?;
                            staged_sources.clear();
                        }
                        let t = txn.as_mut().expect("opened above");
                        let ids = t.encode_quad(&q, &mut labels[n])?;
                        t.insert(ids)?;
                        Ok(())
                    })();
                    if let Err(e) = step {
                        sink_err = Some(e);
                        return Err(Error::Cancelled);
                    }
                    Ok(())
                });
                if let Some(e) = sink_err {
                    return Err(SparqlLoadError::Store(e));
                }
                let p = match res {
                    Ok(p) => p,
                    Err(e) => {
                        // The writer's admission and the quads before the error come
                        // first: a refusal of the write wins over the source error.
                        open(&mut txn, &mut staged, &mut labels, &staged_sources)
                            .map_err(SparqlLoadError::Store)?;
                        return Err(classify_source_error(
                            e,
                            matches!(s.data, crate::io::SourceData::File(_)),
                        ));
                    }
                };
                prefixes.extend(p);
                if let Some(t) = tracker {
                    t.encoded((parsed - counted) as u64, file);
                    counted = parsed;
                }
            }
            if txn.is_none() || !staged.is_empty() {
                open(&mut txn, &mut staged, &mut labels, &staged_sources)
                    .map_err(SparqlLoadError::Store)?;
            }
            let t = txn.as_ref().expect("opened above");
            for &id in &stored {
                t.check_stored_bnode(id).map_err(SparqlLoadError::Store)?;
            }
            Ok(())
        })();
        if let Err(load_error) = prepared {
            if lock_failed.get() {
                let err =
                    with_early_refusal::<()>(Err(load_error.into_inner()), early).unwrap_err();
                return Err(SparqlLoadError::Store(err));
            }
            let is_source = matches!(load_error, SparqlLoadError::Source(_));
            let error = load_error.into_inner();
            if let Some(mut txn) = txn {
                // No uncommitted views escape this loader. Remove its terms while
                // holding the writer lock; earlier group-commit terms precede mark.
                if let Err(rollback_error) = txn.base.generation.rollback_dvocab(&txn.mark) {
                    // A partial file rollback may leave append state inconsistent.
                    // Refuse subsequent writes until the store is reopened.
                    txn.guard.poisoned = true;
                    tracing::error!(target: "sparkles::store", "failed load ({error}) could not remove its terms: {rollback_error}");
                    return Err(SparqlLoadError::Store(rollback_error));
                }
                txn.guard.next_bnode = txn.start_bnode;
            }
            return Err(self.classify_refusal_after_drain(is_source, error, o));
        }
        if let Some(t) = tracker {
            t.begin(LoadPhase::Writing);
        }
        let mut txn = txn.expect("the writer lock is taken before the commit");
        // A reviewed write must finish all prefix work under the transaction's
        // publication checks. Even add_prefixes(empty) rechecks branch liveness
        // and could turn an earned receipt into a refusal after a deletion.
        // An unrestricted first file load has always committed even an empty
        // document. Keep that receipt and publish source prefixes with it, so
        // no fallible metadata write follows a successful commit.
        txn.force = first_load;
        if first_load || o.stages_transactional_load_prefixes() {
            txn.stage_prefixes(prefixes);
            txn.source_prefixes_only = !txn.is_dirty();
            return with_early_refusal(txn.commit_with_hook(hook), early)
                .map(|r| (parsed as u64, r))
                .map_err(SparqlLoadError::Store);
        }
        let r = with_early_refusal(txn.commit_with_hook(hook), early)
            .map_err(SparqlLoadError::Store)?;
        self.add_prefixes(prefixes)
            .map_err(SparqlLoadError::Store)?;
        Ok((parsed as u64, r))
    }

    /// Drain group commit after a failed transactional load and classify the resulting
    /// error. A source error that drain turns into a store-level refusal (poisoned,
    /// cancelled, timed out, or busy) becomes [`SparqlLoadError::Store`].
    pub(crate) fn classify_refusal_after_drain(
        &self,
        is_source: bool,
        error: Error,
        o: &crate::guard::WriteOptions,
    ) -> SparqlLoadError {
        let drained = self.after_refusal(error, Some(o));
        if is_source
            && !matches!(
                drained,
                Error::Poisoned | Error::Cancelled | Error::Timeout | Error::WriterBusy
            )
        {
            SparqlLoadError::Source(drained)
        } else {
            SparqlLoadError::Store(drained)
        }
    }

    /// Replace a graph (or the whole dataset) with the contents of `sources` in one
    /// transaction. The sources are parsed completely before anything changes, so a
    /// parse error leaves the data untouched, and readers see either the old or the new
    /// content, never the cleared graph. Returns the number of quads parsed.
    pub fn replace(&self, target: ReplaceTarget, sources: &[Source]) -> Result<u64> {
        Ok(self.replace_as(target, sources, CommitKind::Transaction)?.0)
    }

    /// [`replace`](Self::replace), recording the commit as `kind`; also returns the
    /// receipt.
    pub fn replace_as(
        &self,
        target: ReplaceTarget,
        sources: &[Source],
        kind: CommitKind,
    ) -> Result<(u64, Receipt)> {
        self.replace_with(target, sources, kind, &Default::default())
    }

    /// [`replace_as`](Self::replace_as) with options for the write guard.
    pub fn replace_with(
        &self,
        target: ReplaceTarget,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
    ) -> Result<(u64, Receipt)> {
        self.replace_with_metadata(target, sources, kind, o, None, BTreeMap::new(), None)
    }

    /// Replace graphs and persist related metadata before the same commit is published.
    /// An intent always records a commit, including when the replacement has no RDF
    /// changes. The intent's reader must verify that the commit reached publication.
    #[doc(hidden)]
    pub fn replace_with_intent(
        &self,
        target: ReplaceTarget,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        intent: crate::guard::CommitHook<'_>,
        declared_prefixes: BTreeMap<String, String>,
    ) -> Result<(u64, Receipt)> {
        self.replace_managed(target, sources, kind, o, intent, declared_prefixes, None)
    }

    /// [`replace_with_intent`](Self::replace_with_intent) that may change the graphs of
    /// the capability's owner. With a capability the replacement always goes through a
    /// transaction, which holds the parsed sources in memory.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn replace_managed(
        &self,
        target: ReplaceTarget,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        intent: crate::guard::CommitHook<'_>,
        declared_prefixes: BTreeMap<String, String>,
        capability: Option<crate::managed::ManagedWrite>,
    ) -> Result<(u64, Receipt)> {
        self.replace_with_metadata(
            target,
            sources,
            kind,
            o,
            Some(intent),
            declared_prefixes,
            capability,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn replace_with_metadata(
        &self,
        target: ReplaceTarget,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
        declared_prefixes: BTreeMap<String, String>,
        capability: Option<crate::managed::ManagedWrite>,
    ) -> Result<(u64, Receipt)> {
        self.check_writable_role()?;
        if let Some(a) = &o.graphs {
            // the target is checked before it is looked up, so the answer does not
            // depend on whether it exists
            match &target {
                ReplaceTarget::Default if !a.writable(None) => {
                    return Err(crate::access::GraphAccess::refused(None));
                }
                ReplaceTarget::Named(n) if !a.writable_iri(n.as_str()) => {
                    return Err(crate::access::GraphAccess::refused_iri(n.as_str()));
                }
                ReplaceTarget::All
                    if !(a.read.is_all() && a.write.is_all() && a.triples.is_none()) =>
                {
                    return Err(Error::NotPermitted(
                        "replacing the whole dataset needs write access to every graph".into(),
                    ));
                }
                ReplaceTarget::Graphs(gs) => {
                    for g in gs {
                        match g {
                            None if !a.writable(None) => {
                                return Err(crate::access::GraphAccess::refused(None));
                            }
                            Some(n) if !a.writable_iri(n.as_str()) => {
                                return Err(crate::access::GraphAccess::refused_iri(n.as_str()));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        o.track_load(
            || crate::task::LoadInput::of(sources),
            |o| {
                self.replace_tracked(
                    target,
                    sources,
                    kind,
                    o,
                    hook,
                    declared_prefixes,
                    capability,
                )
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn replace_tracked(
        &self,
        target: ReplaceTarget,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
        declared_prefixes: BTreeMap<String, String>,
        capability: Option<crate::managed::ManagedWrite>,
    ) -> Result<(u64, Receipt)> {
        let tracker = o.load_tracker().map(|t| &**t);
        let plan = self.source_plan(load_plan::Entry::Replace, sources, o, false)?;
        // a rebuild carries no capability
        if plan == LoadPlan::Bulk && capability.is_none() {
            return crate::sparql::pool::QueryPool::with_deferred_release_wakes(|| {
                self.replace_bulk(target, sources, kind, o, hook, declared_prefixes)
            });
        }
        let mut parsed = Vec::with_capacity(sources.len());
        let mut prefixes = BTreeMap::new();
        for s in sources {
            o.check()?;
            let (mut quads, p) = if hook.is_some() {
                let mut quads = Vec::new();
                let prefixes = crate::io::parse_source_tracked(s, tracker, |q| {
                    if quads.len().is_multiple_of(1024) {
                        o.check()?;
                    }
                    quads.push(q);
                    Ok(())
                })?;
                (quads, prefixes)
            } else {
                crate::io::parse_to_vec_tracked(s, tracker)?
            };
            quads.retain(|q| !s.skip_dump_record(q));
            if let Some(t) = tracker {
                t.encoded(quads.len() as u64, t.file(s));
            }
            prefixes.extend(p);
            let mut labels = std::collections::HashMap::new();
            for q in &mut quads {
                s.link_stored(q, |label, id| {
                    labels.insert(label.to_owned(), id);
                });
            }
            parsed.push((quads, labels));
        }
        if let Some(t) = tracker {
            t.begin(LoadPhase::Writing);
        }
        // the transaction checks the precondition when it opens, after this check
        let mut early = None;
        let total_quads: usize = parsed.iter().map(|(qs, _)| qs.len()).sum();
        let total_reifier_keys: usize = parsed
            .iter()
            .flat_map(|(qs, _)| qs.iter())
            .map(parsed_quad_reifier_keys)
            .sum();
        self.check_memory_before(
            total_quads,
            total_reifier_keys,
            o,
            crate::preview::RefusalStage::Prepare,
            &mut early,
        )?;
        let mut txn = self.try_write_with(kind, o.clone())?;
        if let Some(capability) = capability {
            txn.set_managed(capability)?;
        }
        txn.force = hook.is_some();
        let view = txn.view();
        let graphs: Vec<Id> = match &target {
            ReplaceTarget::Default => vec![Id::DEFAULT_GRAPH],
            ReplaceTarget::Named(n) => view
                .lookup_term(&Term::NamedNode(n.clone()))
                .into_iter()
                .collect(),
            ReplaceTarget::All => {
                let mut v = view.graph_ids()?;
                v.push(Id::DEFAULT_GRAPH);
                v
            }
            ReplaceTarget::Graphs(gs) => gs
                .iter()
                .filter_map(|g| match g {
                    None => Some(Id::DEFAULT_GRAPH),
                    Some(n) => view.lookup_term(&Term::NamedNode(n.clone())),
                })
                .collect(),
        };
        let mut ids = Vec::new();
        for (quads, labels) in &mut parsed {
            o.check()?;
            for &id in labels.values() {
                txn.check_stored_bnode(id)?;
            }
            for q in quads.iter() {
                ids.push(txn.encode_quad(q, labels)?);
            }
        }
        // Only the old quads the new content lacks are deleted, and inserting a quad
        // the graph still has changes nothing, so the transaction logs the difference
        // alone. The result is the same as clearing the graphs first.
        let keep: rustc_hash::FxHashSet<[Id; 4]> = ids.iter().copied().collect();
        // a view that hides triples replaces the ones it sees, and leaves the rest
        let read = txn.read_view()?;
        for g in graphs {
            for (i, k) in read.scan_keys(Perm::Gspo, &[g.0])?.into_iter().enumerate() {
                if i % 65_536 == 65_535 {
                    o.check()?;
                }
                let q = Perm::Gspo.to_quad(&k);
                if !keep.contains(&q) {
                    txn.delete(q)?;
                }
            }
        }
        drop(keep);
        let n = ids.len() as u64;
        txn.insert_bulk(ids)?;
        if hook.is_some() {
            let required = declared_prefixes.keys().cloned().collect();
            prefixes.extend(declared_prefixes);
            txn.stage_prefixes(prefixes);
            let r = with_early_refusal(txn.commit_with_required_prefixes(hook, required), early)?;
            return Ok((n, r));
        }
        // As for a transactional load, a write bound to its branch finishes its prefix
        // work under the publication checks, so that a rename or a deletion cannot
        // come between the data and its prefixes.
        if o.stages_transactional_load_prefixes() {
            txn.stage_prefixes(prefixes);
            txn.source_prefixes_only = !txn.is_dirty();
            let r = with_early_refusal(txn.commit(), early)?;
            return Ok((n, r));
        }
        let r = with_early_refusal(txn.commit(), early)?;
        self.add_prefixes(prefixes)?;
        Ok((n, r))
    }

    /// The plan for loading `sources`. With `held` and an empty head, an uncompressed
    /// bytes source counts as a stream whose decoded length is its length (see
    /// [`load_rebuilds_held`](Self::load_rebuilds_held)).
    fn source_plan(
        &self,
        entry: load_plan::Entry,
        sources: &[Source],
        o: &crate::guard::WriteOptions,
        held: bool,
    ) -> Result<LoadPlan> {
        // Every stream checks the write's controls beneath its decoder whichever plan
        // runs, including one whose size the plan never reads.
        control_streams(sources, o)?;
        let empty_head = self.snapshot().is_empty();
        // Held bytes count as a stream only for an empty head, where streams take the
        // small-stream rule. Into a dataset that holds data, they keep the size estimate
        // that `load_with` gives them, so the two plans agree.
        // A small in-memory upload on a pooled server uses the existing
        // small-stream transaction path even when the store is empty.
        // A first row must not require a full builder reservation.
        let held = (held || self.bulk_pool().is_some()) && empty_head;
        // the decoded length of each uncompressed bytes source sized as a stream
        let known = |s: &Source| match &s.data {
            crate::io::SourceData::Bytes(b)
                if held && matches!(s.codec(), Ok(crate::codec::Codec::None)) =>
            {
                Some(b.len() as u64)
            }
            _ => None,
        };
        let held_bytes = sources
            .iter()
            .filter_map(known)
            .fold(0u64, u64::saturating_add);
        let inputs = load_plan::LoadInputs {
            empty_head,
            sources: sources.len(),
            streams: sources
                .iter()
                .filter(|s| {
                    matches!(s.data, crate::io::SourceData::Reader(_)) || known(s).is_some()
                })
                .count(),
            restricted: o.graphs.is_some(),
            ..load_plan::LoadInputs::new(entry, self.opts.bulk_threshold)
        };
        struct SourceSizes<'a> {
            sources: &'a [Source],
            o: &'a crate::guard::WriteOptions,
            held: u64,
        }
        impl load_plan::Sizes for SourceSizes<'_> {
            fn estimate(&mut self) -> u64 {
                estimated_quads(self.sources)
            }
            fn exceeds(&mut self, limit: u64) -> Result<bool> {
                if self.held > limit {
                    return Ok(true);
                }
                streams_exceed(self.sources, limit - self.held, self.o)
            }
        }
        LoadPlan::choose(
            &inputs,
            &mut SourceSizes {
                sources,
                o,
                held: held_bytes,
            },
        )
    }

    /// A large replace: one rebuild that leaves out the target graphs and adds the
    /// sources, parsed as a stream by the bulk builder. Atomic like every rebuild: a parse
    /// error leaves the store as it was.
    fn replace_bulk(
        &self,
        target: ReplaceTarget,
        sources: &[Source],
        kind: CommitKind,
        o: &crate::guard::WriteOptions,
        hook: Option<crate::guard::CommitHook<'_>>,
        declared_prefixes: BTreeMap<String, String>,
    ) -> Result<(u64, Receipt)> {
        let mut w = self.bulk_writer(o)?;
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        let head = self.snapshot();
        let snap = head.asserted();
        let mut graphs: Vec<Id> = match &target {
            ReplaceTarget::Default => vec![Id::DEFAULT_GRAPH],
            ReplaceTarget::Named(n) => snap.lookup_iri(n.as_str()).into_iter().collect(),
            ReplaceTarget::All => {
                let mut v = snap.graph_ids()?;
                v.push(Id::DEFAULT_GRAPH);
                v
            }
            ReplaceTarget::Graphs(gs) => gs
                .iter()
                .filter_map(|g| match g {
                    None => Some(Id::DEFAULT_GRAPH),
                    Some(n) => snap.lookup_iri(n.as_str()),
                })
                .collect(),
        };
        if let Some(layer) = head.derived_layer()
            && graphs.contains(&layer.graph())
        {
            return Err(derived::owned_graph());
        }
        if matches!(target, ReplaceTarget::Graphs(_)) {
            graphs.sort_unstable();
            graphs.dedup();
        }
        let start_len = snap.len();
        // An unrestricted replace of the whole dataset drops every graph of `snap`: its
        // deletions are the snapshot's size, and the build feeds none of the old rows.
        // A restricted caller never reaches here with `All` (the plan keeps it in a
        // transaction), and the check keeps that true if the plan changes.
        let drop_all = matches!(target, ReplaceTarget::All) && o.graphs.is_none();
        let dropped = if drop_all {
            start_len
        } else {
            let mut dropped = 0u64;
            for g in &graphs {
                dropped = dropped
                    .checked_add(snap.count(Perm::Gspo, &[g.0])?)
                    .ok_or_else(|| Error::invalid("bulk deletion count overflow"))?;
            }
            dropped
        };
        let required_prefixes = declared_prefixes.keys().cloned().collect();
        let bulk = BulkCommit {
            hook,
            kind,
            net_del: dropped,
            start_len,
            default_graph: graphs.contains(&Id::DEFAULT_GRAPH)
                || sources_reach_default_graph(sources),
            admission: None,
            skip_if_unchanged: false,
            staged_prefixes: declared_prefixes,
            required_prefixes,
            prefix_edits: None,
            drop_all,
        };
        let check = (None, o);
        // the quads parsed, as a transactional replace counts them
        let (parsed, receipt, _) = self.rebuild_locked(
            &mut w,
            &snap,
            sources,
            Vec::new(),
            Vec::new(),
            &graphs,
            bulk,
            check,
        )?;
        Ok((parsed, receipt))
    }

    /// Compact: merge base ⊕ delta into a new generation. The data does not change, so
    /// neither does the head commit. Writes go on during the build (see
    /// [`compact_with`](Self::compact_with)).
    pub fn compact(&self) -> Result<()> {
        self.compact_with(&CompactOptions::default())?;
        Ok(())
    }

    /// Rebuild with the writer lock held: a bulk commit of a new generation built from
    /// `snap` plus `extra` sources and `extra_quads` (encoded store ids from a bulk write
    /// transaction), less the graphs in `drop_graphs`. A compaction keeps the head and
    /// builds and catches up on its own (see [`compact_with`](Self::compact_with)); both
    /// publish through [`switch_generation`](Self::switch_generation).
    /// Returns the number of quads its sources parsed, duplicates included, the receipt
    /// and the exact published snapshot.
    #[allow(clippy::too_many_arguments)]
    fn rebuild_locked(
        &self,
        w: &mut WriterState,
        snap: &Snapshot,
        extra: &[Source],
        extra_quads: Vec<[Id; 4]>,
        extra_runs: Vec<SortedQuadRuns>,
        drop_graphs: &[Id],
        bulk: BulkCommit<'_>,
        check: RebuildCheck<'_>,
    ) -> Result<(u64, Receipt, Arc<Snapshot>)> {
        self.rebuild_locked_classified(
            w,
            snap,
            extra,
            None,
            extra_quads,
            extra_runs,
            drop_graphs,
            bulk,
            check,
        )
        .map_err(SparqlLoadError::into_inner)
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_locked_classified(
        &self,
        w: &mut WriterState,
        snap: &Snapshot,
        extra: &[Source],
        mapped: Option<MappedInput<'_>>,
        extra_quads: Vec<[Id; 4]>,
        extra_runs: Vec<SortedQuadRuns>,
        drop_graphs: &[Id],
        mut bulk: BulkCommit<'_>,
        check: RebuildCheck<'_>,
    ) -> std::result::Result<(u64, Receipt, Arc<Snapshot>), SparqlLoadError> {
        let (txn_log, o) = check;
        self.check_branch_writable()
            .map_err(SparqlLoadError::Store)?;
        // The graphs it drops are checked here, and its sources are checked quad by quad
        // while the build reads them. When `skip_if_unchanged` is set, branch protection
        // runs only once the built generation is known to change quads.
        let as_new_branch = o.preview_as_new_branch && o.dry_run.is_some();
        if !as_new_branch && !bulk.skip_if_unchanged {
            self.check_protected(bulk.kind)
                .map_err(SparqlLoadError::Store)?;
        }
        let admitted = match bulk.admission.take() {
            Some(admitted) => admitted,
            None => self
                .capture_managed_admission(None)
                .map_err(SparqlLoadError::Store)?,
        };
        admitted
            .admit_ids(snap, drop_graphs.iter().copied(), None)
            .map_err(SparqlLoadError::Store)?;
        let configuration = admitted.configuration;
        let fence = if extra.is_empty() && mapped.is_none() {
            None
        } else {
            admitted.fence().map_err(SparqlLoadError::Store)?
        };
        let started = std::time::Instant::now();
        // the head state before the bulk commit, whose changes the change log records
        let prior = self.snapshot().asserted();
        // A running compaction gives up once this rebuild is going to replace the
        // generation. Under `skip_if_unchanged`, keep the tap alive until the candidate
        // passes the no-change, branch-protection, fit, guard, dry-run and publish
        // checks, so duplicate-only loads and refusals leave an active compaction alone.
        // A dry run replaces nothing, so it leaves the tap alone too.
        if !bulk.skip_if_unchanged && o.dry_run.is_none() {
            w.tap = None;
        }
        let _rebuilding = compaction::Rebuilding::start(&self.compaction.rebuilding);
        let message = match o.message.as_ref() {
            Some(m) => crate::annotations::validate_message(m).map_err(SparqlLoadError::Store)?,
            None => None,
        };
        // a dry run builds and checks the generation, then removes it (see `preview`)
        let dry = o.dry_run.clone();
        if dry.is_none() {
            // the old generation's WAL is the only other copy of the recent commits' ids:
            // the catalog must be durable before it is discarded
            self.catalog.lock().sync().map_err(SparqlLoadError::Store)?;
            // and so must the change log, which recovers its tail from that WAL
            self.sync_change_log().map_err(SparqlLoadError::Store)?;
            // and so must the full-text index, which could otherwise only catch up from it
            #[cfg(feature = "text")]
            if let Some(ti) = self.text.load_full() {
                // the writer lock is held with the group drained (X09 section 17.3), so
                // the index holds no commit above the published head. A leader that failed
                // between the apply and the publication can leave one durable commit
                // applied but unpublished, which is why a failed group is exempt.
                debug_assert!(
                    self.group.as_ref().is_some_and(|g| g.failed())
                        || ti.applied() <= self.current.load().commit
                );
                ti.checkpoint().map_err(SparqlLoadError::Store)?;
            }
        }
        // What a bulk commit into a dataset that is not empty changes: the quads of its
        // sources and of the graphs it drops are collected as the build reads them, up to
        // the change log's limit, so the log need not compare the two states.
        let history_cap = dry.is_none().then(|| self.bulk_change_cap()).flatten();
        let change_cap = history_cap.filter(|_| !prior.is_empty());
        let history_byte_limit =
            history_cap.map_or(0, |_| changelog::change_bytes_for(&self.opts.build));
        let mut change_bytes = history_byte_limit;
        let has_extra_runs = !extra_runs.is_empty();
        let runs_min_len: u64 = extra_runs.iter().fold(0u64, |acc, r| {
            acc.saturating_add(r.exact_len().unwrap_or_else(|| r.min_len()))
        });
        let mut extra_over_cap = change_cap
            .is_some_and(|cap| (extra_quads.len() as u64).saturating_add(runs_min_len) > cap);
        // The guard and preview still get their inputs even when optional
        // history cannot retain a complete set of candidates.
        if change_cap.is_some() && !extra_over_cap {
            let held = extra_runs.iter().filter(|r| !r.is_spilled()).fold(
                extra_quads.capacity().saturating_mul(size_of::<[Id; 4]>()),
                |bytes, r| bytes.saturating_add(r.replay_working_set_bytes()),
            );
            if held > change_bytes {
                extra_over_cap = true;
            } else {
                change_bytes -= held;
            }
        }
        let needs_guard_bulk = drop_graphs.is_empty()
            && !has_extra_runs
            && self.guard().is_some()
            && !o.bypass_validation;
        let keep_extra_after_write = (dry.is_some() && drop_graphs.is_empty() && !has_extra_runs)
            || needs_guard_bulk
            || (change_cap.is_some() && !extra_over_cap);
        // When the bounded changelog is active and graphs are dropped wholesale, collect
        // the dropped rows from `prior` (the committed pre-transaction snapshot) rather
        // than `snap` (`view`), so committed rows deleted earlier in the transaction before
        // `replace_graph_bulk` reverted `self.log` still appear in bounded changelog candidates.
        let mut prior_dropped: Option<Vec<[Id; 4]>> = None;
        if let Some(cap) = change_cap
            && !extra_over_cap
            && !drop_graphs.is_empty()
        {
            // Leave room for both allocations while the vector grows.
            let cap = cap.min((change_bytes / (4 * size_of::<[Id; 4]>())) as u64);
            let mut v = Vec::new();
            let mut over = false;
            let mut since_check = 0usize;
            for &g in drop_graphs {
                if over {
                    break;
                }
                o.check().map_err(SparqlLoadError::Store)?;
                prior
                    .scan_checked(
                        Perm::Gspo,
                        &[g.0],
                        || o.check(),
                        |chunk| {
                            let mut push_dropped = |k: &Key| -> Result<bool> {
                                since_check += 1;
                                if since_check >= INTERRUPT_EVERY as usize {
                                    since_check = 0;
                                    o.check()?;
                                }
                                if (v.len() as u64) < cap {
                                    v.push(Perm::Gspo.to_quad(k));
                                    Ok(true)
                                } else {
                                    over = true;
                                    Ok(false)
                                }
                            };
                            match chunk {
                                Chunk::Block(b, s, e) => {
                                    for i in s..e {
                                        if !push_dropped(&b.key(i))? {
                                            return Ok(false);
                                        }
                                    }
                                }
                                Chunk::Row(k) => {
                                    if !push_dropped(&k)? {
                                        return Ok(false);
                                    }
                                }
                            }
                            Ok(true)
                        },
                    )
                    .map_err(SparqlLoadError::Store)?;
            }
            if !over {
                change_bytes = change_bytes.saturating_sub(v.capacity() * size_of::<[Id; 4]>());
                prior_dropped = Some(v);
            }
        }
        let keep_runs_after_write = has_extra_runs
            && change_cap.is_some()
            && !extra_over_cap
            && (drop_graphs.is_empty() || prior_dropped.is_some());
        let built = self.build_generation_classified(
            w,
            snap,
            GenerationInput {
                mapped,
                extra,
                extra_quads,
                extra_runs,
                keep_extra_after_write,
                keep_runs_after_write,
                drop_graphs,
                drop_all: bulk.drop_all,
                fence,
                change_cap: change_cap.filter(|_| {
                    !extra_over_cap && (drop_graphs.is_empty() || prior_dropped.is_some())
                }),
                change_bytes,
                opts: o,
            },
        )?;
        extra_over_cap |= built.extra_over_cap;
        self.publish_bulk_generation(
            w,
            snap,
            snap,
            built,
            BulkPublish {
                txn_log,
                o,
                as_new_branch,
                bulk,
                configuration,
                started,
                prior,
                message,
                dry,
                history_byte_limit,
                extra_over_cap,
                has_extra_runs,
                drop_graphs,
                prior_dropped,
            },
        )
    }

    /// Check, validate and publish the generation `built` of a bulk commit, with the
    /// writer lock held: the second half of
    /// [`rebuild_locked_classified`](Self::rebuild_locked_classified), which a staged
    /// incremental load shares (see `staged_load`). `snap` is the head the commit
    /// replaces, and `candidate_view` the snapshot whose ids the retained extra quads use
    /// for the change log, which is `snap` unless the quads were staged against a private
    /// fork of its vocabulary.
    fn publish_bulk_generation(
        &self,
        w: &mut WriterState,
        snap: &Snapshot,
        candidate_view: &Snapshot,
        built: BuiltGeneration,
        publish: BulkPublish<'_, '_>,
    ) -> std::result::Result<(u64, Receipt, Arc<Snapshot>), SparqlLoadError> {
        let BuiltGeneration {
            dir,
            name,
            tmp,
            meta,
            sourced,
            change_bytes,
            retained_extra,
            retained_runs,
            extra_over_cap: _,
            parsed,
        } = built;
        let BulkPublish {
            txn_log,
            o,
            as_new_branch,
            bulk,
            configuration,
            started,
            prior,
            message,
            dry,
            history_byte_limit,
            extra_over_cap,
            has_extra_runs,
            drop_graphs,
            prior_dropped,
        } = publish;
        let dropped = if drop_graphs.is_empty() {
            Some(Vec::new())
        } else {
            prior_dropped
        };
        let changes = match txn_log {
            Some(log) if drop_graphs.is_empty() && !has_extra_runs => {
                crate::guard::Changes::Rebuilt {
                    log,
                    bulk: &retained_extra,
                }
            }
            _ => crate::guard::Changes::Unknown,
        };
        let cleanup_dir = |dir: &Path| {
            if self.root.is_some() {
                let _ = std::fs::remove_dir_all(dir);
            }
            self.quota.invalidate();
        };
        let head_seq = w.head.seq;
        let unchanged = bulk.skip_if_unchanged && bulk.net_del == 0 && meta.quads == bulk.start_len;
        if unchanged {
            if let Some(dr) = &dry {
                let mut gen_ = match Generation::open(&dir, &name, self.root.is_some()) {
                    Ok(g) => g,
                    Err(e) => {
                        drop(tmp);
                        cleanup_dir(&dir);
                        return Err(SparqlLoadError::Store(e));
                    }
                };
                gen_._tmp = tmp;
                let gen_ = Arc::new(gen_);
                let candidate = Arc::new(
                    self.snapshot_of(gen_.clone(), head_seq)
                        .cacheable(false)
                        .results(Arc::new(crate::sparql::cache::ResultCache::new(0, 0.0)))
                        .build(),
                );
                let preview = self.preview_bulk(crate::store::preview::BulkPreview {
                    head: w.head,
                    view: snap,
                    candidate: &candidate,
                    commit: None,
                    kind: bulk.kind,
                    changes,
                    txn_log: txn_log.unwrap_or(&[]),
                    drop_graphs,
                    opts: o,
                    dr,
                    validation: None,
                    storage: crate::preview::StorageCheck::default(),
                    message: None,
                });
                drop(candidate);
                drop(gen_);
                cleanup_dir(&dir);
                self.failpoint("before-publish-gate");
                let publish_gate = self
                    .check_publish_gated(o)
                    .map_err(SparqlLoadError::Store)?;
                drop(publish_gate);
                return Err(SparqlLoadError::Store(Error::DryRun(Box::new(
                    preview.map_err(SparqlLoadError::Store)?,
                ))));
            }
            let checked = o.check();
            drop(tmp);
            cleanup_dir(&dir);
            checked.map_err(SparqlLoadError::Store)?;
            let mut combined = meta.prefixes;
            if !bulk.staged_prefixes.is_empty() {
                combined.extend(bulk.staged_prefixes);
            }
            // Evaluate `prefix_filter` BEFORE acquiring `metadata_publish_gate` or
            // `publish_fence` so no user filter callback runs under either gate.
            let filter_rejected = self.evaluate_prefix_filter(&combined);
            self.failpoint("before-publish-gate");
            let _publish_gate = self
                .check_publish_gated(o)
                .map_err(SparqlLoadError::Store)?;
            self.add_prefixes_pre_filtered(&combined, &filter_rejected, None)
                .map_err(SparqlLoadError::Store)?;
            return Ok((
                parsed,
                Receipt {
                    dataset_id: self.owner_dataset_id(),
                    committed: false,
                    commit: w.head,
                    validation: None,
                    annotation: self.annotation(w.head.seq).unwrap_or_default(),
                },
                prior,
            ));
        }
        if bulk.skip_if_unchanged
            && !as_new_branch
            && let Err(e) = self.check_protected(bulk.kind)
        {
            drop(tmp);
            cleanup_dir(&dir);
            return Err(SparqlLoadError::Store(e));
        }
        let Some((seq, inserted)) = head_seq.checked_add(1).zip(
            bulk.start_len
                .checked_sub(bulk.net_del)
                .and_then(|kept| meta.quads.checked_sub(kept)),
        ) else {
            drop(tmp);
            cleanup_dir(&dir);
            return Err(SparqlLoadError::Store(Error::invalid(
                "invalid bulk publication counts",
            )));
        };
        let mut storage = crate::preview::StorageCheck::default();
        let old = snap.generation.dir.as_deref();
        if dry.is_some() {
            storage = self.rebuild_storage(old, &dir);
        }
        let fits = self
            .check_memory(dir_size(&dir))
            .and_then(|_| self.quota.check_rebuild(Some(self.dataset_id()), old, &dir));
        match fits {
            Err(e) if dry.is_some() => storage.refused = Some(e),
            Err(e) => {
                drop(tmp);
                cleanup_dir(&dir);
                return Err(SparqlLoadError::Store(e));
            }
            Ok(()) => {}
        }
        let mut gen_ = match Generation::open(&dir, &name, self.root.is_some()) {
            Ok(g) => g,
            Err(e) => {
                drop(tmp);
                cleanup_dir(&dir);
                return Err(SparqlLoadError::Store(e));
            }
        };
        gen_._tmp = tmp;
        let gen_ = Arc::new(gen_);
        // not a committed state: its result cache is its own and empty
        let candidate = || {
            Arc::new(
                self.snapshot_of(gen_.clone(), head_seq)
                    .cacheable(false)
                    .results(Arc::new(crate::sparql::cache::ResultCache::new(0, 0.0)))
                    .build(),
            )
        };
        // Bulk source quads bypass WriteTxn::insert. Check the built
        // generation against the locked head, including a reconciled stage.
        if self.snapshot().derived_layer().is_some() {
            let view = candidate();
            let checked = view
                .lookup_iri(INFERRED_GRAPH)
                .map_or(Ok(0), |id| view.count(Perm::Gspo, &[id.0]));
            if !matches!(checked, Ok(0)) {
                drop(view);
                drop(gen_);
                cleanup_dir(&dir);
                return Err(SparqlLoadError::Store(
                    checked.err().unwrap_or_else(derived::owned_graph),
                ));
            }
        }
        if dry.is_none() {
            w.next_bnode = w.next_bnode.max(meta.next_bnode);
        }
        // the bulk commit is validated on the built generation against the committed
        // pre-transaction snapshot (`prior`), before anything is published
        let validation = match self.run_guard(&prior, candidate, bulk.kind, changes, o, head_seq) {
            Ok(v) => v,
            Err(Error::Rejected(r)) if dry.is_some() => Some(Arc::new(r.summary)),
            Err(e) => {
                drop(gen_);
                if self.root.is_some() {
                    let _ = std::fs::remove_dir_all(&dir);
                }
                return Err(SparqlLoadError::Store(e));
            }
        };
        let head = CommitInfo {
            seq,
            timestamp_ms: self.commit_time(&w.head),
            kind: bulk.kind,
            inserted,
            deleted: bulk.net_del,
            quads: meta.quads,
            generation: commit::generation_number(&name),
            bulk: true,
            exact: bulk.net_del == 0,
            reconstructed: false,
            default_graph: bulk.default_graph,
            unvalidated: validation
                .as_ref()
                .is_some_and(|v| v.status == crate::guard::GuardStatus::Bypassed),
        };
        if let Some(dr) = &dry {
            let preview = self.preview_bulk(crate::store::preview::BulkPreview {
                head: w.head,
                view: snap,
                candidate: &candidate(),
                commit: Some(head),
                kind: head.kind,
                changes,
                txn_log: txn_log.unwrap_or(&[]),
                drop_graphs,
                opts: o,
                dr,
                validation,
                storage,
                message,
            });
            drop(gen_);
            if self.root.is_some() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            // a walk of the directory during the build counted the candidate
            self.quota.invalidate();
            self.failpoint("before-publish-gate");
            let publish_gate = self
                .check_publish_gated(o)
                .map_err(SparqlLoadError::Store)?;
            drop(publish_gate);
            return Err(SparqlLoadError::Store(Error::DryRun(Box::new(
                preview.map_err(SparqlLoadError::Store)?,
            ))));
        }
        // The views maintained at commit evaluate the built generation before anything of
        // the commit is published. A refusal removes the generation like the guard's.
        let views = match self.active_commit_views() {
            None => None,
            Some(views) => {
                let snapshot = Arc::new(
                    self.snapshot_of(gen_.clone(), head.seq)
                        .cacheable(false)
                        .results(Arc::new(crate::sparql::cache::ResultCache::new(0, 0.0)))
                        .build(),
                );
                let passed = views.maintain(
                    self,
                    &CommitCandidate {
                        base: &prior,
                        snapshot,
                        changes: None,
                        net_changes: head.inserted.saturating_add(head.deleted),
                        opts: o,
                    },
                );
                match passed {
                    Ok(pass) => Some(pass),
                    Err(e) => {
                        drop(gen_);
                        if self.root.is_some() {
                            cleanup_dir(&dir);
                        }
                        return Err(SparqlLoadError::Store(e));
                    }
                }
            }
        };
        // Evaluate user-supplied `prefix_filter` before acquiring `metadata_publish_gate`
        // or `publish_fence` so a blocking filter cannot stall branch deletion/retirement.
        let mut combined_prefixes = meta.prefixes.clone();
        combined_prefixes.extend(bulk.staged_prefixes);
        let filter_eval = self.evaluate_prefix_filter(&combined_prefixes);
        let edit_eval = bulk.prefix_edits.as_ref().map(|e| self.evaluate_edits(e));
        // Phase 1 of `before_publish` (ordinary hooks + controls + fast branch writability)
        // runs outside `metadata_publish_gate` and `publish_fence`.
        self.failpoint("before-publish-gate");
        if let Err(e) = self.check_publish_ordinary(o) {
            drop(gen_);
            if self.root.is_some() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            return Err(SparqlLoadError::Store(e));
        }
        // Prepare the candidate generation files on disk BEFORE arming `CommitIntent`
        // (matching `a_refusal_after_the_commit_intent_retires_it_on_every_path`), while
        // keeping `CommitIntent::persist` and `retire` strictly outside `publish_fence`
        // and `metadata_publish_gate`.
        let mut persistent_wal: Option<(File, u64)> = None;
        if let Some(root) = &self.root {
            let prep_res: std::result::Result<(File, u64), SparqlLoadError> = (|| {
                write_synced(
                    &dir.join("commit.json"),
                    &commit::gen_commit_bytes_for(
                        self.dataset_id(),
                        "bulk",
                        &head,
                        self.configuration_activated(),
                        configuration,
                    ),
                )
                .map_err(SparqlLoadError::Store)?;
                let wal = wal::open_for_append(
                    &dir.join("wal.log"),
                    wal::version_with(self.configuration_activated(), self.control_enabled()),
                )
                .map_err(|e| SparqlLoadError::Store(e.into()))?;
                let wal_size = wal
                    .metadata()
                    .map_err(|e| SparqlLoadError::Store(e.into()))?
                    .len();
                sync_dir(&dir).map_err(SparqlLoadError::Store)?;
                sync_dir(root).map_err(SparqlLoadError::Store)?;
                Ok((wal, wal_size))
            })();
            match prep_res {
                Ok(w_pair) => persistent_wal = Some(w_pair),
                Err(e) => {
                    drop(gen_);
                    cleanup_dir(&dir);
                    return Err(e);
                }
            }
        }
        // Persist any `CommitIntent` OUTSIDE `metadata_publish_gate` and `publish_fence`
        // so callbacks acquiring family hold locks never invert against branch deletion.
        let armed = match self.arm_commit_hook_outer(w, bulk.hook, head.seq, o) {
            Ok(armed) => armed,
            Err(e) => {
                drop(persistent_wal);
                drop(gen_);
                if self.root.is_some() {
                    cleanup_dir(&dir);
                }
                return Err(SparqlLoadError::Store(e));
            }
        };
        // Phase 2: acquire `metadata_publish_gate` (if a branch-metadata hook is present)
        // and `publish_fence`, rechecking branch writability after `CommitIntent::persist`.
        // On refusal, neither gate is held when `armed.retire(w)` runs.
        let fences = match self.lock_publish_fences(o, true) {
            Ok(fences) => fences,
            Err(e) => {
                armed.retire(w, true);
                drop(persistent_wal);
                drop(gen_);
                if self.root.is_some() {
                    cleanup_dir(&dir);
                }
                return Err(SparqlLoadError::Store(e));
            }
        };
        // Prepare any prefixes contributed by sources or `WriteTxn::stage_prefixes` ONLY
        // after generation build, validation guard, dry-run, quota, and `check_publish`
        // have succeeded, and stage them durably before `switch_generation`.
        let prepared = match (&bulk.prefix_edits, &edit_eval) {
            // A patch loads no sources, so the built prefixes are those the dataset had
            // when the build started. The edits apply to the live map instead.
            (Some(edits), Some(eval)) => Some(self.prepare_prefix_edits(edits, eval)),
            _ if !combined_prefixes.is_empty() => Some(self.prepare_added_prefixes_with_eval(
                &combined_prefixes,
                &bulk.required_prefixes,
                &filter_eval,
            )),
            _ => None,
        };
        let mut prepared_prefixes = if let Some(prepared) = prepared {
            match prepared {
                Ok(p) => Some(p),
                Err(e) => {
                    drop(fences);
                    armed.retire(w, true);
                    drop(persistent_wal);
                    drop(gen_);
                    if self.root.is_some() {
                        cleanup_dir(&dir);
                    }
                    return Err(SparqlLoadError::Store(e));
                }
            }
        } else {
            None
        };
        if let Some(prep) = prepared_prefixes.as_mut()
            && let Some(next) = prep.next.clone()
        {
            prep.arm_staged_fence(self);
            if let Err(e) = self.stage_prefixes_for_commit(head.seq, None, &next) {
                let cleaned = self.clear_staged_prefixes().is_ok();
                if cleaned {
                    prep.disarm_staged_fence();
                } else {
                    w.poisoned = true;
                }
                drop(prepared_prefixes);
                drop(fences);
                armed.retire(w, cleaned);
                drop(persistent_wal);
                drop(gen_);
                if self.root.is_some() {
                    cleanup_dir(&dir);
                }
                return Err(SparqlLoadError::Store(e));
            }
        }
        if bulk.skip_if_unchanged {
            w.tap = None;
        }
        let tracked = armed.is_tracked();
        // the commit's message is durable before the switch (no digest: its change
        // set is not at hand)
        let annotation = match self.annotate_checked(&head, message.clone(), || None) {
            Ok(ann) => ann,
            Err((e, ann_rollback_failed)) => {
                let mut cleaned = !ann_rollback_failed;
                if ann_rollback_failed {
                    w.poisoned = true;
                }
                if prepared_prefixes.is_some() {
                    if self.clear_staged_prefixes().is_ok() {
                        if let Some(prep) = prepared_prefixes.as_mut() {
                            prep.disarm_staged_fence();
                        }
                    } else {
                        cleaned = false;
                        w.poisoned = true;
                    }
                }
                drop(prepared_prefixes);
                drop(fences);
                armed.retire(w, cleaned);
                drop(persistent_wal);
                drop(gen_);
                if self.root.is_some() {
                    cleanup_dir(&dir);
                }
                return Err(SparqlLoadError::Store(e));
            }
        };
        if let Some(root) = &self.root {
            let (wal, wal_size) = persistent_wal.expect("persistent bulk prepared wal");
            if let Err(f) = self.switch_generation(w, root, &gen_) {
                w.poisoned |= tracked;
                // If CURRENT may name the candidate, recovery needs the generation,
                // its annotation and its staged prefixes intact.
                if !f.maybe_switched {
                    if self.clear_staged_prefixes().is_ok() {
                        if let Some(prep) = prepared_prefixes.as_mut() {
                            prep.disarm_staged_fence();
                        }
                    } else {
                        w.poisoned = true;
                    }
                    if !annotation.is_empty() && self.undo_annotation(head.seq).is_err() {
                        w.poisoned = true;
                    }
                    // Release the candidate's handles before removing our build.
                    // The next load or compaction will claim the same name.
                    drop(prepared_prefixes);
                    drop(fences);
                    drop(wal);
                    drop(gen_);
                    cleanup_dir(&dir);
                }
                return Err(SparqlLoadError::Store(f.error));
            }
            self.adopt_generation_log(
                w,
                &gen_,
                NextLog {
                    wal: Arc::new(wal),
                    // the new log holds its header record
                    tail: wal::Tail::new(wal_size, wal::HEADER_BYTES),
                    len: wal::HEADER_BYTES,
                    index: wal::WalIndex::new(head.seq),
                    vocab_preallocated: 0,
                },
            );
        }
        // the switch is the commit point: a failure after it leaves the published state
        // behind the durable one, so later writes are refused
        w.head = head;
        if let Some(mut prep) = prepared_prefixes.take() {
            if let Some(next) = prep.next.take() {
                if let Err(e) = self.install_staged_prefixes(&next) {
                    w.poisoned = true;
                    return Err(SparqlLoadError::Store(e));
                }
                prep.disarm_staged_fence();
                *prep.cur = next;
                self.bump_query_config_revision();
            }
            let skipped = prep.skipped;
            drop(prep);
            self.warn_skipped_prefixes(skipped);
        }
        self.compaction
            .bulk_committed(head.seq, head.timestamp_ms, started.elapsed());
        let old = snap.generation.dir.clone();
        let old_name = snap.generation.name.clone();
        let mut new_snap = self
            .snapshot_of(gen_, head.seq)
            .version(snap.version + 1)
            .build();
        self.rebuild_text_locked(&mut new_snap, &prior);
        // the bulk commit's changes, while the state before it is at hand
        let candidates = changelog::BulkCandidates {
            byte_limit: history_byte_limit,
            remaining_bytes: change_bytes,
            sources: sourced.filter(|_| !extra_over_cap),
            dropped,
            view: candidate_view,
            log: txn_log.unwrap_or(&[]),
            bulk: retained_extra,
            bulk_runs: retained_runs,
        };
        let change = self.bulk_change(
            &head,
            message.clone(),
            o.author.clone(),
            &prior,
            &new_snap,
            candidates,
        );
        // a new generation needs its own spatial base
        self.rebuild_geo_locked(&mut new_snap, snap);
        // The bulk commit has no change list, so the tail announces no delta, and it
        // schedules its own index work below.
        let published_snap = Arc::new(new_snap);
        // Register the admitted direct publication tail BEFORE `publish_committed` drops
        // `fences` so branch deletion/retirement waits for `CommitGuard::committed`,
        // snapshot installation, vector rebuild scheduling, and history collection.
        let _publish_tail = self.branching.publish_tails.enter();
        self.publish_committed(Publication::Commit(Committed {
            info: head,
            snapshot: published_snap.clone(),
            configuration,
            log_end: None,
            changes: None,
            change,
            validated: validation.is_some(),
            release_fences: fences,
        }));
        if let Some(views) = views {
            views.published(&published_snap);
        }
        self.disarm_switch(w);
        if tracked {
            w.poisoned = false;
        }
        // and its own vector indexes, built in the background
        self.vectors_switched(snap);
        // a bulk commit has no log to schedule embeddings from
        self.embed_bulk(head.seq);
        // The old generation is kept if history needs it, else removed; open readers
        // keep their mmaps alive.
        if let (Some(root), Some(old)) = (&self.root, old)
            && old.starts_with(root)
            && old != dir
        {
            match &self.history {
                Some(h) => {
                    let mut h = h.lock();
                    let (old_no, new_no) = (
                        commit::generation_number(&old_name),
                        commit::generation_number(&name),
                    );
                    if let Some(g) = h.gens.get_mut(&old_no) {
                        g.end = snap.commit;
                        g.shared.take();
                        g.bytes = dir_size(&g.dir);
                    }
                    h.gens.insert(
                        new_no,
                        crate::history::GenEntry {
                            shared: Default::default(),
                            name: name.clone(),
                            dir: dir.clone(),
                            base: head,
                            end: head.seq,
                            bytes: 0,
                        },
                    );
                    self.collect_locked(&mut h, new_no, head.seq);
                }
                None => {
                    let _ = std::fs::remove_dir_all(old);
                }
            }
        }
        // a linked branch that rebuilt no longer reads its upstream's files
        self.release_link_if_rebuilt();
        // a new generation (and maybe one fewer old one): measure the directory again
        self.quota.invalidate();
        drop(_publish_tail);
        let receipt = Receipt {
            dataset_id: self.owner_dataset_id(),
            committed: true,
            commit: head,
            validation,
            annotation,
        };
        Ok((parsed, receipt, published_snap))
    }

    /// Build the generation of a bulk commit next to the current one: the quads of
    /// `snap` outside the dropped graphs, the encoded extra quads and the sources. A
    /// build that fails removes its directory. Publication-fit checks against the
    /// memory limit and dataset quota run in [`rebuild_locked_classified`] once the
    /// generation is known to be published or previewed as a candidate commit.
    fn build_generation_classified(
        &self,
        w: &mut WriterState,
        snap: &Snapshot,
        input: GenerationInput<'_>,
    ) -> std::result::Result<BuiltGeneration, SparqlLoadError> {
        let GenerationInput {
            mapped,
            extra,
            extra_quads,
            extra_runs,
            keep_extra_after_write,
            keep_runs_after_write,
            drop_graphs,
            drop_all,
            fence,
            change_cap,
            mut change_bytes,
            opts: o,
        } = input;
        let (dir, name, tmp) = match &self.root {
            Some(root) => {
                w.settle_compaction_cleanup(root)
                    .map_err(SparqlLoadError::Store)?;
                // above a number a background compaction is building in
                let n: u32 = snap
                    .generation
                    .name
                    .strip_prefix("gen-")
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(0)
                    .max(self.compaction.reserved.load(Ordering::Relaxed))
                    .checked_add(1)
                    .ok_or_else(|| {
                        SparqlLoadError::Store(Error::invalid("bulk generation number overflow"))
                    })?;
                let name = format!("gen-{n:04}");
                let dir = root.join(&name);
                (dir, name, None)
            }
            None => {
                let t = tempfile::Builder::new()
                    .prefix("sparkles-mem-")
                    .tempdir()
                    .map_err(|e| SparqlLoadError::Store(e.into()))?;
                (t.path().to_path_buf(), "mem".to_string(), Some(t))
            }
        };
        let mut bopts = self.build_options(&snap.generation);
        bopts.first_bnode = w.next_bnode;
        // Known rows and staged runs share the volume with compaction, spill
        // and backups. Revisit the estimate after parsing one-shot readers.
        let estimate = |rows: u64| {
            let base_rows = rows.min(snap.generation.meta.quads);
            compaction::rebuild_disk_need(
                snap.generation.rebuilt_bytes(),
                snap.generation.meta.quads,
                base_rows,
            )
            .saturating_add((rows - base_rows).saturating_mul(load_plan::BYTES_PER_QUAD + 32))
        };
        let existing = if drop_all { 0 } else { snap.len() };
        let incoming = extra_runs.iter().fold(extra_quads.len() as u64, |n, r| {
            n.saturating_add(r.exact_len().unwrap_or_else(|| r.min_len()))
        });
        let rows = existing
            .saturating_add(incoming)
            .saturating_add(estimated_quads(extra));
        let preview_limit = o.dry_run.as_ref().and(o.max_bulk_preview_quads);
        let admit = |count: u64| -> std::result::Result<(), SparqlLoadError> {
            if let Some(limit) = preview_limit
                && count > limit
            {
                return Err(SparqlLoadError::Store(crate::builder::preview_too_large(
                    limit,
                )));
            }
            Ok(())
        };
        // Reject known oversize inputs before staging. Unknown streams are
        // checked in the parser sink before each row reaches the encoder.
        admit(rows)?;
        // Even an in-memory dataset builds in a real temporary directory.
        let volume = crate::disk::Reservation::new(
            self.root.as_deref().unwrap_or(&dir),
            self.opts.min_free_disk_bytes.unwrap_or(0),
            estimate(rows),
        )
        .map_err(SparqlLoadError::Store)?;
        let interrupt = self.build_interrupt(o, &dir);
        let mut sourced: Option<Vec<QuadKey>> = None;
        let mut retained_extra: Vec<[Id; 4]> = Vec::new();
        let mut retained_runs: Vec<SortedQuadRuns> = Vec::new();
        let mut runs_over_cap = false;
        let mut parsed = 0;
        self.failpoint("bulk-before-build-dir");
        let mut created_dir = false;
        let built = (|| -> std::result::Result<_, SparqlLoadError> {
            let mut builder = if let Some(root) = &self.root {
                // Fence creation of the branch-local build directory against forced
                // branch deletion so `Builder::new`'s `create_dir_all` can never
                // recreate a deleted `branches/<id>` directory.
                let _fence = self.branching.sidecar_fence.read();
                self.check_branch_writable()
                    .map_err(SparqlLoadError::Store)?;
                if !root.is_dir() {
                    return Err(SparqlLoadError::Store(crate::branch::no_such_branch(
                        &self.branch_name(),
                    )));
                }
                // A generation that open could not set aside is not ours.
                // Only a successful claim permits cleanup on a later error.
                std::fs::create_dir(&dir).map_err(|e| SparqlLoadError::Store(e.into()))?;
                created_dir = true;
                Builder::admitted(&dir, bopts, self.bulk_pool()).map_err(SparqlLoadError::Store)?
            } else {
                Builder::admitted(&dir, bopts, self.bulk_pool()).map_err(SparqlLoadError::Store)?
            };
            builder = builder.with_volume(volume.building(&dir));
            if !extra_runs.is_empty() {
                builder = builder.with_run_quads(REPLACEMENT_RUN_QUADS);
            }
            if let Some(i) = interrupt.clone() {
                builder = builder.with_interrupt(i);
            }
            let tracker = o.load_tracker();
            builder = builder.with_load_tracker(tracker.cloned());
            if let Some(f) = fence {
                builder = builder.with_graph_fence(f);
            }
            if let Some(cap) = change_cap {
                builder = builder.with_change_tap(cap, change_bytes);
            }
            // A whole-dataset drop reads no old row: no graph of `snap` is walked, and no
            // set of the dropped graphs is built. Many dropped graphs are looked up by
            // hash rather than by a scan per row.
            let dropped: Option<rustc_hash::FxHashSet<Id>> = (!drop_all && drop_graphs.len() > 16)
                .then(|| drop_graphs.iter().copied().collect());
            let check_interrupt = interrupt
                .as_ref()
                .map(|i| i.as_ref() as &(dyn Fn() -> Result<()> + Send + Sync));
            if let Some(t) = tracker {
                t.copying(existing.saturating_add(incoming));
            }
            let runs_total = write_snapshot_with_runs(
                &builder,
                snap,
                drop_all.then_some(&[][..]),
                |q| {
                    Ok(match &dropped {
                        Some(set) => !set.contains(&q[3]),
                        None => !drop_graphs.contains(&q[3]),
                    })
                },
                &extra_quads,
                &extra_runs,
                check_interrupt.map(|f| f as &dyn Fn() -> Result<()>),
            )
            .map_err(SparqlLoadError::Store)?;
            if let Some(t) = tracker {
                t.copied();
            }
            if let Some(cap) = change_cap
                && (extra_quads.len() as u64).saturating_add(runs_total) > cap
            {
                runs_over_cap = true;
            }
            // Release the dropped-graph set before `Builder::finish` allocates sort and
            // permutation buffers. Keep disk-backed `extra_runs` handles (never a copied
            // `Vec<[Id; 4]>`) only when bounded changelog recording may replay them directly;
            // otherwise drop them immediately to reclaim temporary disk space.
            drop(dropped);
            if keep_runs_after_write && !runs_over_cap {
                retained_runs = extra_runs;
            } else {
                drop(extra_runs);
            }
            // Release bulk staging memory before `Builder::finish` allocates sort and
            // permutation buffers whenever no post-build consumer needs the raw slice.
            if keep_extra_after_write && !runs_over_cap {
                retained_extra = extra_quads;
            } else {
                drop(extra_quads);
            }
            let before = builder.input_quads();
            admit(before)?;
            if let Some(limit) = preview_limit {
                builder.cap_preview(limit);
            }
            builder.allow_stored_nodes(self.branching.next_ordinal.load(Ordering::Relaxed));
            builder
                .add_sources_classified(extra)
                .map_err(|(index, e)| match e {
                    crate::builder::AddSourceError::Source(e) => classify_source_error(
                        e,
                        matches!(extra[index].data, crate::io::SourceData::File(_)),
                    ),
                    crate::builder::AddSourceError::Sink(e) => SparqlLoadError::Store(e),
                })?;
            if let Some(produce) = mapped {
                produce(&builder).map_err(SparqlLoadError::Store)?;
            }
            admit(builder.input_quads())?;
            parsed = builder.input_quads() - before;
            builder
                .grow_volume(estimate(builder.input_quads()))
                .map_err(SparqlLoadError::Store)?;
            if let Some((keys, remaining)) = builder.take_tapped(parsed) {
                sourced = Some(keys);
                change_bytes = remaining;
            }
            builder.add_prefixes(self.prefixes());
            let meta = if self.root.is_some() && self.builds_partitioned(&snap.generation, None) {
                let prefer_virtual = self
                    .prefers_virtual_gspo(&snap.generation)
                    .map_err(SparqlLoadError::Store)?;
                builder.finish_partitioned(
                    self.dataset_id(),
                    commit::generation_number(&name),
                    prefer_virtual,
                )
            } else {
                builder.finish()
            }
            .map_err(SparqlLoadError::Store)?;
            // A write stopped while it was built publishes nothing.
            self.check_build_finished(o, &dir)
                .map_err(SparqlLoadError::Store)?;
            Ok(meta)
        })();
        match built {
            Ok(meta) => Ok(BuiltGeneration {
                dir,
                name,
                tmp,
                meta,
                sourced,
                change_bytes,
                retained_extra,
                retained_runs,
                extra_over_cap: runs_over_cap,
                parsed,
            }),
            Err(e) => {
                // the unfinished generation's space is freed now, not at the next rebuild
                if created_dir {
                    let _ = std::fs::remove_dir_all(&dir);
                }
                if let Err(closed) = self.check_branch_writable() {
                    return Err(SparqlLoadError::Store(closed));
                }
                Err(e)
            }
        }
    }

    /// Switch `CURRENT` durably to the generation `name`, the commit point of a bulk
    /// commit and of a compaction. When the write fails and `CURRENT` may name the new
    /// generation, or a read that fails leaves it unknown, the next open may use the new
    /// generation, which lacks the commits this process would make to the old one, so
    /// the writer takes no more.
    fn switch_generation(
        &self,
        w: &mut WriterState,
        root: &Path,
        generation: &Generation,
    ) -> std::result::Result<(), SwitchFailed> {
        let name = generation.name.as_str();
        // The new generation can be a bulk load, compaction, relink or replica
        // adoption. Protect both a branch and its family before CURRENT moves.
        let reader = generation
            .meta
            .required_reader(generation.stats.has_mapped_sets());
        if reader > commit::OLDEST_DATASET_READER {
            self.require_generation_reader(reader)
                .map_err(|error| SwitchFailed {
                    error,
                    maybe_switched: false,
                })?;
        }
        w.settle_compaction_cleanup(root)
            .map_err(|error| SwitchFailed {
                error,
                maybe_switched: false,
            })?;
        // In a store with a control keyspace the checkpoint comes first, since the old
        // log's frames go with its generation. On every persistent store, the writer stays
        // poisoned from the `CURRENT` switch until `self.current` is updated in
        // [`Store::disarm_switch`] so a caught panic during publication callbacks cannot
        // leave subsequent writers appending old-generation IDs to the new generation's WAL.
        let armed = self.control_enabled();
        if armed {
            if let Err(error) = self.checkpoint_control(w) {
                w.poisoned = true;
                return Err(SwitchFailed {
                    error,
                    maybe_switched: false,
                });
            }
            w.poisoned = true;
            self.failpoint("control-switch-armed");
        } else {
            w.poisoned = true;
        }
        let Err(error) = write_atomic(&root.join("CURRENT"), name.as_bytes()) else {
            return Ok(());
        };
        let maybe_switched =
            std::fs::read_to_string(root.join("CURRENT")).map_or(true, |c| c.trim() == name);
        w.poisoned = maybe_switched;
        Err(SwitchFailed {
            error,
            maybe_switched,
        })
    }

    /// End the uncertainty of a generation switch once its snapshot is published.
    fn disarm_switch(&self, w: &mut WriterState) {
        if self.control_enabled() {
            self.failpoint("control-switch-published");
        }
        w.poisoned = false;
    }

    /// Move the writer onto the log of the generation `gen_` that `CURRENT` now names.
    /// The old generation's log and vocabulary take no more writes.
    fn adopt_generation_log(&self, w: &mut WriterState, gen_: &Generation, next: NextLog) {
        // Rebuild and compaction reach this point only after draining the old
        // writer and switching CURRENT successfully, including a control-log switch.
        self.quota
            .set_generation_padding(self.dataset_id(), 0, None);
        w.trim_wal();
        self.snapshot().generation.dvocab.trim();
        self.quota.set_generation_padding(
            self.dataset_id(),
            next.vocab_preallocated,
            gen_.dir.as_deref(),
        );
        w.wal = Some(next.wal);
        w.tail = next.tail;
        w.wal_len = next.len;
        self.wal_end.store(next.len, Ordering::Relaxed);
        *gen_.wal_index.lock() = Some(next.index);
    }

    /// Build the generation directory `gdir` from `snap`: every quad `keep` accepts (of
    /// the graphs `graphs` only, when given), the `prefixes`, and new blank nodes
    /// numbered from `next_bnode` on. Building stops with `507` once the file system
    /// would keep less than `reserve` bytes free. `indexing` is called between writing
    /// the quads and building the indexes. `origin`, the dataset id and generation number
    /// of the result, makes it partitioned.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_from_snapshot(
        &self,
        gdir: &Path,
        snap: &Snapshot,
        graphs: Option<&[u64]>,
        next_bnode: u64,
        reserve: Option<u64>,
        prefixes: BTreeMap<String, String>,
        keep: impl FnMut(&[Id; 4]) -> Result<bool>,
        indexing: impl FnOnce(),
        origin: Option<(uuid::Uuid, u32)>,
    ) -> Result<IndexMeta> {
        let mut bopts = self.build_options(&snap.generation);
        bopts.first_bnode = next_bnode;
        let mut builder = Builder::admitted(gdir, bopts, self.bulk_pool())?;
        let floor = reserve.unwrap_or(0);
        let need = compaction::rebuild_disk_need(
            snap.generation.rebuilt_bytes(),
            snap.generation.meta.quads,
            snap.len(),
        );
        let _volume = crate::disk::Reservation::new(gdir, floor, need)?.building(gdir);
        let dir = gdir.to_path_buf();
        builder = builder.with_interrupt(Arc::new(move || {
            crate::disk::Reservation::new(&dir, floor, 0).map(drop)
        }));
        write_snapshot(&builder, &snap.asserted_view(), graphs, keep, &[])?;
        indexing();
        builder.add_prefixes(prefixes);
        match origin {
            Some((dataset, generation)) => builder.finish_partitioned(
                dataset,
                generation,
                self.prefers_virtual_gspo(&snap.generation)?,
            ),
            None => builder.finish(),
        }
    }

    /// The configuration files of the indexes that a copy of this store rebuilds when
    /// it is opened: `text.json` (full-text search) and `geo.json` (the spatial index),
    /// when they are on. An in-memory store renders them from its running indexes.
    pub(crate) fn index_config_files(&self) -> Result<Vec<(&'static str, Vec<u8>)>> {
        self.index_config_files_with(|path| match std::fs::read(path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        })
    }

    /// [`index_config_files`](Self::index_config_files), with `read` for the files of a
    /// persistent store. It gives `None` for a missing file.
    fn index_config_files_with(
        &self,
        read: impl Fn(&Path) -> Result<Option<Vec<u8>>>,
    ) -> Result<Vec<(&'static str, Vec<u8>)>> {
        let read = |file: &str| match &self.root {
            Some(root) => read(&root.join(file)),
            None => Ok(None),
        };
        let mut out = Vec::new();
        // Persistent copies use the same durable active settings as file backup.
        #[cfg(feature = "text")]
        let text_cfg = if self.root.is_some() {
            read("text.json")?
        } else {
            self.text
                .load()
                .as_ref()
                .map(|ti| serde_json::to_vec_pretty(ti.config()).unwrap())
        };
        #[cfg(not(feature = "text"))]
        let text_cfg = read("text.json")?;
        if let Some(cfg) = text_cfg {
            out.push(("text.json", cfg));
        }
        let geo_cfg = match &self.root {
            Some(_) => read(crate::geo::CONFIG_FILE)?,
            None => self
                .geo_config()
                .map(|c| serde_json::to_vec_pretty(&*c).unwrap()),
        };
        if let Some(cfg) = geo_cfg {
            out.push((crate::geo::CONFIG_FILE, cfg));
        }
        // the vector indexes are built again where the copy opens
        let vector_cfg = self.vector_configs();
        if !vector_cfg.is_empty() {
            let file = crate::vector::VectorConfigFile {
                indexes: vector_cfg,
                ..Default::default()
            };
            out.push((
                crate::vector::config::CONFIG_FILE,
                serde_json::to_vec_pretty(&file).unwrap(),
            ));
        }
        Ok(out)
    }

    /// `forkedFrom` of a database made by [`clone_to`](Self::clone_to) (or restored
    /// from a backup under a new identity).
    pub fn forked_from(&self) -> Option<ForkedFrom> {
        if let Some(f) = self.forked_mem {
            return Some(f);
        }
        let root = self.root.as_ref()?;
        commit::read_forked_from(root).ok().flatten()
    }

    /// `restoredFrom` of a database restored from a backup.
    pub fn restored_from(&self) -> Option<commit::RestoredFrom> {
        let root = self.root.as_ref()?;
        commit::read_restored_from(root).ok().flatten()
    }

    /// Write all quads as N-Quads to `w`.
    pub fn dump_nquads(&self, w: impl Write) -> Result<u64> {
        dump_snapshot(&self.snapshot().without_cache_fill(), w)
    }

    /// Compressed N-Quads backup into `dir` (Fuseki `/$/backup`), with
    /// [`Codec::dump_default`] (zstd, or gzip in builds without zstd). Returns the file path.
    pub fn backup(&self, dir: &Path, name: &str) -> Result<PathBuf> {
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(8);
        self.backup_with(dir, name, Codec::dump_default(), None, threads)
    }

    /// N-Quads backup into `dir` as `{name}_{timestamp}.nq{codec extension}`, written to a
    /// temporary name first so a failed backup leaves no partial file. Returns the path.
    pub fn backup_with(
        &self,
        dir: &Path,
        name: &str,
        codec: Codec,
        level: Option<Level>,
        threads: usize,
    ) -> Result<PathBuf> {
        let ctl = crate::task::Control::none();
        self.backup_controlled(dir, name, codec, level, threads, &ctl)
    }

    /// [`backup_with`](Self::backup_with), reporting the quads written to `ctl`, which can
    /// also stop it.
    pub fn backup_controlled(
        &self,
        dir: &Path,
        name: &str,
        codec: Codec,
        level: Option<Level>,
        threads: usize,
        ctl: &crate::task::Control,
    ) -> Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let ts = crate::builder::now_rfc3339().replace(':', "-");
        let path = dir.join(format!("{name}_{ts}.nq{}", codec.extension()));
        let tmp = tempfile::Builder::new()
            .prefix(".backup-")
            .tempfile_in(dir)?;
        let mut w = codec.writer(
            BufWriter::with_capacity(1 << 20, tmp.as_file()),
            level,
            threads,
        )?;
        dump_snapshot_with(&self.snapshot().without_cache_fill(), &mut w, ctl)?;
        w.finish()?;
        ctl.check()?;
        tmp.as_file().sync_all()?;
        // A cancellation or a deadline that passed during the last writes still leaves no
        // backup behind.
        ctl.check()?;
        tmp.persist(&path).map_err(|e| Error::Io(e.error))?;
        Ok(path)
    }

    /// Write or rebuild the numeric column (`vocab.num`) of the current generation when
    /// it has none in the current format, because an older version built it. The store
    /// opened next uses it. Returns the number of values in it, or `None` when the
    /// generation already uses a current numeric column or the store is in memory. A
    /// generation without numeric terms returns `Some(0)` without writing a sidecar, and
    /// a later call scans its vocabulary again.
    pub fn add_numeric_column(&self) -> Result<Option<u64>> {
        let _w = self.admitted_writer()?;
        let snap = self.snapshot();
        let Some(dir) = snap.generation.dir.as_ref() else {
            return Ok(None);
        };
        snap.generation.vocab.ensure_numeric_column(dir)
    }

    pub fn disk_bytes(&self) -> u64 {
        match &self.root {
            Some(r) => dir_size(r),
            None => 0,
        }
    }

    /// Size of the current generation's write-ahead log, up to the end of its last
    /// commit, without the space preallocated after it (0 for an in-memory store). It is
    /// read without the writer lock.
    pub fn wal_bytes(&self) -> u64 {
        if self.root.is_none() {
            return 0;
        }
        self.wal_end.load(Ordering::Relaxed)
    }

    /// Logical lengths of active files whose unused zero padding is removed
    /// on close. A recovery preview must still verify all bytes after these
    /// ends are zero and recheck the complete, trimmed files offline.
    #[doc(hidden)]
    pub fn recovery_file_ends(&self) -> Result<Vec<(PathBuf, u64)>> {
        self.flush_change_log()?;
        let snapshot = self.snapshot();
        let mut files = Vec::new();
        if let Some(dir) = &snapshot.generation.dir {
            files.push((dir.join("wal.log"), self.wal_bytes()));
            files.push((
                dir.join("delta.vocab"),
                snapshot.generation.dvocab.mark().file_end(),
            ));
        }
        if let Some(log) = &self.changelog
            && let Some(end) = log.open_segment_end()
        {
            files.push(end);
        }
        Ok(files)
    }

    /// Whether the writer has the current log's write-through handle open, so that
    /// small commits into preallocated space use direct writes (for tests).
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn wal_direct_active(&self) -> bool {
        matches!(
            self.lock_writer_mutex().tail.lock().direct,
            wal::Direct::Open(_)
        )
    }

    /// Whether the current generation's delta vocabulary has its write-through handle
    /// open, so that the terms of small commits use direct writes (for tests).
    #[cfg(any(test, feature = "failpoints"))]
    #[doc(hidden)]
    pub fn vocab_direct_active(&self) -> bool {
        self.snapshot().generation.dvocab.direct_active()
    }
}

/// Push the quads of `snap` (of the graphs `graphs` only, when given) for which `keep`
/// returns true, then `extra` (store ids of `snap`), into `builder`. Vocabulary ids are
/// passed as their keys; inline and blank-node ids pass through unchanged, which keeps
/// blank-node identity. Triple-term keys embed their blank-node payloads, so blank
/// nodes inside them keep it too.
fn write_snapshot(
    builder: &Builder,
    snap: &Snapshot,
    graphs: Option<&[u64]>,
    keep: impl FnMut(&[Id; 4]) -> Result<bool>,
    extra: &[[Id; 4]],
) -> Result<()> {
    let _ = write_snapshot_with_runs(builder, snap, graphs, keep, extra, &[], None)?;
    Ok(())
}

/// Rows a sort holds while a graph is replaced from [`SortedQuadRuns`]. The caller spooled
/// its rows to bound its memory, and the share of the plan for a bulk load would hold tens
/// of millions of them at once. Eight million rows take 128 MiB of 16-byte sort keys.
const REPLACEMENT_RUN_QUADS: usize = 8 << 20;

/// Like [`write_snapshot`], also streaming replayable bounded [`SortedQuadRuns`] directly
/// into `builder` without materializing a `Vec<[Id; 4]>`, returning the exact total count
/// of quads streamed across `extra_runs`.
fn write_snapshot_with_runs(
    builder: &Builder,
    snap: &Snapshot,
    graphs: Option<&[u64]>,
    mut keep: impl FnMut(&[Id; 4]) -> Result<bool>,
    extra: &[[Id; 4]],
    extra_runs: &[SortedQuadRuns],
    check: Option<&dyn Fn() -> Result<()>>,
) -> Result<u64> {
    if snap.is_empty() && extra.is_empty() && extra_runs.iter().all(SortedQuadRuns::is_empty) {
        return Ok(0);
    }
    let scope = builder.new_scope();
    let mut enc = builder.encoder(scope);
    // Cache bytes, never encoder-local IDs, which expire at every batch flush.
    let mut keys: [Vec<u8>; 4] = Default::default();
    let mut previous = [Id::UNDEF; 4];
    let poll = || -> Result<()> {
        if let Some(check) = check {
            check()?;
        }
        Ok(())
    };
    // Rows and vocabulary decode checkpoints share one counted poll. The check of a
    // persistent store asks the file system for its free space, and a key passes several
    // checkpoints, so an uncounted check costs more than the copy itself.
    let inputs = RunPoll::new(&poll);
    let mut push = |q: &[Id; 4]| -> Result<()> {
        // Retire every stale allocation first. A later slot may have held
        // a large key that no longer belongs to this row.
        for i in 0..4 {
            if previous[i] != q[i] {
                keys[i] = Vec::new();
            }
        }
        let mut held = keys.iter().map(Vec::capacity).sum::<usize>();
        let generation = &snap.generation;
        for (i, id) in q.iter().enumerate() {
            if previous[i] == *id {
                continue;
            }
            previous[i] = *id;
            let admit = |bytes| enc.check_row_bytes(held.saturating_add(bytes));
            keys[i] = match id.tag() {
                Tag::Vocab => generation.vocab.get_owned_admitted(
                    generation.vocab.rank_or_end(*id).0,
                    admit,
                    |_| inputs.step(),
                )?,
                Tag::Delta => generation.dvocab.get_admitted(id.payload(), admit)?,
                _ => continue,
            }
            .ok_or_else(|| Error::Corrupt(format!("dangling id {id:?}")))?;
            held += keys[i].capacity();
        }
        let slot = |i: usize| {
            if keys[i].is_empty() {
                Slot::Id(q[i])
            } else {
                Slot::Key(&keys[i])
            }
        };
        enc.push_slots([slot(0), slot(1), slot(2), slot(3)])
    };
    let mut each = |q: &[Id; 4]| -> Result<()> {
        #[cfg(test)]
        tests::SNAPSHOT_ROWS_READ.with(|n| n.set(n.get() + 1));
        inputs.step()?;
        if keep(q)? { push(q) } else { Ok(()) }
    };
    let mut scan_prefix = |prefix: &[u64]| -> Result<()> {
        snap.scan_checked(Perm::Gspo, prefix, poll, |c| {
            match c {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        each(&Perm::Gspo.to_quad(&b.key(i)))?;
                    }
                }
                Chunk::Row(k) => each(&Perm::Gspo.to_quad(&k))?,
            }
            Ok(true)
        })
    };
    match graphs {
        None => scan_prefix(&[])?,
        Some(gs) => {
            for &g in gs {
                scan_prefix(&[g])?;
            }
        }
    }
    for q in extra {
        inputs.step()?;
        push(q)?;
    }
    let mut runs_total = 0u64;
    for runs in extra_runs {
        let mut run_count = 0u64;
        for key in runs.iter_keys_checked(&inputs)? {
            push(&Perm::Gspo.to_quad(&key?))?;
            run_count = run_count
                .checked_add(1)
                .ok_or_else(|| Error::invalid("bulk run count overflow"))?;
        }
        runs.set_exact_len(run_count);
        runs_total = runs_total
            .checked_add(run_count)
            .ok_or_else(|| Error::invalid("bulk run count overflow"))?;
    }
    enc.flush()?;
    Ok(runs_total)
}

/// Progress callback: (fraction done in `[0, 1]`, message).
pub use crate::task::ProgressFn;

pub(crate) fn dir_size(p: &Path) -> u64 {
    dir_size_skipping(p, &|_| false)
}

fn dir_size_skipping(p: &Path, skip: &impl Fn(&Path) -> bool) -> u64 {
    directory_bytes(p, skip, false)
}

fn directory_bytes(p: &Path, skip: &impl Fn(&Path) -> bool, writes_only: bool) -> u64 {
    // Count shared inodes once per walk. Each generation still reports its
    // complete logical closure when walked on its own.
    fn walk(
        p: &Path,
        skip: &impl Fn(&Path) -> bool,
        seen: &mut std::collections::HashSet<(u64, u64)>,
        writes_only: bool,
    ) -> u64 {
        let Ok(rd) = std::fs::read_dir(p) else {
            return 0;
        };
        rd.flatten()
            .map(|e| match crate::fsutil::entry_metadata(&e) {
                Ok(m) if m.is_dir() => {
                    let path = e.path();
                    if skip(&path) {
                        0
                    } else {
                        walk(&path, skip, seen, writes_only)
                    }
                }
                Ok(m) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if m.nlink() > 1 && (writes_only || !seen.insert((m.dev(), m.ino()))) {
                            return 0;
                        }
                    }
                    m.len()
                }
                Err(_) => 0,
            })
            .sum()
    }
    walk(p, skip, &mut Default::default(), writes_only)
}

/// Write the header record of a log at version 3 in place, and synchronize it, before
/// the log is opened for writing (spec C26 §7).
fn upgrade_wal_header_at(path: &Path) -> Result<()> {
    let f = OpenOptions::new().write(true).open(path)?;
    wal::write_all_at(
        &f,
        &wal::header_record_of(crate::formats::WAL_CONTROL_VERSION),
        0,
    )?;
    f.sync_data()?;
    Ok(())
}

/// [`crate::fsutil::write_atomic`] with the store's error type.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    Ok(crate::fsutil::write_atomic(path, bytes)?)
}

/// [`crate::fsutil::write_synced`] with the store's error type.
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    Ok(crate::fsutil::write_synced(path, bytes)?)
}

/// [`crate::fsutil::sync_dir`] with the store's error type.
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    Ok(crate::fsutil::sync_dir(dir)?)
}

/// Apply an insert/delete to a delta under replay control `limit` (with `held` bytes
/// already committed), preserving the invariants `ins ∩ base = ∅` and `del ⊆ base` and
/// maintaining `delta.reifiers_ins` for inserted `rdf:reifies` triple-term quads.
/// Predicate resolution and triple-term hashing run before `delta` is mutated so a
/// budget, deadline, or cancellation refusal leaves `delta` unchanged.
pub(crate) fn apply_with<C: crate::budgeted::Control>(
    generation: &Generation,
    delta: &mut Delta,
    q: &[Id; 4],
    insert: bool,
    in_base: bool,
    limit: &C,
    held: u64,
) -> Result<()> {
    // Bounded replay can start from a cached delta. Its admission covers
    // private path copies, never growth of a shared canonical row pool.
    if C::ACCOUNTS && *crate::format6::runs::WRITE {
        return apply_metered(generation, delta, q, insert, in_base, limit, held, &mut 0);
    }
    // The invariants above determine the only set this operation can change, so the
    // opposite set is left alone. The inserted quads' writes keep their statistics.
    let spo = Perm::Spo.index();
    match (insert, in_base) {
        (true, false) => {
            if !delta.ins[spo].contains(&Perm::Spo.to_key(q)) {
                let hashes = generation.is_rdf_reifies_triple_with(q[1], q[2], limit, held)?;
                if delta.insert_quad(q)
                    && let Some((hs, ho)) = hashes
                {
                    for h in [hs, ho].into_iter().flatten() {
                        delta.reifiers_ins.insert([q[3].0, h, q[0].0, q[2].0]);
                    }
                }
            }
        }
        (false, false) => {
            if delta.ins[spo].contains(&Perm::Spo.to_key(q)) {
                let hashes = if !delta.reifiers_ins.is_empty() {
                    generation.is_rdf_reifies_triple_with(q[1], q[2], limit, held)?
                } else {
                    None
                };
                if delta.remove_inserted(q)
                    && let Some((hs, ho)) = hashes
                {
                    for h in [hs, ho].into_iter().flatten() {
                        delta.reifiers_ins.remove(&[q[3].0, h, q[0].0, q[2].0]);
                    }
                }
            }
        }
        (true, true) => {
            for p in Perm::ALL {
                delta.del[p.index()].remove(&p.to_key(q));
            }
        }
        (false, true) if *crate::format6::runs::WRITE => {
            keyset::insert_quad(&mut delta.del, q, &mut ());
        }
        (false, true) => {
            for p in Perm::ALL {
                delta.del[p.index()].insert(p.to_key(q));
            }
        }
    }
    Ok(())
}

/// Apply an insert/delete to a delta without replay control limits.
fn apply(generation: &Generation, delta: &mut Delta, q: &[Id; 4], insert: bool, in_base: bool) {
    let _ = apply_with(
        generation,
        delta,
        q,
        insert,
        in_base,
        &crate::budgeted::Unlimited,
        0,
    );
}

/// Like [`apply`], adding to `meter` the bytes of every `KeySet` node copied or created
/// and bounding stored RDF-star vocabulary key decodes with `limit` (passing only the
/// `uncharged` CoW delta not yet admitted into the caller's ledger).
#[allow(clippy::too_many_arguments)]
fn apply_metered<C: crate::budgeted::Control>(
    generation: &Generation,
    delta: &mut Delta,
    q: &[Id; 4],
    insert: bool,
    in_base: bool,
    limit: &C,
    uncharged: u64,
    meter: &mut u64,
) -> Result<()> {
    let spo = Perm::Spo.index();
    match (insert, in_base) {
        (true, false) => {
            if !delta.ins[spo].contains(&Perm::Spo.to_key(q)) {
                let hashes = generation.is_rdf_reifies_triple_with(q[1], q[2], limit, uncharged)?;
                if delta.insert_quad_metered(q, meter)
                    && let Some((hs, ho)) = hashes
                {
                    for h in [hs, ho].into_iter().flatten() {
                        delta
                            .reifiers_ins
                            .insert_metered([q[3].0, h, q[0].0, q[2].0], meter);
                    }
                }
            }
        }
        (false, false) => {
            if delta.ins[spo].contains(&Perm::Spo.to_key(q)) {
                let hashes = if !delta.reifiers_ins.is_empty() {
                    generation.is_rdf_reifies_triple_with(q[1], q[2], limit, uncharged)?
                } else {
                    None
                };
                if delta.remove_inserted_metered(q, meter)
                    && let Some((hs, ho)) = hashes
                {
                    for h in [hs, ho].into_iter().flatten() {
                        delta
                            .reifiers_ins
                            .remove_metered(&[q[3].0, h, q[0].0, q[2].0], meter);
                    }
                }
            }
        }
        (true, true) => {
            for p in Perm::ALL {
                delta.del[p.index()].remove_metered(&p.to_key(q), meter);
            }
        }
        (false, true) => {
            for p in Perm::ALL {
                delta.del[p.index()].insert_metered(p.to_key(q), meter);
            }
        }
    }
    Ok(())
}

/// Full writer-state reconciliation context usable by both borrowed (`&Store`) and
/// detached/owned (`PublishedWriter`, `Collector`, geo installer, text recovery) writer
/// mutex guards without retaining `Store`.
#[derive(Clone)]
struct WriterCleanupContext {
    cleanup: Arc<branching::WriterCleanup>,
    current: std::sync::Weak<ArcSwap<Snapshot>>,
    catalog: std::sync::Weak<Mutex<Catalog>>,
    group: Option<std::sync::Weak<group::Coordinator>>,
}

impl WriterCleanupContext {
    fn take_pending(&self) -> bool {
        self.cleanup.pending.swap(false, Ordering::SeqCst)
    }

    fn apply(&self, w: &mut WriterState) {
        let deleted = self.cleanup.deleted.load(Ordering::Acquire);
        let retired = self.cleanup.retired.load(Ordering::Acquire);
        if deleted {
            w.poisoned = true;
            w.tap = None;
        } else if retired
            || w.tap
                .as_ref()
                .is_some_and(|tap| !tap.active.load(Ordering::Acquire))
        {
            w.tap = None;
        }
        if (deleted || retired)
            && let Some(group) = self.group.as_ref().and_then(std::sync::Weak::upgrade)
            && group.drained()
        {
            if group.failed() {
                if deleted {
                    w.poisoned = true;
                }
                if let (Some(current), Some(catalog)) =
                    (self.current.upgrade(), self.catalog.upgrade())
                {
                    let durable = current.load().commit;
                    if let Some(head) = catalog.lock().get(durable) {
                        w.head = head;
                    }
                }
            }
            w.staged = None;
        }
    }

    fn drain_if_free(&self, mutex: &Mutex<WriterState>) {
        while self.cleanup.pending.load(Ordering::SeqCst) {
            let Some(mut w) = mutex.try_lock() else {
                return;
            };
            self.cleanup.pending.store(false, Ordering::SeqCst);
            self.apply(&mut w);
            drop(w);
        }
    }

    fn wrap<'a>(
        &'a self,
        mutex: &'a Mutex<WriterState>,
        guard: MutexGuard<'a, WriterState>,
    ) -> OwnedWriterGuard<'a> {
        OwnedWriterGuard {
            _local: tier::LocalOnly::enter(),
            mutex,
            cleanup: self,
            guard: Some(guard),
        }
    }
}

/// Detached/owned writer mutex guard whose `Drop` performs the same full post-unlock
/// cleanup handoff as [`WriterLockGuard`].
struct OwnedWriterGuard<'a> {
    _local: tier::LocalOnly,
    mutex: &'a Mutex<WriterState>,
    cleanup: &'a WriterCleanupContext,
    guard: Option<MutexGuard<'a, WriterState>>,
}

impl std::ops::Deref for OwnedWriterGuard<'_> {
    type Target = WriterState;
    fn deref(&self) -> &WriterState {
        self.guard.as_ref().expect("writer mutex held")
    }
}

impl std::ops::DerefMut for OwnedWriterGuard<'_> {
    fn deref_mut(&mut self) -> &mut WriterState {
        self.guard.as_mut().expect("writer mutex held")
    }
}

impl Drop for OwnedWriterGuard<'_> {
    fn drop(&mut self) {
        if let Some(mut w) = self.guard.take() {
            if self.cleanup.take_pending() {
                self.cleanup.apply(&mut w);
            }
            drop(w);
        }
        self.cleanup.drain_if_free(self.mutex);
    }
}

/// Writer mutex guard whose `Drop` performs the race-free post-unlock cleanup handoff
/// for branch deletion, retirement, and abandoned compaction taps.
struct WriterLockGuard<'a> {
    _local: Option<tier::LocalOnly>,
    store: &'a Store,
    guard: Option<MutexGuard<'a, WriterState>>,
}

impl std::ops::Deref for WriterLockGuard<'_> {
    type Target = WriterState;
    fn deref(&self) -> &WriterState {
        self.guard.as_ref().expect("writer mutex held")
    }
}

impl std::ops::DerefMut for WriterLockGuard<'_> {
    fn deref_mut(&mut self) -> &mut WriterState {
        self.guard.as_mut().expect("writer mutex held")
    }
}

impl Drop for WriterLockGuard<'_> {
    fn drop(&mut self) {
        if let Some(mut w) = self.guard.take() {
            if self
                .store
                .branching
                .writer_cleanup
                .pending
                .swap(false, Ordering::SeqCst)
            {
                self.store.apply_branch_writer_cleanup(&mut w);
            }
            drop(w);
        }
        // Post-unlock recheck closes the Dekker window against concurrent
        // `request_writer_cleanup()` (`pending.store(true, SeqCst)` + `try_lock()`).
        self.store.drain_writer_cleanup_if_free();
    }
}

struct ReasonWriterTime<'a>(&'a AtomicU64, std::time::Instant, Arc<AtomicU64>);

impl Drop for ReasonWriterTime<'_> {
    fn drop(&mut self) {
        let ns = self.1.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.2.store(ns, Ordering::Release);
        self.0.fetch_add(ns, Ordering::Relaxed);
    }
}

impl Store {
    /// Capture this transaction's timer during reasoning preparation, while
    /// the caller owns the writer. Later writers cannot overwrite the sample.
    #[doc(hidden)]
    pub fn reasoning_writer_sample(&self) -> Arc<AtomicU64> {
        self.reasoning_sample
            .lock()
            .clone()
            .expect("reasoning writer active")
    }

    /// Cumulative time inside reasoning transactions, excluding writer admission.
    pub fn reasoning_writer_ns(&self) -> u64 {
        self.reasoning_writer_ns.load(Ordering::Relaxed)
    }
}

/// Declaration order releases the writer mutex before the last permit, including
/// on unwind. Pending publication clones this Arc rather than entering again.
struct WriterGuard<'a> {
    guard: WriterLockGuard<'a>,
    // Preserve pre-admitted range mappings until the writer releases its lock.
    range_pins: Vec<Arc<memmap2::Mmap>>,
    timing: Option<ReasonWriterTime<'a>>,
    family: Arc<family::FamilyPermit>,
}

/// A settlement that a transaction's callback kept from the writer lock runs when the
/// transaction ends, whether it commits or not (see `Store::settle_mem_replay_holds`).
impl Drop for WriterGuard<'_> {
    fn drop(&mut self) {
        let store = self.guard.store;
        store.settle_due_replay_holds(self.guard.head.seq);
    }
}

impl std::ops::Deref for WriterGuard<'_> {
    type Target = WriterState;
    fn deref(&self) -> &WriterState {
        &self.guard
    }
}

impl std::ops::DerefMut for WriterGuard<'_> {
    fn deref_mut(&mut self) -> &mut WriterState {
        &mut self.guard
    }
}

struct TxnGuard<'a>(Option<WriterGuard<'a>>);

impl<'a> std::ops::Deref for TxnGuard<'a> {
    type Target = WriterGuard<'a>;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("transaction writer held")
    }
}
impl std::ops::DerefMut for TxnGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("transaction writer held")
    }
}

struct StagedPrefixFence<'a> {
    store: &'a Store,
    armed: bool,
}

impl StagedPrefixFence<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagedPrefixFence<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.store.prefixes_poisoned.store(true, Ordering::Release);
        }
    }
}

pub(super) struct PreparedPrefixes<'a> {
    // Dropped first (before `cur` and `_removed` unlock) so any unresolved staged sidecar
    // poisons standalone prefix mutators before they can acquire `prefixes`.
    staged_fence: Option<StagedPrefixFence<'a>>,
    _removed: parking_lot::MutexGuard<'a, BTreeSet<String>>,
    pub(super) cur: parking_lot::MutexGuard<'a, BTreeMap<String, String>>,
    pub(super) next: Option<BTreeMap<String, String>>,
    pub(super) skipped: usize,
}

impl<'a> PreparedPrefixes<'a> {
    pub(super) fn arm_staged_fence(&mut self, store: &'a Store) {
        self.staged_fence = Some(StagedPrefixFence { store, armed: true });
    }

    pub(super) fn disarm_staged_fence(&mut self) {
        if let Some(f) = self.staged_fence.as_mut() {
            f.disarm();
        }
    }
}

/// Staged prefixes prepared under `removed_prefixes` and `prefixes` mutexes, carried
/// through the durable commit point so they are installed (or rolled back on pre-durable
/// refusal) and both mutex guards are dropped BEFORE `CommitGuard::committed` or
/// `CommitIntent::retire`.
pub(super) struct StagedCommitPrefixes<'a> {
    pub(super) prep: PreparedPrefixes<'a>,
    pub(super) next: BTreeMap<String, String>,
}

/// Observable mutation counters captured from a [`WriteTxn`] before an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TxnMutationMark {
    log_len: usize,
    bulk_len: usize,
    bulk_runs_rev: u64,
    bulk_drop_graphs_len: usize,
    requested_len: usize,
    dvocab_len: u64,
    next_bnode: u64,
    staged_prefixes_len: usize,
}

/// The single write transaction. Changes are invisible until [`commit`](Self::commit).
pub struct WriteTxn<'s> {
    _callback_owner: crate::sparql::extensions::WriterOwner,
    store: &'s Store,
    base: Arc<Snapshot>,
    delta: Delta,
    guard: TxnGuard<'s>,
    /// No predecessor can be queued or fenced while this transaction holds the writer.
    idle_group: bool,
    log: Vec<(u8, [Id; 4])>,
    /// large insert batches applied by rebuilding the generation on commit
    bulk: Vec<[Id; 4]>,
    /// bounded sorted-run replacements staged per graph for streaming rebuild on commit
    bulk_runs: Vec<(Id, SortedQuadRuns)>,
    /// monotonic counter bumped on every mutation to `bulk_runs`
    bulk_runs_rev: u64,
    /// graphs dropped wholesale during a bulk rebuild on commit
    bulk_drop_graphs: Vec<Id>,
    /// `bulk_drop_graphs` as a set, for the per-quad edits of a dropped graph
    bulk_drop_set: rustc_hash::FxHashSet<Id>,
    /// The position in `bulk` of each quad of a dropped graph, with no quad there twice.
    /// The first per-quad edit of a dropped graph builds it, so that later edits of a
    /// graph staged for bulk replacement cost one lookup each instead of a scan of
    /// `bulk`. Every other change to `bulk` or to the dropped graphs clears it.
    bulk_index: Option<rustc_hash::FxHashMap<[Id; 4], usize>>,
    /// net deleted quads accounted for by `bulk_drop_graphs`
    bulk_drop_net_del: u64,
    kind: CommitKind,
    /// net quads added / removed relative to `base` (the commit's counts)
    net_ins: u64,
    net_del: u64,
    /// options for the write guard
    opts: crate::guard::WriteOptions,
    /// graphs already checked against [`WriteOptions::graphs`](crate::guard::WriteOptions::graphs)
    writable: rustc_hash::FxHashMap<u64, bool>,
    /// the delta vocabulary and the blank-node counter at the start, where a dry run
    /// rolls them back to
    mark: crate::vocab::VocabMark,
    start_bnode: u64,
    /// No uncommitted views or ids escape a private graph load. A guard
    /// refusal before publication must also undo its temporary vocabulary.
    private_load: bool,
    /// the quads asked to be inserted or deleted, when the graph view's protections
    /// limit writes: each is checked before the commit, whether or not it changed
    /// anything
    requested: Option<Vec<[Id; 4]>>,
    /// the protections applied at the state the transaction started from
    base_check: Option<crate::access::triples::WriteCheck>,
    /// Published with the vocabulary and receipt, outside the asserted delta.
    layer: Option<Arc<DerivedLayer>>,
    /// commit even without a net change (a merge commit records its second parent)
    force: bool,
    /// the merge record written with the commit
    merge: Option<branching::MergeRec>,
    /// the capability to change one owner's managed graphs ([`Self::set_managed`])
    managed: Option<crate::managed::ManagedWrite>,
    /// Only the merge implementation may append a validated gate record suffix.
    gate_records_start: Option<usize>,
    // Set only after binding a reviewed merge. Ordinary messages cannot use
    // this prefix, including writes made with the infallible write_with API.
    request_marker: Option<Arc<str>>,
    /// The immutable generation returned by the one actual managed admission.
    configuration: crate::history::ConfigurationBinding,
    managed_admission: Option<managed::AdmittedManaged>,
    /// Activation excludes live writers, so this presence cannot change mid-write.
    configuration_expected: bool,
    /// the commit time fixed by [`Self::managed_stamp`]
    stamp: Option<i64>,
    /// the control records staged by an owner ([`Self::set_control`])
    control: Option<control_store::ControlTxn>,
    /// prefixes staged for joint persistence with this transaction's commit
    staged_prefixes: BTreeMap<String, String>,
    /// Only load_transactional can defer protection to the live prefix check.
    /// Explicitly staged metadata retains the normal check even with the opt-in.
    source_prefixes_only: bool,
    /// the ordered prefix edits of a patch, published with this transaction's commit
    prefix_edits: Option<Arc<patch_apply::PrefixEdits>>,
}

impl Drop for WriteTxn<'_> {
    fn drop(&mut self) {
        // A staged layer owns its fresh terms until the commit takes it.
        if self.layer.is_some() {
            if let Err(error) = self.discard_terms() {
                tracing::error!(target: "sparkles::store", %error, "failed to roll back derived terms");
            }
            return;
        }
        // A private load always uses CommitKind::Load (a solo writer). Only
        // rewind while the writer is still held, before its head advances.
        // Never rewind an uncertain publication or a poisoned writer.
        if self.private_load
            && self.opts.dry_run.is_none()
            && !std::thread::panicking()
            && self
                .guard
                .0
                .as_ref()
                .is_some_and(|w| !w.poisoned && w.head.seq == self.base.commit)
        {
            if let Err(error) = self.discard_terms() {
                tracing::error!(target: "sparkles::store", %error, "failed to roll back graph load terms");
            }
            return;
        }
        // a dry run leaves no terms and no blank-node ids behind, however it ended; the
        // writer lock is still held here, and only this transaction's views reached them
        if self.opts.dry_run.is_some() {
            if let Err(e) = self.base.generation.rollback_dvocab(&self.mark) {
                tracing::warn!(target: "sparkles::store", "a dry run could not remove the terms it added: {e}");
            }
            self.guard.next_bnode = self.start_bnode;
        }
    }
}

/// Retain an ordinary synchronization sample until the consumed transaction has
/// released its writer, including when publication unwinds after synchronization.
struct OrdinarySyncObservation<'a> {
    store: &'a Store,
    sample: Option<(SyncPath, std::time::Duration)>,
}

impl Drop for OrdinarySyncObservation<'_> {
    fn drop(&mut self) {
        if let Some((path, took)) = self.sample.take() {
            self.store.commit_stats.synced(path, took);
            ordinary_sync_probe::published(self.store, path);
        }
    }
}

impl<'s> WriteTxn<'s> {
    /// Reserve proof publication order while this transaction owns the writer.
    /// Only publish the reservation after a successful commit, including a no-op.
    pub fn reserve_proof_publication(&self) -> crate::access::triples::support::Reservation<'s> {
        crate::access::triples::support::Reservation::new(self.store)
    }
}

impl WriteTxn<'_> {
    /// Stage prefixes to be persisted jointly with this transaction's commit.
    ///
    /// Dry runs and refused transactions never touch the dataset's prefix table. If
    /// persisting `prefixes.json` fails, the transaction aborts before publishing quads.
    pub fn stage_prefixes(&mut self, prefixes: BTreeMap<String, String>) {
        self.staged_prefixes.extend(prefixes);
    }

    /// [`Error::NotPermitted`] unless the write's graph view lets it change graph `g`.
    /// Called before a quad is looked up, so the answer never depends on the data.
    fn check_graph(&mut self, g: Id) -> Result<()> {
        if self
            .base
            .derived_layer()
            .is_some_and(|layer| layer.graph() == g)
        {
            if let Some(access) = &self.opts.graphs {
                access.check_write(&self.view(), g)?;
            }
            return Err(derived::owned_graph());
        }
        let Some(access) = self.opts.graphs.clone() else {
            return Ok(());
        };
        let ok = match self.writable.get(&g.0) {
            Some(ok) => *ok,
            None => {
                let ok = access.check_write(&self.view(), g).is_ok();
                self.writable.insert(g.0, ok);
                ok
            }
        };
        if ok {
            Ok(())
        } else {
            access.check_write(&self.view(), g)
        }
    }

    /// Check that this transaction's caller is permitted to write to graph `g`.
    pub fn check_graph_writable(&mut self, g: Id) -> Result<()> {
        self.check_graph(g)
    }

    /// Check that this transaction is permitted to commit on the branch (refusing
    /// protected branches unless this is a merge or a new-branch dry-run preview).
    pub fn check_protected(&self) -> Result<()> {
        self.store.check_branch_writable()?;
        let as_new_branch = self.opts.preview_as_new_branch && self.opts.dry_run.is_some();
        if self.merge.is_none() && !as_new_branch {
            self.store.check_protected(self.kind)?;
        }
        Ok(())
    }

    /// Whether this transaction is running as a dry-run preview.
    pub fn is_dry_run(&self) -> bool {
        self.opts.dry_run.is_some()
    }

    /// Check this transaction's precondition (`If-Match` / `If-None-Match`) against its
    /// base snapshot under the held writer lock.
    pub fn check_precondition(&self) -> Result<()> {
        if let Some(p) = &self.opts.precondition {
            p.check(&self.base)?;
        }
        Ok(())
    }

    /// Let this transaction change the managed graphs of the capability's owner (see
    /// [`crate::managed`]), before it changes anything. A transaction that started
    /// from a speculative group-commit state waits for that state to be durable and
    /// starts again from it. Its commit is then never grouped with others, so that
    /// [`managed_stamp`](Self::managed_stamp) names it exactly, and large inserts go
    /// through the delta instead of a rebuild. A capability of another dataset, or of a
    /// registry that has changed since it was made, is refused at the commit.
    pub fn set_managed(&mut self, managed: crate::managed::ManagedWrite) -> Result<()> {
        if self.managed.is_some() {
            return Err(Error::invalid(
                "this transaction already carries a managed-write capability",
            ));
        }
        if self.is_dirty() || self.force || self.merge.is_some() {
            return Err(Error::invalid(
                "a managed-write capability is set before the transaction changes anything",
            ));
        }
        // A managed commit starts from the durable head, never from a state that group
        // commit has written but not yet synced: its stamp then names a commit after a
        // durable predecessor.
        if self.guard.staged.is_some() {
            self.store.drain_group(&mut self.guard, Some(&self.opts))?;
            self.base = self.store.snapshot();
            self.delta = self.base.delta.clone();
            self.mark = self.base.generation.dvocab.mark();
            self.start_bnode = self.guard.next_bnode;
        }
        self.managed = Some(managed);
        Ok(())
    }

    /// The managed-write capability this transaction carries.
    pub fn managed(&self) -> Option<&crate::managed::ManagedWrite> {
        self.managed.as_ref()
    }

    /// The sequence number and the time in milliseconds of the commit this transaction
    /// makes, fixed now so that a typed writer can record them in the commit itself.
    /// Valid only with a capability ([`set_managed`](Self::set_managed)): the commit
    /// is then published alone, right after the head this transaction holds, with
    /// exactly this time. Calling it again returns the same values.
    pub fn managed_stamp(&mut self) -> Result<(u64, i64)> {
        if self.managed.is_none() {
            return Err(Error::invalid(
                "a commit is stamped only by a transaction with a managed-write capability",
            ));
        }
        let head = self.guard.head;
        let ts = *self
            .stamp
            .get_or_insert_with(|| self.store.commit_time(&head));
        Ok((head.seq + 1, ts))
    }

    /// The reading of errors in aggregates the store's queries use unless they choose
    /// one: the dataset's own setting, else the store's option.
    pub fn aggregate_errors(&self) -> crate::sparql::AggregateErrors {
        self.store.aggregate_errors()
    }

    /// Prepare a scoped, budgeted read view of this transaction under `preparation`,
    /// reserving the transaction snapshot's delta and generation storage before
    /// constructing the view.
    ///
    /// The returned [`PreparedTxnView`] borrows this [`WriteTxn`], preventing mutations,
    /// commits, [`Self::discard_terms`], or dry-run vocabulary rollback while the view or
    /// any [`ScopedQueryResult`] derived from it is alive. When the transaction has no
    /// uncommitted changes yet, the prepared view reads `self.base` so a policy bound
    /// against `self.base` remains valid; once dirty, policies bound to an earlier state
    /// are refused.
    pub fn prepare_read_view<'a>(
        &'a self,
        preparation: &crate::access::Preparation,
    ) -> Result<PreparedTxnView<'a>> {
        let selection = preparation.selection_scope();
        selection.check()?;
        let limit = crate::history::ReadLimit {
            options: &selection,
            memory: Some(selection.selection_room()),
            held: 0,
        };
        let delta_bytes = if self.is_dirty() {
            crate::store::history_limited::preparation_delta_bytes(&self.delta)
                .max(crate::store::history_limited::SHARED_SNAPSHOT_BYTES)
        } else {
            crate::store::history_limited::SHARED_SNAPSHOT_BYTES
        };
        let retained = delta_bytes
            .checked_add(self.base.generation.retained_bytes_with(&limit)?)
            .and_then(|bytes| bytes.checked_add(crate::history::READ_METADATA_BYTES))
            .ok_or_else(|| selection.exhausted())?;
        let held = selection.reserve(retained)?;
        let snap = if self.is_dirty() {
            Arc::new(self.view())
        } else {
            self.base.clone()
        };
        let txn = bound_read_source::PreparedTxn::new(snap, self.store, held);
        let all = crate::access::GraphAccess::all();
        let access = self.opts.graphs.as_deref().unwrap_or(&all);
        let view = crate::access::triples::controlled::Input::Transaction {
            txn,
            original: access,
        }
        .prepare(&preparation.without_selection_scope())?;
        Ok(PreparedTxnView::new(self.store, view))
    }

    /// Legacy unbudgeted helper returning the state the transaction's reads see:
    /// [`view`](Self::view), without the triples the graph view's protections hide.
    /// The returned snapshot is not bound to a [`crate::access::Preparation`] and must
    /// not be retained past [`Self::discard_terms`]; prefer [`Self::prepare_read_view`]
    /// for budgeted read paths.
    pub fn read_view(&self) -> Result<Arc<Snapshot>> {
        match self.opts.graphs.as_ref().filter(|a| !a.reads_everything()) {
            Some(a) => {
                let snap = if !self.is_dirty() {
                    self.base.clone()
                } else {
                    Arc::new(self.view())
                };
                a.bound(&snap).masked(&snap)
            }
            None => Ok(Arc::new(self.view())),
        }
    }

    /// Check a quad asked to be deleted whose terms the store may lack (`Id::UNDEF`
    /// for a missing one), against the protections at the state the transaction
    /// started from. A quad of stored terms is checked again at the commit.
    pub fn check_requested(&mut self, q: [Id; 4], pred: &str, graph: Option<&Term>) -> Result<()> {
        if self.requested.is_none() {
            return Ok(());
        }
        let checked = (|| {
            self.base_check()?;
            match self.base_check.as_mut() {
                Some(c) => c.check(q, pred, graph),
                None => Ok(()),
            }
        })();
        checked.map_err(|e| self.store.after_refusal(e, Some(&self.opts)))
    }

    fn base_check(&mut self) -> Result<()> {
        if self.base_check.is_none()
            && let Some(rules) = self.opts.graphs.as_ref().and_then(|a| a.triples.as_ref())
        {
            self.base_check = crate::access::triples::WriteCheck::new(rules, self.base.clone())?;
        }
        Ok(())
    }

    /// Every quad asked to be inserted or deleted must be writable both at the state the
    /// transaction started from and at the state it leaves (where a protection on
    /// classes or with a pattern may match it differently). The quads asked for are
    /// checked, not the changes that took effect, so the answer does not depend on
    /// whether a hidden quad exists.
    fn check_requested_all(&mut self) -> Result<()> {
        let Some(mut req) = self.requested.take() else {
            return Ok(());
        };
        req.sort_unstable_by_key(|q| [q[0].0, q[1].0, q[2].0, q[3].0]);
        req.dedup();
        self.base_check()?;
        if let Some(c) = self.base_check.as_mut() {
            for (i, q) in req.iter().enumerate() {
                if i % 65_536 == 65_535 {
                    self.opts.check()?;
                }
                c.check_ids(*q)?;
            }
        }
        let rules = self.opts.graphs.as_ref().and_then(|a| a.triples.clone());
        if let Some(rules) = rules
            && rules.rules.iter().any(|r| {
                !r.write.is_all()
                    && (r.protection.classes.is_some() || r.protection.pattern.is_some())
            })
            && let Some(mut c) =
                crate::access::triples::WriteCheck::new(&rules, Arc::new(self.view()))?
        {
            for (i, q) in req.iter().enumerate() {
                if i % 65_536 == 65_535 {
                    self.opts.check()?;
                }
                c.check_ids(*q)?;
            }
        }
        self.requested = Some(Vec::new());
        Ok(())
    }

    /// Snapshot view including this transaction's uncommitted changes. It keeps the
    /// committed version number, but marks the view non-cacheable and disables its
    /// result cache. Its data differs from that committed identity, so result and
    /// projection caches must neither be read nor populated through this view. The
    /// cache of remote SERVICE results, which holds no local data, is the store's.
    pub fn view(&self) -> Snapshot {
        SnapshotBuilder::of_base(&self.base)
            .cacheable(false)
            .results(Arc::new(
                crate::sparql::cache::ResultCache::sharing_service(&self.base.results),
            ))
            .delta(self.delta.clone())
            .text(match &self.base.text {
                Some(t) if self.is_dirty() => Some(Arc::new(
                    t.with_uncommitted_changes(
                        (self.bulk.is_empty()
                            && self.bulk_runs.is_empty()
                            && self.bulk_drop_graphs.is_empty())
                        .then(|| self.base.clone()),
                    ),
                )),
                t => t.clone(),
            })
            // the index does not cover this transaction's changes: plans without it
            .geo(self.base.geo.as_ref().map(|v| Arc::new(v.for_txn())))
            .build()
    }

    /// Like [`view`](Self::view), but moves `self.delta` into the returned snapshot
    /// instead of cloning all delta permutation sets when `commit_inner` consumes `self`
    /// on the bulk rebuild path.
    fn take_view_for_rebuild(&mut self, dirty: bool) -> Snapshot {
        let delta = std::mem::take(&mut self.delta);
        SnapshotBuilder::of_base(&self.base)
            .cacheable(false)
            .results(Arc::new(
                crate::sparql::cache::ResultCache::sharing_service(&self.base.results),
            ))
            .delta(delta)
            .text(match &self.base.text {
                Some(t) if dirty => Some(Arc::new(t.with_uncommitted_changes(None))),
                t => t.clone(),
            })
            .geo(self.base.geo.as_ref().map(|v| Arc::new(v.for_txn())))
            .build()
    }

    pub fn base(&self) -> &Arc<Snapshot> {
        &self.base
    }

    /// Carry the writer's cold-tier restriction into worker reads, including
    /// nested Rayon jobs. The shared cache and other requests keep their policy.
    #[doc(hidden)]
    pub fn worker_snapshot(&self) -> Arc<Snapshot> {
        if !tier::LocalOnly::active() {
            return self.base.clone();
        }
        let mut cache = self.base.cache.read_through();
        cache.local_only = true;
        Arc::new(Snapshot {
            cache: Arc::new(cache),
            ..(*self.base).clone()
        })
    }

    /// Snapshot of this transaction's observable mutation counters so callers
    /// can tell whether an operation actually changed any quads, vocabulary
    /// entries, blank-node allocations, deferred write checks, or staged
    /// prefixes.
    pub(crate) fn mutation_mark(&self) -> TxnMutationMark {
        TxnMutationMark {
            log_len: self.log.len(),
            bulk_len: self.bulk.len(),
            bulk_runs_rev: self.bulk_runs_rev,
            bulk_drop_graphs_len: self.bulk_drop_graphs.len(),
            requested_len: self.requested.as_ref().map_or(0, Vec::len),
            dvocab_len: self.base.generation.dvocab.len(),
            next_bnode: self.guard.next_bnode,
            staged_prefixes_len: self.staged_prefixes.len(),
        }
    }

    pub(crate) fn mutated_since(&self, mark: TxnMutationMark) -> bool {
        self.mutation_mark() != mark
    }

    /// Latch a fatal failure on this transaction alone so a subsequent
    /// [`commit`](Self::commit) rejects it without affecting other open
    /// writers or sibling branches sharing the dataset UUID.
    pub(crate) fn abort(&mut self, error: &Error) {
        self._callback_owner.abort(error);
    }

    /// Remove the terms and blank node ids this transaction added, before the caller
    /// drops it uncommitted after a failure, so that a failed write leaves the
    /// vocabulary as it was. No view or id that names them may outlive the call. A
    /// rollback that fails part way poisons the store's writer until it is reopened, as a
    /// failed load does.
    pub fn discard_terms(&mut self) -> Result<()> {
        if self.layer.take().is_some() {
            self.force = false;
        }
        if let Err(e) = self.base.generation.rollback_dvocab(&self.mark) {
            self.guard.poisoned = true;
            return Err(e);
        }
        self.guard.next_bnode = self.start_bnode;
        Ok(())
    }

    /// Get or create the id for a term (new terms go to the delta vocabulary). A blank
    /// node, also inside a triple term, must be a stored one named by its label (see
    /// [`parse_bnode_label`]). [`WriteTxn::intern_scoped`] and [`WriteTxn::new_bnode`]
    /// make new ones.
    pub fn intern(&mut self, t: &Term) -> Result<Id> {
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
            return Err(Error::invalid(format!(
                "the blank node _:{label} is not a stored blank node and cannot be written as one"
            )));
        }
        if let Term::BlankNode(b) = t {
            return Ok(parse_bnode_label(b.as_str()).expect("checked above"));
        }
        self.intern_key(&key)
    }

    /// Intern a term whose blank nodes (including those inside RDF 1.2 triple terms and
    /// composite literals) are scoped by `labels`: unseen labels get fresh blank node ids.
    pub fn intern_scoped(
        &mut self,
        t: &Term,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Result<Id> {
        let relabeled = self.relabel_cdt(t, labels);
        let t = relabeled.as_ref().unwrap_or(t);
        match t {
            Term::BlankNode(b) => {
                if let Some(&id) = labels.get(b.as_str()) {
                    return Ok(id);
                }
                let id = self.new_bnode();
                labels.insert(b.as_str().to_string(), id);
                Ok(id)
            }
            Term::Triple(_) => {
                crate::nesting::check_triple_term(t)?;
                let mut key = Vec::new();
                id::write_term_key_with(t, &mut key, &mut |b| {
                    if let Some(id) = labels.get(b.as_str()) {
                        return id.payload();
                    }
                    let id = self.new_bnode();
                    labels.insert(b.as_str().to_string(), id);
                    id.payload()
                });
                self.intern_key(&key)
            }
            t => self.intern(t),
        }
    }

    /// `t` with the blank node labels inside its composite literals (`cdt:List`,
    /// `cdt:Map`) replaced by the labels of the stored nodes `labels` gives them, new
    /// ones for unseen labels, or `None` when it holds no such literal. The labels of a
    /// literal and of the terms around it name the same nodes, as Jena's loader has it.
    pub fn relabel_cdt(
        &mut self,
        t: &Term,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Option<Term> {
        crate::sparql::cdt::relabel_term(t, &mut |b| {
            let id = match labels.get(b) {
                Some(&id) => id,
                None => {
                    let id = self.new_bnode();
                    labels.insert(b.to_string(), id);
                    id
                }
            };
            id::bnode_label(id.payload())
        })
    }

    pub fn intern_key(&mut self, key: &[u8]) -> Result<Id> {
        self.store.check_branch_writable()?;
        if self.guard.poisoned {
            return Err(Error::Poisoned);
        }
        let generation = &self.base.generation;
        generation.intern_key_with(key, || {
            let private = self.store.private_memory.is_some();
            if !(private || self.store.overlay.is_some()) || generation.dvocab.find(key).is_some() {
                return Ok(());
            }
            if self.store.overlay.is_some() {
                // The vocabulary of an overlay starts without spare room, so one term can
                // double its vector and its table beside the old ones.
                let (now, peak) = generation
                    .dvocab
                    .with(|v| (v.physical_bytes(), v.insert_peak_bytes(key.len())));
                let growth = peak.unwrap_or(u64::MAX).saturating_sub(now);
                return self
                    .store
                    .check_memory(self.memory_size().saturating_add(growth));
            }
            self.store.admit_private_storage(
                self.memory_size()
                    .saturating_add(key.len() as u64 * 2)
                    .saturating_add(simulation::APPEND_VOCAB_ENTRY_BYTES),
            )
        })
    }

    /// Resolve a term against this writer's vocabulary without retaining a data view.
    /// Like a fresh transaction view, this sees vocabulary added by earlier operations.
    pub(crate) fn lookup_term(&self, term: &Term) -> Option<Id> {
        match term {
            Term::BlankNode(b) => parse_bnode_label(b.as_str()),
            _ => {
                if let Some(id) = id::inline_id(term) {
                    return Some(id);
                }
                self.lookup_key(&id::term_key(term))
            }
        }
    }

    /// The id of a term key the store or this transaction has, without adding it.
    pub fn lookup_key(&self, key: &[u8]) -> Option<Id> {
        if let Some(id) = self.base.generation.vocab.find_id(key) {
            return Some(id);
        }
        self.base.generation.dvocab.find(key).map(Id::delta)
    }

    /// Allocate a stored blank node. Exhausting this branch's range aborts the
    /// transaction and returns a query-local placeholder that cannot be stored.
    pub fn new_bnode(&mut self) -> Id {
        let id = self.guard.next_bnode;
        let Some(next) = crate::branch::advance_bnode(id) else {
            self.abort(&Error::invalid("blank node range exhausted"));
            return Id::bnode(Id::LOCAL_BNODE_BIT);
        };
        self.guard.next_bnode = next;
        Id::bnode(id)
    }

    /// Whether `id` is a stored blank node this store has handed out: one that
    /// [`new_bnode`](Self::new_bnode) or a load numbered before now. Any other blank node
    /// id could still be given to a new node.
    pub fn bnode_allocated(&self, id: Id) -> bool {
        let p = id.payload();
        if id.tag() != crate::id::Tag::BNode || p & Id::LOCAL_BNODE_BIT != 0 {
            return false;
        }
        let next = self.guard.next_bnode;
        let (ord, own) = (
            crate::branch::bnode_ordinal(p),
            crate::branch::bnode_ordinal(next),
        );
        // a node of another branch's range came with a merge or a starting commit
        if ord != own {
            return ord < self.store.branching.next_ordinal.load(Ordering::Relaxed);
        }
        p < next
    }

    /// Refuse a blank node that a lookup read, unless the store handed it out before
    /// this transaction opened.
    fn check_stored_bnode(&self, id: Id) -> Result<()> {
        let ordinal = crate::branch::bnode_ordinal;
        if !self.bnode_allocated(id)
            || (ordinal(id.payload()) == ordinal(self.start_bnode)
                && id.payload() >= self.start_bnode)
        {
            return Err(unallocated_lookup());
        }
        Ok(())
    }

    /// Encode a parsed quad; blank node labels are scoped by `labels` (fresh ids).
    pub fn encode_quad(
        &mut self,
        q: &Quad,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Result<[Id; 4]> {
        let s = match &q.subject {
            NamedOrBlankNode::NamedNode(n) => self.intern_key(&id::iri_key(n.as_str()))?,
            NamedOrBlankNode::BlankNode(b) => {
                self.intern_scoped(&Term::BlankNode(b.clone()), labels)?
            }
        };
        let p = self.intern_key(&id::iri_key(q.predicate.as_str()))?;
        let o = match &q.object {
            t @ (Term::BlankNode(_) | Term::Triple(_)) => self.intern_scoped(t, labels)?,
            Term::Literal(l) if crate::sparql::cdt::may_name_bnodes(l) => {
                self.intern_scoped(&q.object, labels)?
            }
            t => self.intern(t)?,
        };
        let g = match &q.graph_name {
            GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
            GraphName::NamedNode(n) => self.intern_key(&id::iri_key(n.as_str()))?,
            GraphName::BlankNode(b) => self.intern_scoped(&Term::BlankNode(b.clone()), labels)?,
        };
        Ok([s, p, o, g])
    }

    /// Physical-base membership of a quad that neither transaction delta set holds.
    ///
    /// A generation's permutations hold vocabulary ids and inline values only. Every
    /// build turns a delta-vocabulary id into its key (`write_snapshot`), a partial
    /// compaction refuses a delta that adds terms, a streaming compaction remaps them, and
    /// a linked branch reads its upstream's built files, so `sparkles check` reports a
    /// delta-vocabulary id in a base index as corruption. A quad that names a
    /// `Tag::Delta` term therefore cannot be in the physical base, and the probe is
    /// skipped. Blank-node ids carry no such invariant: a merge or a starting commit
    /// brings in nodes numbered in another branch's range (see `bnode_allocated`), so no
    /// blank-node cutoff may stand in for the probe.
    fn in_base(&self, q: &[Id; 4]) -> Result<bool> {
        if q.iter().any(|id| id.tag() == Tag::Delta) {
            return Ok(false);
        }
        #[cfg(test)]
        tests::WRITE_BASE_PROBES.with(|n| n.set(n.get() + 1));
        self.base
            .perm(Perm::Spo)
            .contains(&self.base.cache, &Perm::Spo.to_key(q))
    }

    pub fn contains(&self, q: &[Id; 4]) -> Result<bool> {
        if self.has_bulk_runs_for(q[3]) {
            return Err(Error::invalid(
                "cannot query per-quad membership on a graph staged via replace_graph_runs before commit",
            ));
        }
        if self.bulk_drop_set.contains(&q[3]) {
            return Ok(match &self.bulk_index {
                Some(index) => index.contains_key(q),
                None => self.bulk.contains(q),
            });
        }
        let k = Perm::Spo.to_key(q);
        let i = Perm::Spo.index();
        if self.delta.ins[i].contains(&k) {
            return Ok(true);
        }
        if self.delta.del[i].contains(&k) {
            return Ok(false);
        }
        self.in_base(q)
    }

    fn check_base_labels(&self, q: &[Id; 4]) -> Result<()> {
        if !valid_base_labels(&self.base.generation, q) {
            return Err(Error::invalid("unknown base vocabulary label"));
        }
        Ok(())
    }

    /// Physical-base membership for an effective change, or `None` for a no-op.
    /// Every delta is relative to the physical index: inserts are absent from it,
    /// and deletions are present in it, including replayed and linked overlays.
    fn change_base(&self, q: &[Id; 4], insert: bool) -> Result<Option<bool>> {
        let k = Perm::Spo.to_key(q);
        let i = Perm::Spo.index();
        if self.delta.ins[i].contains(&k) {
            return Ok((!insert).then_some(false));
        }
        if self.delta.del[i].contains(&k) {
            return Ok(insert.then_some(true));
        }
        let in_base = self.in_base(q)?;
        Ok((in_base != insert).then_some(in_base))
    }

    /// Whether the quad was present in the committed snapshot this transaction started
    /// from (`in_base`: present in the base index).
    fn present_at_start(&self, q: &[Id; 4], in_base: bool) -> bool {
        let k = Perm::Spo.to_key(q);
        let i = Perm::Spo.index();
        self.base.delta.ins[i].contains(&k) || (in_base && !self.base.delta.del[i].contains(&k))
    }

    /// Insert a quad; returns true if it was not present.
    pub fn insert(&mut self, q: [Id; 4]) -> Result<bool> {
        self.check_base_labels(&q)?;
        if q.iter().any(|id| {
            matches!(id.tag(), Tag::Local | Tag::Undef)
                || id.tag() == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0
        }) {
            return Err(Error::invalid("cannot store query-local or unbound terms"));
        }
        self.check_graph(q[3])?;
        if let Some(r) = self.requested.as_mut() {
            r.push(q);
        }
        if self.has_bulk_runs_for(q[3]) {
            return Err(Error::invalid(
                "cannot apply per-quad insert on a graph staged via replace_graph_runs before commit",
            ));
        }
        if self.bulk_drop_set.contains(&q[3]) {
            // building the index may remove repeats, so the position is read after it
            if self.bulk_index().contains_key(&q) {
                return Ok(false);
            }
            let at = self.bulk.len();
            self.bulk.push(q);
            self.bulk_index().insert(q, at);
            return Ok(true);
        }
        let Some(ib) = self.change_base(&q, true)? else {
            return Ok(false);
        };
        self.admit_change()?;
        // Re-adding a quad this transaction deleted cancels that deletion.
        if self.present_at_start(&q, ib) {
            self.net_del -= 1;
        } else {
            self.net_ins += 1;
        }
        self.apply_change(&q, true, ib)?;
        self.log.push((WAL_INSERT, q));
        Ok(true)
    }

    /// Delete a quad; returns true if it was present.
    pub fn delete(&mut self, q: [Id; 4]) -> Result<bool> {
        self.check_base_labels(&q)?;
        self.check_graph(q[3])?;
        if let Some(r) = self.requested.as_mut() {
            r.push(q);
        }
        if self.has_bulk_runs_for(q[3]) {
            return Err(Error::invalid(
                "cannot apply per-quad delete on a graph staged via replace_graph_runs before commit",
            ));
        }
        if self.bulk_drop_set.contains(&q[3]) {
            let Some(at) = self.bulk_index().remove(&q) else {
                return Ok(false);
            };
            // the order of the staged quads does not matter: the rebuild sorts them
            self.bulk.swap_remove(at);
            if let Some(&moved) = self.bulk.get(at)
                && let Some(pos) = self.bulk_index.as_mut().and_then(|i| i.get_mut(&moved))
            {
                *pos = at;
            }
            return Ok(true);
        }
        let Some(ib) = self.change_base(&q, false)? else {
            return Ok(false);
        };
        self.admit_change()?;
        // deleting a quad this transaction added cancels that insertion
        if self.present_at_start(&q, ib) {
            self.net_del += 1;
        } else {
            self.net_ins -= 1;
        }
        self.apply_change(&q, false, ib)?;
        self.log.push((WAL_DELETE, q));
        Ok(true)
    }

    /// Admit one more change of a store that charges its storage to a private limit. A
    /// deletion takes a tombstone and a log entry as an insertion takes a quad and one.
    fn admit_change(&self) -> Result<()> {
        if self.store.overlay.is_some() {
            return self
                .store
                .check_memory(self.memory_size().saturating_add(overlay::CHANGE_BYTES));
        }
        if self.store.private_memory.is_some() {
            let log = (self.log.len() + 1) * (2 * std::mem::size_of::<(u8, [Id; 4])>());
            self.store.admit_private_storage(
                self.memory_size()
                    .saturating_add(DELTA_QUAD_BYTES)
                    .saturating_add(log as u64),
            )?;
        }
        Ok(())
    }

    /// Apply one admitted change to the delta. An overlay counts the nodes that the change
    /// copies from the state it shares, so its account passes the limit by at most one
    /// change before the transaction stops.
    fn apply_change(&mut self, q: &[Id; 4], insert: bool, in_base: bool) -> Result<()> {
        let generation = &self.base.generation;
        let Some(allocated) = &self.store.overlay else {
            apply(generation, &mut self.delta, q, insert, in_base);
            return Ok(());
        };
        let mut nodes = 0;
        apply_metered(
            generation,
            &mut self.delta,
            q,
            insert,
            in_base,
            &crate::budgeted::Unlimited,
            0,
            &mut nodes,
        )?;
        allocated.add(nodes.saturating_add(overlay::CHANGE_BYTES));
        self.store.check_memory(self.memory_size())
    }

    pub fn is_dirty(&self) -> bool {
        !self.log.is_empty()
            || !self.bulk.is_empty()
            || !self.bulk_runs.is_empty()
            || !self.bulk_drop_graphs.is_empty()
    }

    fn has_bulk_runs_for(&self, graph: Id) -> bool {
        self.bulk_runs.iter().any(|(g, _)| *g == graph)
    }

    fn clear_staged_for_graph(&mut self, graph: Id) {
        self.bulk.retain(|q| q[3] != graph);
        self.bulk_index = None;
        let before = self.bulk_runs.len();
        self.bulk_runs.retain(|(g, _)| *g != graph);
        if self.bulk_runs.len() != before {
            self.bulk_runs_rev = self.bulk_runs_rev.wrapping_add(1);
        }
    }

    /// The index of the staged quads of dropped graphs ([`Self::bulk_index`]), built on
    /// first use by one pass over `bulk` that also removes repeats of those quads.
    fn bulk_index(&mut self) -> &mut rustc_hash::FxHashMap<[Id; 4], usize> {
        if self.bulk_index.is_none() {
            let dropped = &self.bulk_drop_set;
            let mut seen = rustc_hash::FxHashSet::default();
            self.bulk
                .retain(|q| !dropped.contains(&q[3]) || seen.insert(*q));
            drop(seen);
            let index = self
                .bulk
                .iter()
                .enumerate()
                .filter(|(_, q)| dropped.contains(&q[3]))
                .map(|(i, q)| (*q, i))
                .collect();
            self.bulk_index = Some(index);
        }
        self.bulk_index.as_mut().expect("built above")
    }

    /// Mark `graph` as dropped wholesale by the commit's rebuild.
    fn stage_graph_drop(&mut self, graph: Id, base_count: u64) {
        if self.bulk_drop_set.insert(graph) {
            self.bulk_drop_graphs.push(graph);
            self.bulk_drop_net_del += base_count;
            self.bulk_index = None;
        }
    }

    /// Clear `graphs` by dropping them from the commit's rebuild instead of deleting
    /// their quads one at a time, when the transaction may take the bulk path and the
    /// rebuild is a good fit. Returns the quads the clear removes as the transaction sees
    /// them, or `None` when it did nothing and the caller deletes quad by quad.
    ///
    /// The bulk path needs an unrestricted transaction with no triple protections,
    /// managed graphs or control records, more quads to remove than the store's bulk
    /// threshold, and four more conditions. No write guard may validate the commit,
    /// since a rebuild that drops graphs reports its changes as unknown and the guard
    /// would then validate graphs the clear does not touch. The clear removes at least
    /// half of the quads the transaction sees, so the rebuild writes no more quads than
    /// the clear removes. The disk keeps its reserve with compaction's estimate of the
    /// rebuild's peak need for the kept quads, including the transaction's overlay and
    /// vocabulary. A persistent store with the change log on never takes the bulk path,
    /// since the commit's WAL records keep its quad history across a crash. In memory,
    /// with the change log on, the states before and after the commit are small enough
    /// for the log to compare quad by quad, so the clear loses none of its quad history.
    ///
    /// A graph with no committed quads is not dropped. The quads this transaction added
    /// to it are deleted one at a time, which cancels their insertions, so a request
    /// that fills an empty graph and clears it again makes no commit.
    ///
    /// A graph staged for dropping still shows its old quads through
    /// [`view`](Self::view) until the commit, so the caller must not read the dropped
    /// graphs in this transaction afterwards. SPARQL Update takes this path only for a
    /// clear that is the last operation of a request that commits right after it.
    pub(crate) fn clear_graphs_bulk(&mut self, graphs: &[Id]) -> Result<Option<u64>> {
        if self.opts.graphs.is_some() || graphs.is_empty() {
            return Ok(None);
        }
        // A persistent store with the change log on clears through the WAL. Its change
        // record then lists each removed quad in the commit's own WAL records, while a
        // rebuild's record could only be rebuilt from the old generation after a crash,
        // and reopening collects history before it recovers the log (F06).
        if self.store.is_persistent() && self.store.bulk_change_cap().is_some() {
            return Ok(None);
        }
        // the write guard's relevance rule (C10) needs the graphs a commit changes
        if !self.opts.bypass_validation && self.store.guard().is_some() {
            return Ok(None);
        }
        /// What the clear does with one of its graphs.
        enum Clear {
            /// already dropped by this transaction, or named twice
            Staged,
            /// dropped from the rebuild, with its committed quads
            Drop(u64),
            /// no committed quads: the transaction's own insertions are deleted
            Local,
        }
        // The quads the transaction sees. Staged batches count whole, so this can be
        // high, which only keeps more clears on the quad-by-quad path.
        let staged_runs_total: u64 = self
            .bulk_runs
            .iter()
            .fold(0u64, |acc, (_, r)| acc.saturating_add(r.upper_bound_len()));
        let total = (self.base.len() + self.net_ins + self.bulk.len() as u64 + staged_runs_total)
            .saturating_sub(self.net_del + self.bulk_drop_net_del);
        let mut plan = Vec::with_capacity(graphs.len());
        let mut visible = 0u64;
        let mut seen = rustc_hash::FxHashSet::default();
        for &g in graphs {
            if !seen.insert(g) {
                plan.push(Clear::Staged);
                continue;
            }
            self.check_graph(g)?;
            if self.bulk_drop_set.contains(&g) {
                // Appends can duplicate rows of a spilled replacement. Count
                // their sorted union just as an empty replacement does.
                let appends = self.staged_appends(g)?;
                let runs = self
                    .bulk_runs
                    .iter()
                    .find(|(graph, _)| *graph == g)
                    .map(|(_, runs)| runs);
                visible += diff_staged_runs_checked(
                    appends.as_ref(),
                    runs,
                    &SortedQuadRuns::empty(),
                    || self.opts.check(),
                )?
                .old_count;
                plan.push(Clear::Staged);
            } else {
                let base = self.base.count(Perm::Gspo, &[g.0])?;
                let pi = Perm::Gspo.index();
                let prefix = [g.0];
                let physical = self
                    .base
                    .perm(Perm::Gspo)
                    .count(&self.base.cache, &prefix)?;
                let ins = Delta::count_prefix(&self.delta.ins[pi], &prefix);
                let del = Delta::count_prefix(&self.delta.del[pi], &prefix);
                // the quads the transaction sees in `g`, and the quads of a staged batch
                // that are not among them
                let mut staged = rustc_hash::FxHashSet::default();
                for q in self.bulk.iter().filter(|q| q[3] == g) {
                    if !staged.contains(q) && !self.contains(q)? {
                        staged.insert(*q);
                    }
                }
                visible += (physical + ins).saturating_sub(del) + staged.len() as u64;
                plan.push(if base > 0 {
                    Clear::Drop(base)
                } else {
                    Clear::Local
                });
            }
        }
        let size = usize::try_from(visible).unwrap_or(usize::MAX);
        if self.bulk_plan(load_plan::Entry::InsertBulk, size, false) != LoadPlan::Bulk {
            return Ok(None);
        }
        // the rebuild writes every quad the commit keeps
        let kept = total.saturating_sub(visible);
        if visible.saturating_mul(2) < total {
            return Ok(None);
        }
        // The rebuild writes the kept quads beside the old generation, which stays on
        // disk until the switch. Its peak need is estimated as compaction's is (C13): the
        // generation scaled to the kept quads, plus the builder's temporary files. Kept
        // quads beyond the generation's own come from the overlay or a staged batch, and
        // the terms the transaction's vocabulary added are written with them, so both are
        // charged on top, at least a loaded quad's size each.
        let generation = &self.base.generation;
        let generation_quads = generation.meta.quads;
        let written = if kept == 0 {
            0
        } else {
            let overlay = kept.saturating_sub(generation_quads);
            compaction::rebuild_disk_need(generation.rebuilt_bytes(), generation_quads, kept)
                .saturating_add(overlay.saturating_mul(load_plan::BYTES_PER_QUAD))
                .saturating_add(generation.dvocab.with(|v| v.bytes()) as u64)
        };
        if self.store.check_disk(written).is_err() {
            return Ok(None);
        }
        // A bulk commit's change log record lists its quads only when the states before
        // and after it fit the log's limit together.
        let base_len = self.base.len();
        if let Some(cap) = self.store.bulk_change_cap()
            && base_len.saturating_add(kept) > cap
        {
            return Ok(None);
        }
        let dropping: rustc_hash::FxHashSet<Id> = graphs
            .iter()
            .zip(&plan)
            .filter(|(_, c)| matches!(c, Clear::Drop(_)))
            .map(|(&g, _)| g)
            .collect();
        // staged batches of the cleared graphs go with them
        let clearing: rustc_hash::FxHashSet<Id> = graphs.iter().copied().collect();
        self.bulk.retain(|q| !clearing.contains(&q[3]));
        let runs_before = self.bulk_runs.len();
        self.bulk_runs.retain(|(g, _)| !clearing.contains(g));
        if self.bulk_runs.len() != runs_before {
            self.bulk_runs_rev = self.bulk_runs_rev.wrapping_add(1);
        }
        drop(clearing);
        self.bulk_index = None;
        // Revert the per-quad changes to the dropped graphs, as `replace_graph_bulk`
        // does, so the commit counts only the committed quads it drops.
        if !self.log.is_empty() && !dropping.is_empty() {
            let mut net: rustc_hash::FxHashMap<[Id; 4], u8> = Default::default();
            for &(op, q) in &self.log {
                if dropping.contains(&q[3]) {
                    net.insert(q, op);
                }
            }
            if !net.is_empty() {
                for (q, op) in net {
                    let was_present = self.base.contains(&q)?;
                    if op == WAL_INSERT && !was_present {
                        self.net_ins -= 1;
                    } else if op == WAL_DELETE && was_present {
                        self.net_del -= 1;
                    }
                }
                self.log.retain(|(_, q)| !dropping.contains(&q[3]));
            }
        }
        let mut canceled = rustc_hash::FxHashSet::default();
        for (&g, clear) in graphs.iter().zip(plan) {
            match clear {
                Clear::Staged => {}
                Clear::Drop(base) => self.stage_graph_drop(g, base),
                Clear::Local => {
                    // with no committed quads, the graph holds only this transaction's
                    // insertions, and deleting them cancels them
                    let added: Vec<[Id; 4]> =
                        Delta::range(&self.delta.ins[Perm::Gspo.index()], &[g.0])
                            .map(|k| Perm::Gspo.to_quad(k))
                            .collect();
                    for q in added {
                        self.delete(q)?;
                    }
                    canceled.insert(g);
                }
            }
        }
        // If the default graph had no committed quads, it is empty before and after the
        // commit, so strip its canceled entries so the commit marks the default graph
        // changed (C08) only when it changes. Keep named-graph entries intact so
        // managed-write admission (C25) still sees edits to empty managed graphs.
        if canceled.contains(&Id::DEFAULT_GRAPH) {
            self.log.retain(|(_, q)| q[3] != Id::DEFAULT_GRAPH);
        }
        Ok(Some(visible))
    }

    /// Read-only view of quads buffered via [`insert_bulk`](Self::insert_bulk) or
    /// [`replace_graph_bulk`](Self::replace_graph_bulk) that will be merged into a freshly
    /// built generation on commit and are not yet visible through [`view`](Self::view).
    pub fn staged_bulk_quads(&self) -> &[[Id; 4]] {
        &self.bulk
    }

    /// Read-only view of graphs scheduled for wholesale replacement on commit via
    /// [`replace_graph_bulk`](Self::replace_graph_bulk) or
    /// [`replace_graph_runs`](Self::replace_graph_runs).
    pub fn staged_bulk_drop_graphs(&self) -> &[Id] {
        &self.bulk_drop_graphs
    }

    /// Whether any bounded sorted-run sets are staged for streaming generation rebuild via
    /// [`replace_graph_runs`](Self::replace_graph_runs).
    pub fn has_staged_bulk_runs(&self) -> bool {
        !self.bulk_runs.is_empty()
    }

    /// Read-only view of bounded sorted-run sets staged for streaming generation rebuild via
    /// [`replace_graph_runs`](Self::replace_graph_runs).
    pub fn staged_bulk_runs(&self) -> &[(Id, SortedQuadRuns)] {
        &self.bulk_runs
    }

    /// Replace every quad in `graph` with the deduplicated [`Perm::Gspo`]-ordered quads of
    /// `runs` (all of which must belong to `graph`) in bounded memory.
    ///
    /// Performs a streaming `Gspo` merge-scan against the current graph state to compute
    /// exact `(old_count, new_count, added, removed)` counts, including distinct staged
    /// appends even though they are absent from [`view`](Self::view). The path depends
    /// on the work to replay against that view after discarding superseded appends:
    /// - [`GraphReplacePath::NoOp`]: `added == 0 && removed == 0`, leaving the transaction
    ///   unchanged and dropping `runs` immediately.
    /// - [`GraphReplacePath::WalDelta`]: small delta against the view or a transaction
    ///   ineligible for bulk rebuild, streaming only the
    ///   differing deletes and inserts through the exact WAL path and dropping `runs`.
    /// - [`GraphReplacePath::BulkRebuild`]: large change on a bulk-eligible transaction,
    ///   staging `graph` for wholesale drop and streaming `runs` directly into generation
    ///   rebuild on commit without ever materializing `Vec<[Id; 4]>` in RAM.
    ///
    /// Once a graph is staged via [`GraphReplacePath::BulkRebuild`], per-quad `contains`,
    /// `insert`, and `delete` calls targeting that graph are rejected until commit (edits
    /// to other graphs remain permitted).
    pub fn replace_graph_runs(
        &mut self,
        graph: Id,
        runs: SortedQuadRuns,
    ) -> Result<GraphReplaceOutcome> {
        self.check_graph(graph)?;
        self.opts.check()?;
        if !runs.all_in_graph(graph) {
            return Err(Error::invalid(
                "replace_graph_runs quads must all belong to the target graph",
            ));
        }
        if runs.has_invalid_term() {
            return Err(Error::invalid("cannot store query-local or unbound terms"));
        }
        if self.base.generation.meta.directory.is_some() {
            let check = || self.opts.check();
            let poll = RunPoll::new(&check);
            for key in runs.iter_keys_checked(&poll)? {
                self.check_base_labels(&Perm::Gspo.to_quad(&key?))?;
            }
        }
        self.replace_sorted_graph(graph, runs, false)
    }

    fn staged_appends(&self, graph: Id) -> Result<Option<SortedQuadRuns>> {
        // Poll even when the entire append buffer belongs to other graphs.
        let mut spooler = None;
        for (i, q) in self.bulk.iter().enumerate() {
            if (i + 1).is_multiple_of(INTERRUPT_EVERY as usize) {
                self.opts.check()?;
            }
            if q[3] == graph {
                spooler
                    .get_or_insert_with(|| SortedQuadSpooler::new(QuadRunOptions::default()))
                    .push_checked(*q, || self.opts.check())?;
            }
        }
        spooler
            .map(|s| s.finish_checked(|| self.opts.check()))
            .transpose()
    }

    fn replace_sorted_graph(
        &mut self,
        graph: Id,
        runs: SortedQuadRuns,
        editable: bool,
    ) -> Result<GraphReplaceOutcome> {
        let already_dropped = self.bulk_drop_set.contains(&graph);
        let prev_bulk_runs = self.staged_appends(graph)?;
        // Save small differences on the stack during the counting pass.
        // Protected writes still replay unchanged rows for request checks.
        let mut edits = [(false, [0u64; 4]); 32];
        let mut saved = 0;
        let (diff, wal_edits) = if already_dropped {
            let prev_runs = self
                .bulk_runs
                .iter()
                .find(|(g, _)| *g == graph)
                .map(|(_, r)| r);
            let diff = diff_staged_runs_checked(prev_bulk_runs.as_ref(), prev_runs, &runs, || {
                self.opts.check()
            })?;
            (diff, 0)
        } else {
            let view = (!self.log.is_empty()).then(|| self.view());
            view.as_ref()
                .unwrap_or(&self.base)
                .diff_graph_with_appends(
                    graph,
                    prev_bulk_runs.as_ref(),
                    &runs,
                    || self.opts.check(),
                    |insert, k| {
                        if let Some(slot) = edits.get_mut(saved) {
                            *slot = (insert, k);
                            saved += 1;
                        }
                    },
                )?
        };
        // A plain append is invisible to per-quad edits. Even an identical
        // vector must move those rows into the WAL or an editable dropped graph.
        let normalize = editable && !already_dropped && prev_bulk_runs.is_some();
        drop(prev_bulk_runs);
        let identical = diff.added == 0 && diff.removed == 0;
        if identical && !normalize && self.requested.is_none() {
            // A vector replacement restores per-quad edits even when the
            // prior spilled replacement happened to contain exactly these rows.
            if editable && self.has_bulk_runs_for(graph) {
                self.clear_staged_for_graph(graph);
                self.bulk.extend(runs.into_graph());
            }
            return Ok(GraphReplaceOutcome {
                old_count: diff.old_count,
                new_count: diff.new_count,
                added: 0,
                removed: 0,
                path: GraphReplacePath::NoOp,
            });
        }
        if !already_dropped
            && !self.will_bulk_replace(usize::try_from(wal_edits).unwrap_or(usize::MAX), 0)
        {
            // Checkpoint transaction WAL state before streaming deletes and inserts so any
            // mid-replay error restores cleanly and never leaves a committable partial edit.
            let saved_delta = self.delta.clone();
            let saved_log_len = self.log.len();
            let saved_net_ins = self.net_ins;
            let saved_net_del = self.net_del;
            let saved_requested_len = self.requested.as_ref().map(Vec::len);
            // Protected transactions must record the request even when
            // there are no edits. Reuse the rollback checkpoint on read errors.
            if (wal_edits != 0 || self.requested.is_some())
                && let Err(e) = if self.requested.is_none() && saved as u64 == wal_edits {
                    edits[..saved].iter().try_for_each(|&(insert, key)| {
                        self.opts.check()?;
                        let q = Perm::Gspo.to_quad(&key);
                        if insert {
                            self.insert(q)?;
                        } else {
                            self.delete(q)?;
                        }
                        Ok(())
                    })
                } else {
                    self.apply_graph_runs_wal(graph, &runs, diff.old_count)
                }
            {
                self.delta = saved_delta;
                self.log.truncate(saved_log_len);
                self.net_ins = saved_net_ins;
                self.net_del = saved_net_del;
                if let (Some(r), Some(len)) = (self.requested.as_mut(), saved_requested_len) {
                    r.truncate(len);
                }
                return Err(e);
            }
            self.clear_staged_for_graph(graph);
            drop(runs);
            return Ok(GraphReplaceOutcome {
                old_count: diff.old_count,
                new_count: diff.new_count,
                added: diff.added,
                removed: diff.removed,
                path: if identical {
                    GraphReplacePath::NoOp
                } else {
                    GraphReplacePath::WalDelta
                },
            });
        }
        // Compute all fallible base lookups before mutating transaction state so a failure
        // leaves the transaction unchanged.
        let mut log_ins_sub = 0u64;
        let mut log_del_sub = 0u64;
        let mut has_log_for_graph = false;
        if !self.log.is_empty() {
            let mut net_for_graph: rustc_hash::FxHashMap<[Id; 4], u8> = Default::default();
            for &(op, q) in &self.log {
                if q[3] == graph {
                    net_for_graph.insert(q, op);
                }
            }
            if !net_for_graph.is_empty() {
                has_log_for_graph = true;
                for (q, op) in net_for_graph {
                    let was_present = self.base.contains(&q)?;
                    if op == WAL_INSERT && !was_present {
                        log_ins_sub += 1;
                    } else if op == WAL_DELETE && was_present {
                        log_del_sub += 1;
                    }
                }
            }
        }
        let base_drop_count = if !already_dropped {
            Some(self.base.count(Perm::Gspo, &[graph.0])?)
        } else {
            None
        };
        self.clear_staged_for_graph(graph);
        if has_log_for_graph {
            self.net_ins -= log_ins_sub;
            self.net_del -= log_del_sub;
            self.log.retain(|(_, q)| q[3] != graph);
        }
        if let Some(base_count) = base_drop_count {
            self.stage_graph_drop(graph, base_count);
        }
        if editable {
            let quads = runs.into_graph();
            if self.bulk.is_empty() {
                self.bulk = quads;
            } else {
                self.bulk.extend(quads);
            }
        } else if !runs.is_empty() {
            self.bulk_runs.push((graph, runs));
            self.bulk_runs_rev = self.bulk_runs_rev.wrapping_add(1);
        }
        Ok(GraphReplaceOutcome {
            old_count: diff.old_count,
            new_count: diff.new_count,
            added: diff.added,
            removed: diff.removed,
            path: GraphReplacePath::BulkRebuild,
        })
    }

    /// Stream exact WAL deletes and inserts for the difference between the transaction's
    /// current view of `graph` and `runs` in ascending [`Perm::Gspo`] order.
    fn apply_graph_runs_wal(
        &mut self,
        graph: Id,
        runs: &SortedQuadRuns,
        old_count: u64,
    ) -> Result<()> {
        let opts = self.opts.clone();
        let check = || opts.check();
        let poll = RunPoll::new(&check);
        if old_count == 0 {
            for key in runs.iter_keys_checked(&poll)? {
                self.insert(Perm::Gspo.to_quad(&key?))?;
            }
            return Ok(());
        }
        let snap = if self.log.is_empty() {
            self.base.clone()
        } else {
            Arc::new(self.view())
        };
        if runs.is_empty() {
            snap.scan_checked(
                Perm::Gspo,
                &[graph.0],
                || opts.check(),
                |chunk| {
                    match chunk {
                        Chunk::Block(b, s, e) => {
                            for i in s..e {
                                poll.step()?;
                                let k = [b.cols[0][i], b.cols[1][i], b.cols[2][i], b.cols[3][i]];
                                self.delete(Perm::Gspo.to_quad(&k))?;
                            }
                        }
                        Chunk::Row(k) => {
                            poll.step()?;
                            self.delete(Perm::Gspo.to_quad(&k))?;
                        }
                    }
                    Ok(true)
                },
            )?;
            return Ok(());
        }
        let mut new_iter = runs.iter_keys_checked(&poll)?;
        let mut next_new = new_iter.next().transpose()?;
        snap.scan_checked(
            Perm::Gspo,
            &[graph.0],
            || opts.check(),
            |chunk| {
                let mut apply_old = |old_k: Key| -> Result<()> {
                    poll.step()?;
                    let mut matched = false;
                    while let Some(nk) = next_new {
                        if nk < old_k {
                            self.insert(Perm::Gspo.to_quad(&nk))?;
                            next_new = new_iter.next().transpose()?;
                        } else if nk == old_k {
                            // Inserts and deletes record their own requests.
                            // Unchanged rows must pass the same commit checks.
                            if let Some(requested) = &mut self.requested {
                                requested.push(Perm::Gspo.to_quad(&nk));
                            }
                            next_new = new_iter.next().transpose()?;
                            matched = true;
                            break;
                        } else {
                            break;
                        }
                    }
                    if !matched {
                        self.delete(Perm::Gspo.to_quad(&old_k))?;
                    }
                    Ok(())
                };
                match chunk {
                    Chunk::Block(b, s, e) => {
                        for i in s..e {
                            apply_old([b.cols[0][i], b.cols[1][i], b.cols[2][i], b.cols[3][i]])?;
                        }
                    }
                    Chunk::Row(k) => {
                        apply_old(k)?;
                    }
                }
                Ok(true)
            },
        )?;
        while let Some(nk) = next_new {
            self.insert(Perm::Gspo.to_quad(&nk))?;
            next_new = new_iter.next().transpose()?;
        }
        Ok(())
    }

    /// Whether replacing a graph of `old_count` quads with `new_count` quads will take
    /// the bulk generation rebuild path rather than per-quad delta deletes and inserts.
    pub fn will_bulk_replace(&self, old_count: usize, new_count: usize) -> bool {
        self.bulk_plan(
            load_plan::Entry::InsertBulk,
            old_count.saturating_add(new_count),
            false,
        ) == LoadPlan::Bulk
    }

    /// Replace every quad in `graph` with `quads` (all of which must belong to `graph`).
    ///
    /// When the exact WAL edit count exceeds `bulk_threshold` and the transaction is eligible for a
    /// bulk rebuild, `graph` is dropped wholesale during generation rebuild and ownership
    /// of `quads` is transferred directly into the bulk staging buffer without per-quad
    /// delta deletions or WAL log entries. Otherwise, the replacement falls back to
    /// transactional deletes and inserts.
    pub fn replace_graph_bulk(&mut self, graph: Id, quads: Vec<[Id; 4]>) -> Result<()> {
        self.check_graph(graph)?;
        if quads.iter().any(|q| q[3] != graph) {
            return Err(Error::invalid(
                "replace_graph_bulk quads must all belong to the target graph",
            ));
        }
        if quads.iter().flatten().any(|id| {
            matches!(id.tag(), Tag::Local | Tag::Undef)
                || id.tag() == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0
        }) {
            return Err(Error::invalid("cannot store query-local or unbound terms"));
        }
        self.opts.check()?;
        if self.base.generation.meta.directory.is_some() {
            for q in &quads {
                self.check_base_labels(q)?;
            }
        }
        self.replace_sorted_graph(graph, SortedQuadRuns::from_graph(graph, quads), true)?;
        Ok(())
    }

    /// Insert many quads. Batches above the store's `bulk_threshold` are not
    /// applied to the delta; on commit they are merged into a freshly built generation
    /// (QLever-style rebuild), which is much faster than per-quad delta inserts. Staged
    /// bulk quads are not visible through [`view`](Self::view) / [`contains`](Self::contains)
    /// before commit.
    pub fn insert_bulk(&mut self, quads: Vec<[Id; 4]>) -> Result<()> {
        if self.opts.graphs.is_some() || self.base.derived.is_some() {
            for q in &quads {
                self.check_graph(q[3])?;
            }
        }
        let hits_staged_runs =
            !self.bulk_runs.is_empty() && quads.iter().any(|q| self.has_bulk_runs_for(q[3]));
        if !hits_staged_runs
            && self.bulk_plan(load_plan::Entry::InsertBulk, quads.len(), false)
                == LoadPlan::Transactional
        {
            for q in quads {
                self.insert(q)?;
            }
            return Ok(());
        }
        if quads.iter().flatten().any(|id| {
            matches!(id.tag(), Tag::Local | Tag::Undef)
                || id.tag() == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0
        }) {
            return Err(Error::invalid("cannot store query-local or unbound terms"));
        }
        if self.base.generation.meta.directory.is_some() {
            for q in &quads {
                self.check_base_labels(q)?;
            }
        }
        if self.bulk.is_empty() {
            self.bulk = quads;
        } else {
            self.bulk.extend(quads);
        }
        self.bulk_index = None;
        Ok(())
    }

    /// The [`LoadPlan`] of a batch of `len` quads staged by `entry`, a bulk insert or a
    /// patch that has met a delete row when `deleted`.
    pub(crate) fn bulk_plan(&self, entry: load_plan::Entry, len: usize, deleted: bool) -> LoadPlan {
        let inputs = load_plan::LoadInputs {
            quads: len as u64,
            restricted: self.opts.graphs.is_some(),
            triple_checks: self.requested.is_some(),
            managed: self.managed.is_some(),
            control: self.control.is_some(),
            deleted,
            ..load_plan::LoadInputs::new(entry, self.store.opts.bulk_threshold)
        };
        // a batch has no sources to read, so its plan cannot fail
        LoadPlan::choose(&inputs, &mut load_plan::NoSources).unwrap_or(LoadPlan::Transactional)
    }

    /// Durably commit and publish a new snapshot. A transaction without net effect (and
    /// without a bulk batch) creates no commit: its receipt carries the unchanged head.
    pub fn commit(self) -> Result<Receipt> {
        self.commit_with_hook(None)
    }

    /// Durably commit and publish a new snapshot, returning both the [`Receipt`] and the
    /// exact published [`Snapshot`] captured before releasing the writer lock.
    ///
    /// When the transaction has no net effect (`receipt.committed == false`), the returned
    /// snapshot is the unchanged base snapshot at which the transaction executed.
    pub fn commit_with_snapshot(self) -> Result<(Receipt, Arc<Snapshot>)> {
        self.commit_with_required_prefixes_and_snapshot(None, BTreeSet::new())
    }

    pub(crate) fn commit_with_hook(
        self,
        hook: Option<crate::guard::CommitHook<'_>>,
    ) -> Result<Receipt> {
        self.commit_with_required_prefixes(hook, BTreeSet::new())
    }

    fn commit_with_required_prefixes(
        self,
        hook: Option<crate::guard::CommitHook<'_>>,
        required_prefixes: BTreeSet<String>,
    ) -> Result<Receipt> {
        self.commit_with_required_prefixes_and_snapshot(hook, required_prefixes)
            .map(|(r, _)| r)
    }

    fn commit_with_required_prefixes_and_snapshot(
        self,
        hook: Option<crate::guard::CommitHook<'_>>,
        required_prefixes: BTreeSet<String>,
    ) -> Result<(Receipt, Arc<Snapshot>)> {
        let span = tracing::info_span!(
            target: "sparkles::commit",
            "commit",
            kind = self.kind.name(),
            seq = tracing::field::Empty,
            inserted = tracing::field::Empty,
            deleted = tracing::field::Empty,
        );
        let _entered = span.enter();
        let mut observation = OrdinarySyncObservation {
            store: self.store,
            sample: None,
        };
        // A bulk transaction owns the writer until commit_inner consumes
        // it, including when the replacement generation is discarded.
        let rebuilding = !(self.bulk.is_empty()
            && self.bulk_runs.is_empty()
            && self.bulk_drop_graphs.is_empty());
        // So does one whose views are maintained at commit. Their passes, their
        // publication and what a refusal discards all return memory to the views' pool.
        let views = self.store.active_commit_views();
        let deferring = rebuilding || views.is_some();
        let span_store = self.store;
        let prior_layer = self.base.derived.is_some();
        let mut candidate = None;
        let commit = || {
            self.commit_inner(
                &mut observation.sample,
                &mut candidate,
                hook,
                required_prefixes,
                views.as_deref(),
            )
        };
        let r = if deferring {
            crate::sparql::pool::QueryPool::with_deferred_release_wakes(commit)
        } else {
            commit()
        };
        drop(observation);
        // The consumed transaction has rolled back and released the writer. Only now is
        // the candidate of a dry run given the dictionary it keeps.
        let r = match (r, candidate) {
            (Err(Error::DryRun(mut preview)), Some(candidate)) => {
                preview.states = Some(candidate.detach(span_store)?);
                Err(Error::DryRun(preview))
            }
            (r, _) => r,
        };
        if let Ok((receipt, snap)) = &r
            && receipt.committed
            && let Some(root) = span_store.root()
        {
            if let Some(layer) = snap.derived_layer()
                && let Err(error) = layer.persist(root)
            {
                tracing::warn!(target: "sparkles::store", %error, "derived layer cache unavailable on reopen");
            }
            if prior_layer {
                derived::retire(root, receipt.commit.seq - 1);
            }
        }
        if let Ok((r, _)) = &r
            && r.committed
        {
            // as i64: exporters render u64 fields as strings
            span.record("seq", r.commit.seq as i64);
            span.record("inserted", r.commit.inserted as i64);
            span.record("deleted", r.commit.deleted as i64);
        }
        r
    }

    fn commit_inner(
        mut self,
        sync: &mut Option<(SyncPath, std::time::Duration)>,
        candidate: &mut Option<overlay::PendingCandidate>,
        hook: Option<crate::guard::CommitHook<'_>>,
        required_prefixes: BTreeSet<String>,
        commit_views: Option<&dyn CommitViews>,
    ) -> Result<(Receipt, Arc<Snapshot>)> {
        self.store.check_writable_role()?;
        self.store.check_branch_writable()?;
        self._callback_owner.check()?;
        if self.guard.poisoned
            || (!self.idle_group && self.store.group.as_ref().is_some_and(|g| g.failed()))
        {
            return Err(Error::Poisoned);
        }
        if self.layer.is_some() && self.is_dirty() {
            return Err(Error::invalid("derived layers require an isolated commit"));
        }
        let grouped = self.group_admitted(hook.is_some());
        // A dependent no-op, preview, validation, bulk rebuild or other fallback
        // cannot acknowledge or capture a speculative predecessor.
        if !grouped || (self.net_ins == 0 && self.net_del == 0) {
            self.drain_predecessors()?;
        } else if !self.idle_group
            && self.opts.no_wait
            && self.store.group.as_ref().is_some_and(|g| !g.idle())
        {
            // A write that will not wait must not park behind another commit's fence.
            // On an idle coordinator it seals and leads its own group of one directly.
            return Err(Error::WriterBusy);
        }
        // a commit with a merge record (a merge, or a commit a merge replays) passes
        let as_new_branch = self.opts.preview_as_new_branch && self.opts.dry_run.is_some();
        if (self.is_dirty()
            || self.force
            || (!self.source_prefixes_only && !self.staged_prefixes.is_empty()))
            && self.merge.is_none()
            && !as_new_branch
        {
            self.store.check_protected(self.kind)?;
        }
        self.check_requested_all()
            .map_err(|e| self.store.after_refusal(e, Some(&self.opts)))?;
        // The managed-graph boundary: before the dry run, so that a preview shows the
        // refusal, and whatever the validation options or the merge record say.
        // The base snapshot decodes the terms this transaction added, which its
        // generation's update vocabulary holds.
        if self.is_dirty() || self.force {
            let admitted = self
                .store
                .admit_managed_commit(
                    &self.base,
                    &self.log[..self.gate_records_start.unwrap_or(self.log.len())],
                    self.bulk
                        .iter()
                        .map(|q| q[3])
                        .chain(self.bulk_runs.iter().map(|(g, _)| *g))
                        .chain(self.bulk_drop_graphs.iter().copied()),
                    self.managed.as_ref(),
                )
                .map_err(|e| self.store.after_refusal(e, Some(&self.opts)))?;
            self.configuration = admitted.configuration;
            self.managed_admission = Some(admitted);
            if self.configuration_expected != self.configuration.configuration().is_some() {
                return Err(managed_history::unavailable(
                    "configuration coverage changed during an admitted writer",
                ));
            }
        }
        // a write cancelled (its client gone) or past its deadline publishes nothing
        self.opts.check()?;
        if self.control.is_some()
            && (!self.bulk.is_empty()
                || !self.bulk_runs.is_empty()
                || !self.bulk_drop_graphs.is_empty())
        {
            return Err(Error::invalid(
                "a bulk transaction cannot stage control records",
            ));
        }
        if self.bulk.is_empty() && self.bulk_runs.is_empty() && self.bulk_drop_graphs.is_empty() {
            if let Some(dr) = self.opts.dry_run.clone() {
                self.store.failpoint("before-publish-gate");
                let publish_gate = self.store.check_publish_gated(&self.opts)?;
                drop(publish_gate);
                if self.net_ins == 0 && self.net_del == 0 && !self.force {
                    self.check_protected_prefixes()?;
                }
                let preview = self.preview_log(&dr)?;
                *candidate = dr.retain_states.then(|| self.pending_candidate(&dr));
                return Err(Error::DryRun(Box::new(preview)));
            }
            if self.net_ins == 0 && self.net_del == 0 && !self.force {
                if self.control_staged() {
                    // control changes alone: a control-only frame, not a commit. Evaluate
                    // `prefix_filter` BEFORE acquiring `metadata_publish_gate` or
                    // `publish_fence`, and reconcile staged prefixes against the control
                    // frame sequence inside `publish_control_only`.
                    let staged_prefixes = std::mem::take(&mut self.staged_prefixes);
                    let filter_rejected = self.store.evaluate_prefix_filter(&staged_prefixes);
                    self.store.failpoint("before-publish-gate");
                    let _publish_gate = self.store.check_publish_gated(&self.opts)?;
                    return self.publish_control_only(staged_prefixes, filter_rejected);
                }
                // no net change: no commit, nothing to validate or publish
                if let Some(edits) = self.prefix_edits.take() {
                    let eval = self.store.evaluate_edits(&edits);
                    self.store.failpoint("before-publish-gate");
                    let _publish_gate = self.store.check_publish_gated(&self.opts)?;
                    self.store.apply_prefix_edits(&edits, &eval, self.kind)?;
                } else if !self.staged_prefixes.is_empty() {
                    let staged = std::mem::take(&mut self.staged_prefixes);
                    let filter_rejected = self.store.evaluate_prefix_filter(&staged);
                    self.store.failpoint("before-publish-gate");
                    let _publish_gate = self.store.check_publish_gated(&self.opts)?;
                    self.store.add_prefixes_pre_filtered(
                        &staged,
                        &filter_rejected,
                        self.source_prefixes_only.then_some(self.kind),
                    )?;
                } else if self.opts.before_publish.is_some() {
                    self.store.failpoint("before-publish-gate");
                    let _publish_gate = self.store.check_publish_gated(&self.opts)?;
                }
                let head = self.guard.head;
                return Ok((
                    Receipt {
                        dataset_id: self.store.owner_dataset_id(),
                        committed: false,
                        commit: head,
                        validation: None,
                        annotation: self.store.annotation(head.seq).unwrap_or_default(),
                    },
                    self.base.clone(),
                ));
            }
            let head = self.guard.head.seq;
            let validation = self.store.run_guard(
                &self.base,
                || Arc::new(self.view()),
                self.kind,
                crate::guard::Changes::Log(&self.log),
                &self.opts,
                head,
            );
            let validation = match validation {
                // A refusal is reported only when the state it was judged against is
                // durable. If its fence fails instead, the write is refused as poisoned.
                Err(e) => {
                    return Err(self.store.after_refusal(e, Some(&self.opts)));
                }
                other => other?,
            };
            // The views maintained at commit run after the guard and before anything of
            // the commit is written. A commit admitted to a group before the first such
            // view was defined, and one that installs a derived layer, leave them to the
            // views' own thread.
            let views = if grouped || self.layer.is_some() {
                None
            } else {
                self.maintain_views(commit_views)?
            };
            let done = self.publish_checked(validation, grouped, hook, &required_prefixes, sync)?;
            if let Some(views) = views {
                views.published(&done.1);
            }
            return Ok(done);
        }
        // Build the new generation from this transaction's view (base + uncommitted delta)
        // plus the bulk quads (and excluding any bulk-dropped graphs); switching CURRENT
        // is the atomic commit point, so the transaction's small changes need no WAL records.
        let dirty = self.is_dirty();
        let bulk = std::mem::take(&mut self.bulk);
        let bulk_runs: Vec<SortedQuadRuns> = std::mem::take(&mut self.bulk_runs)
            .into_iter()
            .map(|(_, r)| r)
            .collect();
        let drop_graphs = std::mem::take(&mut self.bulk_drop_graphs);
        self.bulk_drop_set.clear();
        self.bulk_index = None;
        let drop_net_del = std::mem::take(&mut self.bulk_drop_net_del);
        let log = std::mem::take(&mut self.log);
        let default_graph = log.iter().any(|(_, q)| q[3] == Id::DEFAULT_GRAPH)
            || bulk.iter().any(|q| q[3] == Id::DEFAULT_GRAPH)
            || bulk_runs.iter().any(SortedQuadRuns::has_default_graph)
            || drop_graphs.contains(&Id::DEFAULT_GRAPH);
        let view = self.take_view_for_rebuild(dirty);
        // A dry run builds from the terms in memory and rolls them back. Writing them
        // would rewrite a legacy file framed and raise the dataset's reader for a write
        // that never happens.
        if self.opts.dry_run.is_none() {
            self.base.generation.dvocab.sync()?;
        }
        let commit = BulkCommit {
            hook,
            kind: self.kind,
            net_del: self
                .net_del
                .checked_add(drop_net_del)
                .ok_or_else(|| Error::invalid("bulk deletion count overflow"))?,
            start_len: self.base.len(),
            default_graph,
            admission: self.managed_admission.take(),
            skip_if_unchanged: false,
            staged_prefixes: std::mem::take(&mut self.staged_prefixes),
            required_prefixes,
            prefix_edits: self.prefix_edits.take(),
            drop_all: false,
        };
        let check = (Some(log.as_slice()), &self.opts);
        let (_, receipt, published_snap) = self.store.rebuild_locked(
            &mut self.guard,
            &view,
            &[],
            bulk,
            bulk_runs,
            &drop_graphs,
            commit,
            check,
        )?;
        Ok((receipt, published_snap))
    }

    /// Refuse a dry run that changes no data where the write would be refused for its
    /// prefixes on a protected branch, by the rules that publication applies. A failed
    /// precondition comes first in the write, so the preview reports that instead.
    fn check_protected_prefixes(&self) -> Result<()> {
        let store = self.store;
        if self.opts.preview_as_new_branch
            || self.merge.is_some()
            || self.check_precondition().is_err()
        {
            return Ok(());
        }
        let Err(refused) = store.check_protected(self.kind) else {
            return Ok(());
        };
        let changes = if let Some(edits) = &self.prefix_edits {
            let eval = store.evaluate_edits(edits);
            let prepared = store.prepare_prefix_edits(edits, &eval)?;
            prepared.next.is_some()
        } else {
            let cur = store.prefixes.lock();
            self.staged_prefixes
                .iter()
                .any(|(name, iri)| cur.get(name) != Some(iri))
        };
        if changes { Err(refused) } else { Ok(()) }
    }

    /// Write and publish a commit that has passed its guard, its small changes through the
    /// write-ahead log.
    fn publish_checked(
        &mut self,
        validation: Option<Arc<crate::guard::ValidationSummary>>,
        grouped: bool,
        hook: Option<crate::guard::CommitHook<'_>>,
        required_prefixes: &BTreeSet<String>,
        sync: &mut Option<(SyncPath, std::time::Duration)>,
    ) -> Result<(Receipt, Arc<Snapshot>)> {
        let staged_prefixes = std::mem::take(&mut self.staged_prefixes);
        // Evaluate user-supplied `prefix_filter` before acquiring `metadata_publish_gate`
        // or `publish_fence` so a blocking filter cannot stall branch deletion/retirement
        // and any concurrent deletion is observed immediately under the fence.
        let filter_eval = self.store.evaluate_prefix_filter(&staged_prefixes);
        let edits = self.prefix_edits.take();
        let edit_eval = edits.as_ref().map(|e| self.store.evaluate_edits(e));
        let changes_prefixes = !staged_prefixes.is_empty() || edits.is_some();
        // Phase 1 of `before_publish` runs outside `metadata_publish_gate` and
        // `publish_fence`, followed by `CommitIntent::persist` (also strictly outside
        // both gates), and then Phase 2 acquires both gates and rechecks writability.
        self.store.failpoint("before-publish-gate");
        self.store.check_publish_ordinary(&self.opts)?;
        let target_seq = self.guard.head.seq + 1;
        let armed = if hook.is_some() {
            if let Some(m) = &self.opts.message {
                crate::annotations::validate_message(m)?;
            }
            self.store
                .arm_commit_hook_outer(&mut self.guard, hook, target_seq, &self.opts)?
        } else {
            ArmedCommitHook::none(&self.guard)
        };
        let lock_liveness = !grouped || self.guard.wal.is_none() || changes_prefixes;
        let fences = match self.store.lock_publish_fences(&self.opts, lock_liveness) {
            Ok(fences) => fences,
            Err(e) => {
                armed.retire(&mut self.guard, true);
                return Err(e);
            }
        };
        if !changes_prefixes {
            if self.guard.wal.is_none() {
                return self.publish_memory(validation, armed, fences, None);
            }
            return self.publish_grouped(validation, grouped, sync, armed, fences, None);
        }
        let store = self.store;
        let prepared = match (&edits, &edit_eval) {
            (Some(edits), Some(eval)) => store.prepare_prefix_edits(edits, eval),
            _ => store.prepare_added_prefixes_with_eval(
                &staged_prefixes,
                required_prefixes,
                &filter_eval,
            ),
        };
        let mut prep = match prepared {
            Ok(prep) => prep,
            Err(e) => {
                drop(fences);
                armed.retire(&mut self.guard, true);
                return Err(e);
            }
        };
        if let Some(next) = prep.next.take() {
            prep.arm_staged_fence(store);
            if let Err(e) = store.stage_prefixes_for_commit(target_seq, None, &next) {
                let cleaned = store.clear_staged_prefixes().is_ok();
                if cleaned {
                    prep.disarm_staged_fence();
                } else {
                    self.guard.poisoned = true;
                }
                drop(prep);
                drop(fences);
                armed.retire(&mut self.guard, cleaned);
                return Err(e);
            }
            let staged = Some(StagedCommitPrefixes { prep, next });
            if self.guard.wal.is_none() {
                return self.publish_memory(validation, armed, fences, staged);
            }
            return self.publish_grouped(validation, grouped, sync, armed, fences, staged);
        }
        let skipped = prep.skipped;
        drop(prep);
        store.warn_skipped_prefixes(skipped);
        if self.guard.wal.is_none() {
            return self.publish_memory(validation, armed, fences, None);
        }
        self.publish_grouped(validation, grouped, sync, armed, fences, None)
    }

    /// Whether this commit joins a group. A commit of a store with group commit on that
    /// does not is counted under the first reason it fell back for.
    fn group_admitted(&self, tracked: bool) -> bool {
        let why = match self
            .store
            .group_check(self.kind, &self.opts, &self.guard, self.idle_group)
        {
            Err(None) => return false,
            Err(Some(why)) => Some(why),
            Ok(())
                if !self.bulk.is_empty()
                    || !self.bulk_runs.is_empty()
                    || !self.bulk_drop_graphs.is_empty() =>
            {
                Some(Fallback::Bulk)
            }
            // A tracked write must reserve its sequence through a solo commit.
            Ok(()) if tracked => Some(Fallback::Kind),
            // a managed commit is stamped with the sequence number after the head; a
            // branch-metadata hook holds `metadata_publish_gate` and must drop it
            // immediately after its solo WAL fence rather than across `group.wait()`.
            Ok(())
                if self.force
                    || self.merge.is_some()
                    || self.managed.is_some()
                    || self.control.is_some()
                    || !self.staged_prefixes.is_empty()
                    || self.prefix_edits.is_some()
                    || self
                        .opts
                        .before_publish
                        .as_ref()
                        .is_some_and(|h| h.has_branch_metadata()) =>
            {
                Some(Fallback::Kind)
            }
            Ok(()) if self.wal_bytes() > group::MAX_BYTES => Some(Fallback::Size),
            Ok(()) if self.net_ins == 0 && self.net_del == 0 => Some(Fallback::Noop),
            Ok(()) => None,
        };
        if let Some(why) = why {
            self.store.commit_stats.fell_back(why);
        }
        // a no-op is counted, but still drains and returns without writing to the log
        if why.is_some() {
            return why == Some(Fallback::Noop);
        }
        true
    }

    fn drain_predecessors(&mut self) -> Result<()> {
        if !self.idle_group {
            return self.store.drain_group(&mut self.guard, Some(&self.opts));
        }
        if self.store.group.is_some() {
            self.opts.check()?;
        }
        Ok(())
    }

    /// Roll back staged prefixes, drop prefix locks and publish fences, and then retire
    /// any armed `CommitIntent` strictly outside prefix locks, `publish_fence`, and
    /// `metadata_publish_gate`, keeping the writer poisoned if any rollback failed.
    fn abort_pre_durable(
        &mut self,
        staged: Option<StagedCommitPrefixes<'_>>,
        fences: PublishFences,
        armed: ArmedCommitHook<'_>,
        other_rollback_ok: bool,
    ) {
        let mut cleaned = other_rollback_ok;
        if let Some(mut staged) = staged {
            if self.store.clear_staged_prefixes().is_ok() {
                staged.prep.disarm_staged_fence();
            } else {
                cleaned = false;
                self.guard.poisoned = true;
            }
            drop(staged);
        }
        drop(fences);
        armed.retire(&mut self.guard, cleaned);
    }

    fn publication_message(&self) -> Result<Option<Arc<str>>> {
        if let Some(marker) = &self.request_marker {
            return Ok(Some(marker.clone()));
        }
        match &self.opts.message {
            Some(m) => crate::annotations::validate_message(m),
            None => Ok(None),
        }
    }

    /// Publish a commit of an in-memory store, which has no write-ahead log (X16 Phase 6).
    fn publish_memory(
        &mut self,
        validation: Option<Arc<crate::guard::ValidationSummary>>,
        armed: ArmedCommitHook<'_>,
        fences: PublishFences,
        staged: Option<StagedCommitPrefixes<'_>>,
    ) -> Result<(Receipt, Arc<Snapshot>)> {
        let gen_ = &self.base.generation;
        let message = match self.publication_message() {
            Ok(msg) => msg,
            Err(e) => {
                self.abort_pre_durable(staged, fences, armed, true);
                return Err(e);
            }
        };
        if let Err(e) = self.check_storage() {
            self.abort_pre_durable(staged, fences, armed, true);
            return Err(e);
        }
        if let Err(e) = gen_.dvocab.sync() {
            self.abort_pre_durable(staged, fences, armed, true);
            return Err(e);
        }
        let c = self.next_commit(validation.as_deref());
        let control = match self.control_frame(c.seq, c.timestamp_ms) {
            Ok(control) => control,
            Err(e) => {
                self.abort_pre_durable(staged, fences, armed, true);
                return Err(e);
            }
        };
        let tracked = armed.is_tracked();
        let annotation = match self
            .store
            .annotate_checked(&c, message, || Some(self.change_lines()))
        {
            Ok(ann) => ann,
            Err((e, ann_rollback_failed)) => {
                if ann_rollback_failed {
                    self.guard.poisoned = true;
                }
                self.abort_pre_durable(staged, fences, armed, !ann_rollback_failed);
                return Err(e);
            }
        };
        let next_bnode = self.guard.next_bnode;
        if let Some(m) = self.merge.as_mut() {
            m.seq = c.seq;
            let rec = *m;
            if let Err(e) = self.store.branching.merges.lock().append(rec) {
                let undone = self.store.undo_annotation(c.seq).is_ok();
                if !undone {
                    self.guard.poisoned = true;
                }
                self.abort_pre_durable(staged, fences, armed, undone);
                return Err(e);
            }
            self.store.failpoint("merge-recorded");
        }
        if let Some(tap) = self.guard.tap.as_mut() {
            if tap.active.load(Ordering::Acquire) {
                tap.push(compaction::TapCommit {
                    info: c,
                    next_bnode,
                    changes: self.log.clone(),
                    configuration: self.configuration,
                });
            } else {
                self.guard.tap = None;
            }
        }
        let change = self.store.change_of_log(
            &c,
            self.opts.author.clone(),
            annotation.message.clone(),
            gen_,
            &self.log,
        );
        self.guard.head = c;
        let mut skipped_prefixes = 0usize;
        if let Some(StagedCommitPrefixes { mut prep, next }) = staged {
            if let Err(e) = self.store.install_staged_prefixes(&next) {
                self.guard.poisoned = true;
                drop(prep);
                drop(fences);
                return Err(e);
            }
            prep.disarm_staged_fence();
            *prep.cur = next;
            self.store.bump_query_config_revision();
            skipped_prefixes = prep.skipped;
            drop(prep);
        }
        self.store
            .replication
            .lock()
            .mem_commit_bnodes
            .insert(c.seq, next_bnode);
        self.store.compaction.committed(c.timestamp_ms);
        if let Some(m) = self.merge
            && let Some(set) = self.store.branching.set()
        {
            set.note_merges(self.store.dataset_id(), &[m], false);
        }
        let mut snap = SnapshotBuilder::after(&self.base, c.seq)
            .delta(std::mem::take(&mut self.delta))
            .build();
        snap.derived = self.layer.take();
        self.store.maintain_text(&mut snap, &self.log);
        self.store.maintain_geo(&mut snap, &self.base, &self.log);
        let snap = Arc::new(snap);
        // Register the admitted direct publication tail BEFORE `publish_committed` drops
        // `fences` so branch deletion/retirement waits for `CommitGuard::committed`,
        // snapshot installation, and control-state publication.
        let _publish_tail = self.store.branching.publish_tails.enter();
        self.store.publish_committed(Publication::Commit(Committed {
            info: c,
            snapshot: snap.clone(),
            configuration: self.configuration,
            log_end: None,
            changes: Some(&self.log),
            change,
            validated: validation.is_some(),
            release_fences: fences,
        }));
        self.store.warn_skipped_prefixes(skipped_prefixes);
        if let Some((_, state)) = control {
            self.store.control.store(Some(Arc::new(state)));
        }
        if tracked {
            self.guard.poisoned = false;
        }
        drop(_publish_tail);
        Ok((
            Receipt {
                dataset_id: self.store.owner_dataset_id(),
                committed: true,
                commit: c,
                validation,
                annotation,
            },
            snap,
        ))
    }

    /// The bytes the commit appends to the WAL.
    fn wal_bytes(&self) -> u64 {
        (self.log.len() as u64 + 1 + u64::from(self.configuration_expected)) * WAL_REC as u64
            + self.control_wal_bytes()
    }

    /// The pending dictionary and annotation records counted with a persistent commit.
    fn pending_storage_bytes(&self, terms_from: u64, message: Option<&str>) -> Result<(u64, u64)> {
        if self.store.root.is_none() {
            return Ok((0, 0));
        }
        Ok((
            self.base
                .generation
                .dvocab
                .key_bytes(terms_from, || self.opts.check())?,
            crate::annotations::record_len(message, self.store.commit_digests()),
        ))
    }

    /// The most this commit may preallocate in the WAL past its records (see
    /// [`StoreOptions::wal_prealloc_bytes`]): none when that would take the disk below
    /// the free space the store keeps. The preallocation only saves time, so it never
    /// makes a commit fail. The quota does not count it.
    fn wal_prealloc(&self) -> u64 {
        let p = self.store.opts.wal_prealloc_bytes;
        let wal_bytes = self.wal_bytes();
        if p == 0 || self.guard.wal_len + wal_bytes <= self.guard.tail.alloc() {
            return p;
        }
        if self.store.check_disk(wal_bytes + p + 4096).is_err() {
            return 0;
        }
        p
    }

    /// The in-memory size of the store after this transaction (in-memory stores).
    fn memory_size(&self) -> u64 {
        self.store.state_memory(&self.base.generation, &self.delta)
    }

    /// The storage checks of a commit through the WAL: the free disk space the store
    /// keeps, and for a commit that adds quads the quota or the in-memory size limit.
    fn check_storage(&self) -> Result<()> {
        let bytes = self.wal_bytes();
        self.check_storage_for(self.net_ins > 0, bytes, bytes)
    }

    fn check_storage_for(&self, inserts: bool, quota_bytes: u64, disk_bytes: u64) -> Result<()> {
        // grouped commits queued for their fence have not written their records and terms
        // yet, nor running fences their preallocation, so the free space on disk does not
        // show them
        self.store
            .check_disk(disk_bytes.saturating_add(self.store.quota.unwritten()))?;
        if inserts {
            self.store.quota.check_commit(quota_bytes)?;
        }
        // Deletions free nothing in an overlay, whose base belongs to another store.
        if (inserts || self.store.overlay.is_some())
            && self.store.root.is_none()
            && self.store.opts.max_memory_bytes.is_some()
        {
            self.store.check_memory(self.memory_size())?;
        }
        Ok(())
    }

    /// The commit this transaction makes through the WAL, after the head.
    fn next_commit(&self, validation: Option<&crate::guard::ValidationSummary>) -> CommitInfo {
        let head = self.guard.head;
        CommitInfo {
            seq: head.seq + 1,
            timestamp_ms: self.stamp.unwrap_or_else(|| self.store.commit_time(&head)),
            kind: self.kind,
            inserted: self.net_ins,
            deleted: self.net_del,
            quads: (head.quads + self.net_ins).saturating_sub(self.net_del),
            generation: commit::generation_number(&self.base.generation.name),
            bulk: false,
            exact: true,
            reconstructed: false,
            default_graph: self.log.iter().any(|(_, q)| q[3] == Id::DEFAULT_GRAPH),
            unvalidated: validation
                .is_some_and(|v| v.status == crate::guard::GuardStatus::Bypassed),
        }
    }

    /// Preview this transaction instead of committing it (see [`crate::preview`]):
    /// what the commit would be, with the changes `dr` asks for. Nothing is written,
    /// and the terms it added are removed again.
    pub fn preview(mut self, dr: crate::preview::DryRun) -> Result<crate::preview::Preview> {
        self.opts.dry_run = Some(dr);
        crate::preview::catch(self.commit())
    }

    /// The net changes of this transaction as canonical N-Quads lines: (deleted,
    /// inserted). The log holds effective changes only, so a quad was present at the
    /// start iff its first change is a delete, and is present at the end iff its last
    /// change is an insert.
    fn change_lines(&self) -> (Vec<String>, Vec<String>) {
        let mut ends: rustc_hash::FxHashMap<[Id; 4], (u8, u8)> = Default::default();
        for (op, q) in &self.log {
            ends.entry(*q).or_insert((*op, *op)).1 = *op;
        }
        let view = self.view();
        let (mut deleted, mut inserted) = (Vec::new(), Vec::new());
        for (q, (first, last)) in ends {
            let (was, is) = (first == WAL_DELETE, last == WAL_INSERT);
            if was == is {
                continue;
            }
            let Some(t) = view.quad_to_terms(&q) else {
                continue;
            };
            let line = crate::annotations::nquads_line(&t);
            if was { &mut deleted } else { &mut inserted }.push(line);
        }
        (deleted, inserted)
    }
}

/// The graphs [`Store::replace`] clears before loading.
#[derive(Clone, Debug)]
pub enum ReplaceTarget {
    Default,
    Named(NamedNode),
    /// every graph, default included
    All,
    /// These graphs, the default graph as `None` (a stored mapping's run in replace mode)
    Graphs(Vec<Option<NamedNode>>),
}

/// Convenience helper for tests and the CLI.
pub fn named(iri: &str) -> NamedNode {
    NamedNode::new_unchecked(iri)
}

/// Whether `<root>/validation.json` asks for write-time validation (any mode but
/// `off`). Only the mode is read: the store does not depend on the validator. A file that
/// does not parse also requires a guard (fail closed).
fn guard_required_by(root: &Path) -> bool {
    match std::fs::read(root.join(crate::guard::config::CONFIG_FILE)) {
        Ok(b) => !crate::guard::config::is_off(&b),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Read and validate [`STAGED_PREFIXES_FILE`] without mutating any file on disk.
///
/// Called early during [`Store::open_inner`] so an unknown `format_version` or corrupt
/// sidecar refuses cleanly before WAL tail truncation or catalog changes occur.
fn parse_staged_prefixes_file(root: &Path) -> Result<Option<StagedPrefixesRecord>> {
    let staged_path = root.join(STAGED_PREFIXES_FILE);
    let bytes = match std::fs::read(&staged_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
        Error::Corrupt(format!(
            "{}: malformed staged prefixes file: {e}",
            staged_path.display()
        ))
    })?;
    let found_u64 = raw
        .get("format_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            Error::Corrupt(format!(
                "{}: missing or invalid format_version",
                staged_path.display()
            ))
        })?;
    let found = u32::try_from(found_u64).unwrap_or(u32::MAX);
    match found {
        STAGED_PREFIXES_FORMAT_VERSION_V1 => {
            let v1: StagedPrefixesFileV1 = serde_json::from_value(raw).map_err(|e| {
                Error::Corrupt(format!(
                    "{}: invalid v1 staged prefixes payload: {e}",
                    staged_path.display()
                ))
            })?;
            Ok(Some(StagedPrefixesRecord {
                commit_seq: v1.commit_seq,
                control_seq: None,
                prefixes: v1.prefixes,
            }))
        }
        STAGED_PREFIXES_FORMAT_VERSION => {
            let v2: StagedPrefixesFileV2 = serde_json::from_value(raw).map_err(|e| {
                Error::Corrupt(format!(
                    "{}: invalid v2 staged prefixes payload: {e}",
                    staged_path.display()
                ))
            })?;
            Ok(Some(StagedPrefixesRecord {
                commit_seq: v2.commit_seq,
                control_seq: Some(v2.control_seq),
                prefixes: v2.prefixes,
            }))
        }
        _ => Err(Error::Unsupported(format!(
            "{}: unsupported staged prefixes format_version {found}; supported versions are {STAGED_PREFIXES_FORMAT_VERSION_V1} and {STAGED_PREFIXES_FORMAT_VERSION}",
            staged_path.display()
        ))),
    }
}

pub(crate) fn preflight_staged_prefixes(root: &Path) -> Result<()> {
    let _ = parse_staged_prefixes_file(root)?;
    Ok(())
}

/// Reconcile any crash-recoverable [`STAGED_PREFIXES_FILE`] against the store's recovered
/// durable commit head `head_seq` (and durable control sequence `control_seq` for
/// control-only transactions).
///
/// If the staged commit (or control frame) reached the recovered head, install the staged
/// prefix map into `prefixes.json` and update `prefixes`. Otherwise discard the uncommitted
/// staging file so prefixes stay aligned with the rolled-back state. Unknown
/// `format_version` values are refused cleanly with [`Error::Unsupported`].
fn reconcile_staged_prefixes(
    root: &Path,
    head_seq: u64,
    control_seq: Option<u64>,
    prefixes: &mut BTreeMap<String, String>,
) -> Result<()> {
    let write_tmp = root.join(STAGED_PREFIXES_WRITE_TMP);
    if write_tmp.exists() {
        let _ = std::fs::remove_file(&write_tmp);
    }
    let staged_path = root.join(STAGED_PREFIXES_FILE);
    let Some(staged) = parse_staged_prefixes_file(root)? else {
        return Ok(());
    };
    let committed = match staged.control_seq {
        Some(cseq) => control_seq.is_some_and(|recovered| recovered >= cseq),
        None => staged.commit_seq <= head_seq,
    };
    if committed {
        write_atomic(
            &root.join("prefixes.json"),
            &serde_json::to_vec_pretty(&staged.prefixes).unwrap(),
        )?;
        *prefixes = staged.prefixes;
    }
    match std::fs::remove_file(&staged_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    sync_dir(root)?;
    Ok(())
}

/// A dry run's preview with `early`, the memory check that refused its sources before
/// they were encoded, which the write itself meets before its commit checks the storage,
/// so that the preview reports that refusal and its sizes, with or without a net change.
fn with_early_refusal<T>(r: Result<T>, early: Option<crate::preview::StorageCheck>) -> Result<T> {
    match (r, early) {
        (Err(Error::DryRun(mut p)), Some(s)) => {
            p.storage = s;
            Err(Error::DryRun(p))
        }
        (r, _) => r,
    }
}

/// A rough quad count of RDF sources from their size (~80 bytes per quad in text
/// formats; compressed sizes scaled by [`Codec::expansion`](crate::codec::Codec::expansion)).
fn estimated_quads(sources: &[Source]) -> u64 {
    let mut bytes = 0u64;
    for s in sources {
        let b = match &s.data {
            crate::io::SourceData::Bytes(b) => b.len() as u64,
            crate::io::SourceData::File(p) => std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
            // a stream's length is unknown until it is read
            crate::io::SourceData::Reader(_) => continue,
        }
        .saturating_mul(s.codec().map_or(1, |c| c.expansion()));
        bytes = bytes.saturating_add(b);
    }
    bytes / load_plan::BYTES_PER_QUAD
}

/// Give each stream among `sources` its decompressing reader (see
/// [`ReaderSource::decode`](crate::io::ReaderSource)), beneath which every read of the raw
/// stream, the decoder's own included, checks `o`. The magic bytes that tell the codec are
/// read ahead under the same checks, so a slow stream or a gzip header that never ends
/// stops at the write's deadline before any quad reaches the parser's callback.
fn control_streams(sources: &[Source], o: &crate::guard::WriteOptions) -> Result<()> {
    for s in sources {
        if let crate::io::SourceData::Reader(r) = &s.data {
            probed(s, o, || {
                if r.decoded() {
                    return crate::io::decode_reader_source(s, r, crate::codec::Codec::None, o);
                }
                r.read_ahead(crate::codec::Codec::MAGIC_LEN, &|| o.check())?;
                crate::io::decode_reader_source(s, r, s.codec()?, o)
            })?;
        }
    }
    Ok(())
}

/// Run `probe`, which reads `s` before it is parsed. Its failure is that of the source in
/// the progress of the load that `o` runs in, as a parse error would be.
fn probed<T>(
    s: &Source,
    o: &crate::guard::WriteOptions,
    probe: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let result = probe();
    if let (Err(e), Some(t)) = (&result, o.load_tracker()) {
        t.failed(s, e);
    }
    result
}

/// Whether the streams among `sources`, whose length is unknown, hold more than `limit`
/// decompressed bytes. Each stream is given its decompressing reader by
/// [`control_streams`] and read ahead until it ends or passes its share of `limit`, and
/// the bytes read ahead are parsed later. `o` is checked before each read, so a slow
/// stream stops at the write's deadline.
fn streams_exceed(sources: &[Source], limit: u64, o: &crate::guard::WriteOptions) -> Result<bool> {
    control_streams(sources, o)?;
    let mut bytes = 0u64;
    for s in sources {
        let crate::io::SourceData::Reader(r) = &s.data else {
            continue;
        };
        let want = limit.saturating_add(1).saturating_sub(bytes);
        let want = usize::try_from(want).unwrap_or(usize::MAX);
        let held = probed(s, o, || r.read_ahead(want, &|| o.check()))?;
        bytes += held as u64;
        if bytes > limit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A prefix binding as [`Store::set_prefix`] accepts it: a valid name and an absolute
/// IRI, within their length limits.
pub fn check_prefix(prefix: &str, iri: &str) -> Result<()> {
    if prefix.len() > MAX_PREFIX_NAME_BYTES || !valid_prefix_name(prefix) {
        return Err(Error::invalid(format!("invalid prefix name {prefix:?}")));
    }
    if iri.len() > MAX_PREFIX_IRI_BYTES {
        return Err(Error::invalid(format!(
            "prefix IRI longer than {MAX_PREFIX_IRI_BYTES} bytes"
        )));
    }
    oxrdf::NamedNode::new(iri).map_err(|e| Error::invalid(format!("invalid IRI {iri:?}: {e}")))?;
    Ok(())
}

/// A Turtle prefix name (`PN_PREFIX`, ASCII subset), or the empty prefix.
pub fn valid_prefix_name(p: &str) -> bool {
    let b = p.as_bytes();
    p.is_empty()
        || (b[0].is_ascii_alphabetic()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
            && !p.ends_with('.'))
}

/// Write the quads of `snap` as N-Quads.
#[doc(hidden)]
pub fn dump_snapshot(snap: &Snapshot, w: impl Write) -> Result<u64> {
    dump_snapshot_with(snap, w, &crate::task::Control::none())
}

/// [`dump_snapshot`], reporting the quads written to `ctl`, which can also stop it.
#[doc(hidden)]
pub fn dump_snapshot_with(
    snap: &Snapshot,
    w: impl Write,
    ctl: &crate::task::Control,
) -> Result<u64> {
    crate::dump::dump_snapshot_format(
        snap,
        w,
        crate::dump::DumpOptions::new(crate::dump::DumpFormat::NQuads),
        ctl,
    )
}

/// Estimated memory of one quad of a delta (seven ordered sets of 32-byte keys).
const DELTA_QUAD_BYTES: u64 = 7 * 64;
/// Estimated memory of one reifier index key in a delta.
const DELTA_REIFIER_KEY_BYTES: u64 = 64;

/// Number of distinct `reifiers_ins` keys a parsed quad will insert (0, 1, or 2).
fn parsed_quad_reifier_keys(q: &oxrdf::Quad) -> usize {
    if q.predicate.as_str() != crate::reifiers::RDF_REIFIES {
        return 0;
    }
    let oxrdf::Term::Triple(t) = &q.object else {
        return 0;
    };
    let s = match &t.subject {
        oxrdf::NamedOrBlankNode::NamedNode(n) => Some(n.as_str()),
        _ => None,
    };
    let o = match &t.object {
        oxrdf::Term::NamedNode(n) => Some(n.as_str()),
        _ => None,
    };
    match (s, o) {
        (Some(s), Some(o)) if s == o => 1,
        (Some(_), Some(_)) => 2,
        (Some(_), None) | (None, Some(_)) => 1,
        (None, None) => 0,
    }
}

/// Estimated memory of a (replayed) delta.
fn delta_bytes(d: &Delta) -> u64 {
    ((d.inserts() + d.deletes()) as u64)
        .saturating_mul(DELTA_QUAD_BYTES)
        .saturating_add((d.reifiers_ins.len() as u64).saturating_mul(DELTA_REIFIER_KEY_BYTES))
}

/// The reconstruction of a past state that one reader leads: its flight, which other
/// readers of the state wait on, and its hold on the generation whose log it replays,
/// which keeps collection from removing the generation's files during the replay. A
/// reader that stops without publishing (an error, a cancellation, a panic) fails the
/// flight when this drops, so that its waiters try again under their own limits, and
/// releases the hold. Nothing is poisoned.
struct LeadFlight {
    flights: Arc<Mutex<crate::history::Flights>>,
    key: (u32, u64),
    flight: Arc<crate::history::Flight>,
    settled: bool,
    /// The leader must not wait for the flight table during cleanup.
    no_wait: bool,
}

impl LeadFlight {
    /// Register a reconstruction of commit `seq` in generation `owner`, with `h` the
    /// locked history state, so that no collection can run between the lookup that
    /// found no flight and the registration. The flight table's lock is taken under
    /// `limit`, so a `no_wait` reader that finds it held fails rather than parks.
    fn register(
        h: &crate::history::HistoryState,
        owner: u32,
        seq: u64,
        limit: &crate::history::ReadLimit<'_>,
    ) -> Result<Self> {
        let flight = Arc::new(crate::history::Flight::default());
        {
            let mut f = limit.lock(&*h.flights)?;
            f.inflight.insert((owner, seq), flight.clone());
            *f.reading.entry(owner).or_insert(0) += 1;
        }
        Ok(LeadFlight {
            flights: h.flights.clone(),
            key: (owner, seq),
            flight,
            settled: false,
            no_wait: limit.options.no_wait_on_settle(),
        })
    }

    /// Settle the flight with `outcome`, which wakes its waiters, and release the
    /// generation. This never waits for the history lock. A `no_wait` leader only tries
    /// the flight table's lock: when another thread holds it, the settled flight stays in
    /// the table, and the next reader of the commit or the next collection retires it
    /// and releases the generation (see [`crate::history::Flights::prune_settled`]).
    /// Such a flight holds its state only weakly, so the table never keeps an uncached
    /// state alive, and memory the shared history budget does not see, after its leader
    /// and readers let it go.
    fn settle(&mut self, outcome: crate::history::FlightOutcome) {
        if self.settled {
            return;
        }
        self.settled = true;
        let table = if self.no_wait {
            self.flights.try_lock()
        } else {
            Some(self.flights.lock())
        };
        let retained = match table {
            Some(mut f) => {
                f.retire(self.key, &self.flight);
                false
            }
            None => true,
        };
        self.flight.settle(outcome, retained, self.no_wait);
    }
}

impl Drop for LeadFlight {
    fn drop(&mut self) {
        self.settle(crate::history::FlightOutcome::Failed);
    }
}

/// The control of one historical read, which narrows to the history cache once the
/// read holds it and grows by the metadata it keeps beside replay.
trait HistoryRead: crate::budgeted::Control + Copy {
    /// The control once the history cache of `capacity` bytes is known.
    fn narrowed(self, capacity: u64) -> Self;

    /// The control with `bytes` more held, checked first.
    fn holding(self, bytes: u64) -> Result<Self>;
}

/// A read with a memory cap narrows the cap to the cache, which a state must fit.
impl HistoryRead for crate::history::ReadLimit<'_> {
    fn narrowed(self, capacity: u64) -> Self {
        crate::history::ReadLimit {
            memory: self.memory.map(|n| n.min(capacity)),
            ..self
        }
    }

    fn holding(self, bytes: u64) -> Result<Self> {
        crate::history::ReadLimit::holding(self, bytes)
    }
}

/// The stride control of a historical read that has no memory cap of its own. It checks
/// the cancellation and deadline of its limit at the reader's stride, and refuses a state
/// that grows past the capacity of the history cache, which a capped read cannot reach,
/// since its cap is narrowed to that capacity.
#[derive(Clone, Copy)]
struct HistoryCeiling<'a> {
    limit: crate::history::ReadLimit<'a>,
    ceiling: u64,
}

impl HistoryRead for HistoryCeiling<'_> {
    fn narrowed(self, capacity: u64) -> Self {
        HistoryCeiling {
            ceiling: capacity,
            ..self
        }
    }

    /// A read without a cap charges nothing for what it holds.
    fn holding(self, _bytes: u64) -> Result<Self> {
        Ok(self)
    }
}

impl crate::budgeted::Control for HistoryCeiling<'_> {
    const CHECKS: bool = true;
    const ACCOUNTS: bool = false;

    fn check(&self, bytes: u64) -> Result<()> {
        self.limit.check(bytes)
    }

    fn remaining(&self) -> u64 {
        self.limit.remaining()
    }

    fn read_limit(&self) -> crate::history::ReadLimit<'_> {
        self.limit
    }

    fn no_wait(&self) -> bool {
        self.limit.options.no_wait()
    }

    fn lock<'m, T>(
        &self,
        mutex: &'m parking_lot::Mutex<T>,
    ) -> Result<parking_lot::MutexGuard<'m, T>> {
        if let Some(guard) = mutex.try_lock() {
            return Ok(guard);
        }
        self.limit.lock(mutex)
    }

    fn read_lock<'m, T>(
        &self,
        lock: &'m parking_lot::RwLock<T>,
    ) -> Result<parking_lot::RwLockReadGuard<'m, T>> {
        self.limit.read_lock(lock)
    }

    fn check_delta(&self, delta: &Delta) -> Result<()> {
        let bytes = delta_bytes(delta);
        self.limit.check(bytes)?;
        if bytes > self.ceiling {
            return Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: self.ceiling,
                requested: bytes,
            }));
        }
        Ok(())
    }
}

/// Retire the generations history no longer needs (`current` is the current generation
/// and `head` the latest commit); call with the writer lock held. They are renamed to
/// `*.deleting`, and the caller deletes the returned directories.
fn collect_generations(
    root: &Path,
    now_ms: i64,
    cat: &Catalog,
    h: &mut crate::history::HistoryState,
    current: u32,
    head: u64,
    max_gens: usize,
) -> Vec<PathBuf> {
    let needed = {
        let ts = |s: u64| cat.get(s).map(|c| c.timestamp_ms);
        h.needed(current, head, now_ms, &ts, max_gens)
    };
    // A generation that a reconstruction reads outside the history lock stays until the
    // read ends, and the next collection point removes it. A reconstruction registers
    // under the history lock, which the caller holds, so the set cannot grow meanwhile.
    let reading: BTreeSet<u32> = {
        let mut f = h.flights.lock();
        f.prune_settled();
        f.reading.keys().copied().collect()
    };
    let doomed: Vec<(u32, PathBuf)> = h
        .gens
        .iter()
        .filter(|(no, _)| **no != current && !needed.contains_key(no) && !reading.contains(no))
        .map(|(no, g)| (*no, g.dir.clone()))
        .collect();
    let mut retired = Vec::new();
    for (no, dir) in doomed {
        h.open.retain(|(n, _)| *n != no);
        h.forget_states(no);
        match crate::history::retire_generation(root, &dir) {
            Ok(d) => {
                h.gens.remove(&no);
                retired.extend(d);
            }
            Err(e) => {
                tracing::warn!(target: "sparkles::store", "could not remove {}: {e}", dir.display())
            }
        }
    }
    // Retire generations superseded by same-head replication replacement once no linked
    // branch or active lease still depends on their files on disk.
    let doomed_superseded: Vec<(u32, PathBuf)> = h
        .superseded_gens
        .iter()
        .filter(|(no, _)| {
            **no != current && h.lease_holds(**no).next().is_none() && !reading.contains(no)
        })
        .map(|(no, dir)| (*no, dir.clone()))
        .collect();
    for (no, dir) in doomed_superseded {
        h.open.retain(|(n, _)| *n != no);
        h.forget_states(no);
        match crate::history::retire_generation(root, &dir) {
            Ok(d) => {
                h.superseded_gens.remove(&no);
                retired.extend(d);
            }
            Err(e) => {
                tracing::warn!(
                    target: "sparkles::store",
                    "could not remove superseded generation {}: {e}",
                    dir.display()
                )
            }
        }
    }
    retired
}

/// A persistent store's history collection, held weakly (by backup lease guards): it
/// does nothing once the store is closed.
pub(crate) struct Collector {
    root: PathBuf,
    max_gens: usize,
    current: std::sync::Weak<ArcSwap<Snapshot>>,
    writer: std::sync::Weak<Mutex<WriterState>>,
    catalog: std::sync::Weak<Mutex<Catalog>>,
    clock: std::sync::Weak<Mutex<Option<Clock>>>,
    history: std::sync::Weak<Mutex<crate::history::HistoryState>>,
    cleanup: WriterCleanupContext,
}

impl Collector {
    /// Remove lease `id`, then collect if the writer is free right now.
    pub(crate) fn release(&self, lease: u64) {
        let Some(history) = self.history.upgrade() else {
            return;
        };
        history.lock().leases.remove(&lease);
        self.try_collect();
    }

    /// Collect unneeded generations if the store is open and its writer free (the next
    /// collection point does it otherwise).
    pub(crate) fn try_collect(&self) {
        let (Some(writer), Some(current), Some(catalog), Some(clock), Some(history)) = (
            self.writer.upgrade(),
            self.current.upgrade(),
            self.catalog.upgrade(),
            self.clock.upgrade(),
            self.history.upgrade(),
        ) else {
            return;
        };
        // the store's drop marks the writer closed under this lock, so the directory is
        // still this store's (and locked) while the collection runs
        let Some(w) = writer.try_lock() else {
            return;
        };
        let mut w = self.cleanup.wrap(&writer, w);
        // A completed idle group needs no later write to resume collection.
        if w.staged.is_some() && current.load().commit == w.head.seq {
            w.staged = None;
        }
        if w.closed || w.staged.is_some() {
            return;
        }
        let now = match &*clock.lock() {
            Some(c) => c(),
            None => commit::now_ms(),
        };
        let cur = commit::generation_number(&current.load().generation.name);
        // lock order: writer, history, catalog
        let mut h = history.lock();
        let retired = collect_generations(
            &self.root,
            now,
            &catalog.lock(),
            &mut h,
            cur,
            w.head.seq,
            self.max_gens,
        );
        for dir in retired {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.failpoint("store-drop");
        let mut close_panic = None;
        #[cfg(feature = "text")]
        self.stop_text_recovery();
        // Checkpoint/join derived writers while the dataset OS lock is still held.
        self.text.store(None);
        // a lease guard outliving the store must not collect in a directory that another
        // process (or a restore's swap) may own next
        {
            let mut w = self.guarded_writer();
            let deleted = self.branching.deleted.load(Ordering::Acquire);
            let group_failed = self.group.as_ref().is_some_and(|g| g.failed());
            if deleted || group_failed {
                w.poisoned = true;
            }
            // a guard keeps what it knows of the head for the next open; a cleanly
            // force-deleted branch still notifies its guard on drop while skipping
            // disk trimming below because its directory is already removed
            if (!w.poisoned || (deleted && !group_failed))
                && !std::thread::panicking()
                && self.root.is_some()
                && let Some(g) = self.guard()
            {
                let snap = self.snapshot();
                if snap.commit == w.head.seq && !snap.historical {
                    // A user callback must not skip revocation of independently
                    // retained writers or their buffered output. Keep its original
                    // unwind until those shutdown boundaries have finished.
                    close_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        g.close(&w.head, &snap);
                    }))
                    .err();
                }
            }
            w.closed = true;
            // Backup leases may retain WriterState after the store closes.
            // Shut down the owned worker now, rather than with that last lease.
            if let Some(g) = &self.group {
                *g.vocab.lock() = Default::default();
            }
            if !w.poisoned {
                self.quota
                    .set_generation_padding(self.dataset_id(), 0, None);
                w.trim_wal();
                let snapshot = self.snapshot();
                snapshot.generation.dvocab.trim();
                let wal_padding = {
                    let tail = w.tail.lock();
                    tail.alloc.saturating_sub(tail.end)
                };
                self.quota.set_generation_padding(
                    self.dataset_id(),
                    wal_padding + snapshot.generation.dvocab.preallocated(),
                    None,
                );
            }
            // A retained lease only needs the closed flag. Open descendants
            // prevent renaming the database directory on Windows.
            #[cfg(windows)]
            {
                w.wal = None;
                w.control_log = None;
                w.staged = None;
            }
            let mut a = self.annotations.lock();
            a.trim();
            let (_, now) = a.take_prealloc();
            self.quota.account_annotations(self.dataset_id(), now, None);
        }
        if let Some(log) = &self.changelog
            && let Err(e) = log.flush(true).and_then(|()| log.trim())
        {
            tracing::warn!(target: "sparkles::store", error = %e, "could not write the change log on close");
        }
        self.embed.close();
        if let Some(payload) = close_panic {
            std::panic::resume_unwind(payload);
        }
    }
}

/// The history state of a store being opened: pins and retention from
/// `history.json`, and the table of this dataset's generation directories. Finishes
/// interrupted collections, and removes or sets aside the generations newer than the
/// current one (see `history::settle_newer_generations`).
fn open_history(
    root: &Path,
    dataset_id: uuid::Uuid,
    current: u32,
    min_history_gen: u32,
    head: u64,
    modern: bool,
    catalog: &Catalog,
) -> Result<crate::history::HistoryState> {
    use crate::history;
    #[cfg(any(windows, test))]
    crate::fsutil::windows::finish_retirements(root, dataset_id, current)?;
    history::remove_deleting(root)?;
    history::settle_newer_generations(root, dataset_id, current, head, modern);
    history::remove_temp_files(root);
    let cfg = history::read_file(root, dataset_id)?;
    let mut h = history::HistoryState::new(cfg.pins, cfg.retention);
    h.schedules = cfg.schedules;
    h.catalog = cfg.catalog;
    for (no, name, base) in history::scan_generations(root, dataset_id)? {
        let dir = root.join(&name);
        // one that could be neither removed nor set aside above stays where it is
        if no > current {
            continue;
        }
        // Exclude any generation superseded by a same-head replacement from main history
        // reads, diffs, and cascade reconstruction. Defer physical retirement to
        // `collect_history` (after `BranchSet::load` / `install_branch_holds`) so linked
        // branches referencing `dir` in `link.json` keep their backing files intact.
        if no < min_history_gen && no != current {
            h.superseded_gens.insert(no, dir);
            continue;
        }
        let end = if no == current {
            head
        } else {
            // an unreadable log fails the open: a guess at its end could make the
            // collection below remove a generation that a pin or the retention needs
            match catalog.last_in_generation(no) {
                Some(e) => e.max(base.seq),
                None => wal_end(&dir, &base)?,
            }
        };
        let bytes = if no == current { 0 } else { dir_size(&dir) };
        h.gens.insert(
            no,
            history::GenEntry {
                shared: Default::default(),
                name,
                dir,
                base,
                end,
                bytes,
            },
        );
    }
    Ok(h)
}

/// Where commit `seq` ends in generation `g`'s log (`entry` describes it). The sparse
/// index gives a nearby position, built by reading the log once if the generation has
/// none yet, and the log is read forward from there to the commit.
pub(crate) fn wal_point(
    g: &Generation,
    entry: &crate::history::GenEntry,
    seq: u64,
) -> Result<wal::WalPoint> {
    wal_point_with(g, entry, seq, &crate::budgeted::Unlimited)
}

/// [`wal_point`] under `limit`. An accounting control uses the sparse index only if the
/// generation already has one, and otherwise reads from the base, since building an
/// index of unbounded size is not part of a bounded read.
pub(crate) fn wal_point_with<C: crate::budgeted::Control>(
    g: &Generation,
    entry: &crate::history::GenEntry,
    seq: u64,
    limit: &C,
) -> Result<wal::WalPoint> {
    let path = entry.dir.join("wal.log");
    let floor = if C::ACCOUNTS {
        let floor = limit
            .lock(&g.wal_index)?
            .as_ref()
            .map(|index| index.floor(seq))
            .unwrap_or(wal::WalPoint {
                seq: entry.base.seq,
                offset: 0,
            });
        limit.check(0)?;
        floor
    } else {
        let mut ix = g.wal_index.lock();
        if ix.is_none() {
            *ix = Some(wal::WalIndex::scan(&path, entry.base.seq)?);
        }
        ix.as_ref().map(|ix| ix.floor(seq)).expect("built above")
    };
    if floor.seq == seq {
        return Ok(floor);
    }
    wal::WalCursor::open_with(&path, floor, limit, 0)?.seek_to_with(seq, limit)
}

/// Make a commit durable: its WAL records, already written to `wal`, and the delta terms
/// it added, if any. The two files are synced at the same time, on two threads, so a
/// commit that adds terms waits for one `fdatasync` rather than two in a row (on ext4
/// both wait for the same journal commit). A crash can then leave the commit record
/// durable without the terms it names: replay treats a last commit naming delta ids
/// that `delta.vocab` lacks as a torn tail, like one whose checksum fails. The commit is
/// acknowledged only after both syncs succeed, so no acknowledged commit is dropped.
///
/// `upto` bounds the terms to the vocabulary's first `upto` entries (`u64::MAX`: all), so
/// that a group commit fence writes only its prefix's terms (see [`DeltaVocab::sync_on`]).
fn sync_commit_reused(
    wal: &File,
    dvocab: &DeltaVocab,
    worker: &mut crate::vocab::LazySync,
    upto: u64,
) -> Result<()> {
    if !dvocab.needs_sync_to(upto) {
        return Ok(wal.sync_data()?);
    }
    let pending = dvocab.sync_on(worker, false, upto);
    let synced = wal.sync_data();
    let vocab = match pending {
        Some(pending) => pending.wait(),
        None => dvocab.sync_to(upto),
    };
    // Always await both, including when WAL sync fails, before releasing ownership.
    synced?;
    vocab
}

/// Write a commit's WAL records `data` at the log's logical end `at` through the
/// write-through handle (see [`wal::DirectLog`]), and write the delta terms it added, if
/// any, at the same time on the vocabulary worker, as one chunk through the vocabulary's
/// own write-through handle when it fits (see [`crate::vocab::delta`]). Both are then
/// `O_DSYNC` writes into allocated space, which a device with FUA persists without a
/// cache flush. `Ok(true)` once both are durable; `Ok(false)` when the file system
/// refused direct I/O for the log, after which the caller writes and syncs the records
/// the buffered way. The commit is acknowledged only after both succeed. A crash in
/// between can leave either file ahead of the other, which replay handles as it does
/// for [`sync_commit_reused`].
/// `upto` bounds the terms as for [`sync_commit_reused`].
fn commit_direct(
    direct: &mut wal::DirectLog,
    at: u64,
    data: &[std::io::IoSlice<'_>],
    dvocab: &DeltaVocab,
    worker: &mut crate::vocab::LazySync,
    upto: u64,
) -> Result<bool> {
    if !dvocab.needs_sync_to(upto) {
        return Ok(direct.write_frames(at, data)?);
    }
    let pending = dvocab.sync_on(worker, true, upto);
    let written = direct.write_frames(at, data);
    let vocab = match pending {
        Some(pending) => pending.wait(),
        None => dvocab.sync_direct_to(upto),
    };
    // Always await both, including when the WAL write fails, before releasing ownership.
    let written = written?;
    vocab?;
    Ok(written)
}

/// The highest delta-vocabulary id among `quads`, plus one (0 when they name none).
fn delta_ids_end<'a>(quads: impl IntoIterator<Item = &'a [Id; 4]>) -> u64 {
    quads
        .into_iter()
        .flatten()
        .filter(|id| id.tag() == crate::id::Tag::Delta)
        .map(|id| id.payload() + 1)
        .max()
        .unwrap_or(0)
}

/// The last commit in a generation's WAL, from its commit records alone: the base commit
/// for a missing log or one without commits. Damage that a later record proves durable is
/// told from a torn tail by the rule of [`replay_wal`] (see [`wal_torn_from`]). A log that
/// cannot be read, whose version this build does not read, or that is damaged before its
/// tail is an error, and so is a commit whose number does not follow the one before it.
/// Such a log may hold commits past the end it seems to have, and callers decide from the
/// end which generations nothing needs, so it must not pass for a shorter or empty one.
pub(crate) fn wal_end(dir: &Path, base: &CommitInfo) -> Result<u64> {
    let path = dir.join("wal.log");
    let buf = match std::fs::read(&path) {
        Ok(buf) => buf,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(base.seq),
        Err(e) => {
            return Err(std::io::Error::new(e.kind(), format!("{}: {e}", path.display())).into());
        }
    };
    let recs = buf.as_chunks::<WAL_REC>().0;
    let version = wal::committed_version_of(&buf, &path)?;
    let (mut end, mut txn_start) = (base.seq, 0usize);
    // the number of the commit after `end`, which none can have past the last one
    let next = |end: u64, i: usize| {
        end.checked_add(1).ok_or_else(|| {
            Error::Corrupt(format!(
                "{}: the record at byte {} follows the last possible commit {end}",
                path.display(),
                i * WAL_REC
            ))
        })
    };
    for (i, rec) in recs.iter().enumerate() {
        match rec[0] {
            WAL_INSERT | WAL_DELETE | WAL_CONFIGURATION | WAL_CONTROL => continue,
            WAL_HEADER if i == 0 => {
                txn_start = 1;
                continue;
            }
            WAL_COMMIT => {
                let data = &buf[txn_start * WAL_REC..i * WAL_REC];
                if let Some(Ok((seq, _, _, flags))) = commit::open_wal_commit(rec, data) {
                    // a sealed malformed binding is corruption, as it is to the replay
                    wal::configuration_records(data, version, flags)?;
                    let expected = next(end, i)?;
                    if seq != expected {
                        return Err(Error::Corrupt(format!(
                            "{}: commit {seq} at byte {} where commit {expected} is expected",
                            path.display(),
                            i * WAL_REC
                        )));
                    }
                    end = seq;
                    txn_start = i + 1;
                    continue;
                }
            }
            _ => {}
        }
        if wal_torn_from(&buf, i, next(end, i)?) {
            break;
        }
        return Err(Error::Corrupt(format!(
            "{}: damaged record at byte {}, before the last commit",
            path.display(),
            i * WAL_REC
        )));
    }
    Ok(end)
}

/// Bytes examined during one startup replay. The extent includes preallocated
/// space. A zero or torn tail can end the scan before the physical end of the file.
#[derive(Default)]
pub struct ReplayProgress {
    extent: std::sync::OnceLock<u64>,
    scanned: AtomicU64,
    #[cfg(feature = "failpoints")]
    hook: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl std::fmt::Debug for ReplayProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplayProgress")
            .field("bytes", &self.bytes())
            .finish_non_exhaustive()
    }
}

impl ReplayProgress {
    /// The scanned and total byte counts once replay has begun.
    pub fn bytes(&self) -> Option<(u64, u64)> {
        self.extent
            .get()
            .map(|&total| (self.scanned.load(Ordering::Relaxed), total))
    }

    #[cfg(feature = "failpoints")]
    #[doc(hidden)]
    pub fn on_progress(&self, hook: impl Fn() + Send + Sync + 'static) {
        assert!(self.hook.set(Box::new(hook)).is_ok());
    }
}

/// The state a WAL replay starts from.
pub(crate) struct ReplayFrom<'a> {
    progress: Option<&'a ReplayProgress>,
    pub generation: &'a Arc<Generation>,
    pub cache: &'a Arc<BlockCache>,
    pub results: &'a Arc<crate::sparql::cache::ResultCache>,
    /// the commit the generation's base index holds
    pub base: CommitInfo,
    pub gen_no: u32,
    pub next_bnode: u64,
    /// collect the quads each commit changed
    pub keep_touched: bool,
    /// for error messages
    pub path: &'a Path,
    /// the delta the generation's base holds (empty except for a linked generation)
    pub start: Delta,
    /// the commits that have a record in `annotations.bin`, when the file can be read
    pub annotated: Option<&'a std::collections::BTreeSet<u64>>,
}

/// What a WAL replay yields.
pub(crate) struct Replay {
    pub delta: Delta,
    /// complete transactions replayed
    pub version: u64,
    /// the commits replayed
    pub commits: Vec<CommitInfo>,
    pub next_bnode: u64,
    /// bytes of complete transactions (anything after is a torn tail)
    pub good: usize,
    pub touched: Vec<(u64, Vec<[Id; 4]>)>,
    /// where the replayed commits end in the log
    pub index: wal::WalIndex,
    /// the control frames of the replayed commits, in log order (spec C26 §7.2)
    pub control: Vec<crate::control::WalFrame>,
}

/// Whether an already-decoded `commits.bin` for `dataset_id` and the current generation
/// (`gen_no`, `base`) already recorded a durable published commit at `head_seq + 1`.
///
/// Trust rules:
/// - Verify `commits.bin` belongs to `dataset_id` (same dataset/lineage identity as
///   `dataset.json` and `gen-NNNN/commit.json`).
/// - Require catalog continuity through `base.seq` (if history before `base.seq` is missing,
///   `Catalog::open` sets the file aside rather than trusting its records).
/// - Trust only a non-bulk commit record for `seq == head_seq + 1` (`seq > base.seq`) whose
///   generation lies in `base.generation..=gen_no` (written in `gen_no` or carried over into
///   `gen_no`'s catch-up WAL during compaction, never from a future generation).
fn catalog_published_beyond_wal(
    catalog_path: &Path,
    existing: Option<&(uuid::Uuid, Vec<CommitInfo>)>,
    dataset_id: uuid::Uuid,
    base: CommitInfo,
    gen_no: u32,
    head_seq: u64,
) -> Result<Option<CommitInfo>> {
    let Some((cat_id, recs)) = existing else {
        return Ok(None);
    };
    if *cat_id != dataset_id {
        return Err(Error::Corrupt(format!(
            "{}: belongs to dataset {cat_id}, not {dataset_id}",
            catalog_path.display()
        )));
    }
    let (Some(first), Some(last)) = (recs.first(), recs.last()) else {
        return Ok(None);
    };
    if first.seq > base.seq || last.seq < base.seq {
        return Ok(None);
    }
    let Some(next_seq) = head_seq.checked_add(1) else {
        return Ok(None);
    };
    if next_seq <= base.seq {
        return Ok(None);
    }
    Ok(recs
        .iter()
        .find(|c| {
            c.seq == next_seq
                && !c.bulk
                && c.generation >= base.generation
                && c.generation <= gen_no
        })
        .copied())
}

/// Whether damage found at record `at` of a WAL, in the transaction that would be commit
/// `seq`, is a torn tail rather than corruption.
///
/// A crash can only damage commits that were not yet durable. A commit is durable once
/// a sync that started after it was written succeeds, and that sync covers every commit
/// before it too. So the damaged commit and everything after it were never
/// acknowledged, unless some later record proves the damaged commit was durable. Each
/// checksummed commit record after the damage says how many commits just before it may
/// not have been durable when it was written (see [`commit::seal_wal_commit_unfenced`]).
/// Ordinary commits are synced one at a time, so the next commit record always proves
/// its predecessors durable, and damage before the last commit stays corruption. Group
/// commit writes up to a bounded number of commits before their shared sync, and their
/// records admit it, so damage anywhere in that unsynced suffix is a torn tail.
///
/// Every log this build reads starts with a header record, and every commit record after
/// it carries metadata, so a commit record without metadata is damage and proves
/// nothing.
pub(crate) fn wal_torn_from(buf: &[u8], at: usize, seq: u64) -> bool {
    let recs = buf.as_chunks::<WAL_REC>().0;
    if wal::probe::commit_at_proves_durable(recs, at, seq) {
        return false;
    }
    for (i, rec) in recs.iter().enumerate().skip(at + 1) {
        if rec[0] != WAL_COMMIT {
            continue;
        }
        // The damage may have taken the previous commit record with it, so the
        // transaction starts after the run of data records before this one.
        let start = recs[at + 1..i]
            .iter()
            .rposition(|r| {
                !matches!(
                    r[0],
                    WAL_INSERT | WAL_DELETE | WAL_CONFIGURATION | WAL_CONTROL
                )
            })
            .map_or(at + 1, |p| at + 2 + p);
        match commit::open_wal_commit(rec, &buf[start * WAL_REC..i * WAL_REC]) {
            // the damaged commit's own record, after damage among its data, fails
            Some(Err(())) => {}
            Some(Ok((s, ..))) => {
                let durable = s.checked_sub(1 + commit::wal_commit_unfenced(rec));
                if durable.is_some_and(|d| d >= seq) {
                    return false;
                }
            }
            None => {}
        }
    }
    true
}

/// Replay the records of a generation's WAL onto its base index, when the store
/// opens. Damage to a commit that may not have been durable ends the replay as a torn
/// tail, and damage to one that a later record proves durable is [`Error::Corrupt`]
/// (see [`wal_torn_from`]). `check` runs every 64 Ki records with the delta so far. The
/// same inputs always give the same commit numbers, and [`wal::WalCursor`] numbers the
/// commits of past-state reads and diffs the same way.
pub(crate) fn replay_wal(
    from: &ReplayFrom<'_>,
    source: impl std::io::Read + std::io::Seek,
    extent: u64,
    check: &mut dyn FnMut(u64, &Delta) -> Result<()>,
    configuration: &mut dyn FnMut(wal::probe::WalCommitObservation) -> Result<()>,
) -> Result<Replay> {
    if let Some(p) = from.progress {
        let _ = p.extent.set(extent);
    }
    // Use the existing bounded replay poll, including for authenticated imports
    // and zero-filled files. No extra reads or per-record synchronization.
    let mut check = |records: u64, delta: &Delta| {
        if let Some(p) = from.progress {
            p.scanned.store(records * WAL_REC as u64, Ordering::Relaxed);
            #[cfg(feature = "failpoints")]
            if let Some(hook) = p.hook.get() {
                hook();
            }
        }
        check(records, delta)
    };
    let cache = from.cache;
    let mut reader = std::io::BufReader::with_capacity(64 << 10, source);
    let mut wal_version = 0;
    let mut crc = flate2::Crc::new();
    let mut binding = wal::ConfigurationRecords::default();
    let options = crate::history::HistoryOptions::default();
    let budget = cold::ColdBudget::new(crate::history::ReadLimit {
        options: &options,
        held: 0,
        memory: None,
    })?;
    let dvocab_len = from.generation.dvocab.len();
    let mut out = Replay {
        delta: from.start.clone(),
        version: 0,
        commits: Vec::new(),
        next_bnode: from.next_bnode,
        good: 0,
        touched: Vec::new(),
        index: wal::WalIndex::new(from.base.seq),
        control: Vec::new(),
    };
    let mut pending: Vec<(u8, [Id; 4])> = Vec::new();
    // the payloads of the transaction's control records
    let mut control: Vec<u8> = Vec::new();
    let mut txn_start = 0usize;
    // whether each quad a transaction changes was present when it began (for the
    // commit's net counts), from its first change in the transaction
    let mut start: rustc_hash::FxHashMap<Key, bool> = Default::default();
    // a probe of the generation alone, for the counts: it belongs to no dataset, is no
    // committed state and reads every term of the delta vocabulary
    let probe = SnapshotBuilder::of_generation(
        Shared {
            dataset_id: uuid::Uuid::nil(),
            branch_id: uuid::Uuid::nil(),
            cache,
            results: from.results,
            union_default_graph: false,
            aggregate_errors: Default::default(),
            geo_op_vertices: StoreOptions::default().geo_op_vertices,
            change_log: None,
            managed: None,
            history_origin: None,
        },
        from.generation.clone(),
        0,
    )
    .cacheable(false)
    .dvocab_len(u64::MAX)
    .build();
    // the quads of the base, then of each replayed commit
    let mut quads = (from.generation.meta.quads + from.start.inserts() as u64)
        .saturating_sub(from.start.deletes() as u64);
    // the commit the transaction being read would be
    let next_seq = |out: &Replay| out.commits.last().map_or(from.base.seq, |c| c.seq) + 1;
    for i in 0..(extent / WAL_REC as u64) as usize {
        let mut raw = [0; WAL_REC];
        reader.read_exact(&mut raw)?;
        let rec = &raw;
        if i == 0 {
            if wal::is_zero_record(rec) {
                // A newly allocated file may contain only zeros. A zero
                // header followed by real data must still be refused.
                let mut rest = [0; 8192];
                let mut pos = WAL_REC as u64;
                while pos < extent {
                    let n = (extent - pos).min(rest.len() as u64) as usize;
                    reader.read_exact(&mut rest[..n])?;
                    if rest[..n].iter().any(|&b| b != 0) {
                        return Err(wal::zero_header_damage(from.path, extent));
                    }
                    const STRIDE: u64 = 65_536 * WAL_REC as u64;
                    let next = pos + n as u64;
                    if next / STRIDE != pos / STRIDE {
                        check(next / WAL_REC as u64, &out.delta)?;
                    }
                    pos = next;
                }
                return Ok(out);
            }
            wal_version = wal::version_at_start(rec, extent, from.path)?;
        }
        if wal::probe::is_data_record(rec[0]) {
            binding.data(rec);
            crc.update(rec);
        }
        let mut torn = |seq| {
            wal::probe::durable_after(&mut reader, extent, i, seq, &budget).map(|durable| !durable)
        };

        if i % 65_536 == 65_535 {
            check(i as u64 + 1, &out.delta)?;
        }
        let q: [Id; 4] = std::array::from_fn(|j| {
            Id(u64::from_le_bytes(
                rec[1 + j * 8..9 + j * 8].try_into().unwrap(),
            ))
        });
        match rec[0] {
            WAL_INSERT | WAL_DELETE => pending.push((rec[0], q)),
            WAL_CONFIGURATION => {}
            WAL_CONTROL => control.extend_from_slice(&rec[1..]),
            // the header record that starts the log, checked by `header_version`
            // above: the replay accepts it as the log's first complete part
            WAL_HEADER if i == 0 => {
                txn_start = 1;
                out.good = WAL_REC;
            }
            WAL_COMMIT => {
                let (seq, ts, kind, flags) = match commit::open_wal_commit_with_crc(rec, crc) {
                    Some(Ok(meta)) => meta,
                    // a commit record without metadata is one whose bytes after a
                    // sector boundary did not reach the disk (see `wal_torn_from`)
                    None => {
                        if torn(next_seq(&out))? {
                            break;
                        }
                        return Err(Error::Corrupt(format!(
                            "{}: missing commit metadata in the transaction ending at byte {}",
                            from.path.display(),
                            (i + 1) * WAL_REC
                        )));
                    }
                    Some(Err(())) => {
                        if torn(next_seq(&out))? {
                            break;
                        }
                        return Err(Error::Corrupt(format!(
                            "{}: checksum mismatch in the transaction ending at byte {}",
                            from.path.display(),
                            (i + 1) * WAL_REC
                        )));
                    }
                };
                // The immutable base predates this sealed transaction. Missing
                // labels cannot be caused by a torn delta vocabulary append.
                if pending
                    .iter()
                    .any(|(_, q)| !valid_base_labels(from.generation, q))
                {
                    return Err(Error::Corrupt(format!(
                        "{}: commit {seq} names an unknown base vocabulary label",
                        from.path.display()
                    )));
                }
                // A complete sealed malformed binding is corruption, even in the
                // last transaction. It must not become a convenient torn tail.
                let configuration_digest =
                    std::mem::take(&mut binding).finish(wal_version, flags)?;
                crc = flate2::Crc::new();
                // A sealed frame that does not decode is corruption as well.
                let frame = if flags & commit::WAL_FLAG_CONTROL != 0 {
                    Some(crate::control::Frame::from_chunks(&control).map_err(|e| {
                        Error::Corrupt(format!(
                            "{}: the control frame of the transaction ending at byte {}: {e}",
                            from.path.display(),
                            (i + 1) * WAL_REC
                        ))
                    })?)
                } else {
                    None
                };
                control.clear();
                // A commit's new terms and its WAL records are synced at the same time
                // (see `sync_commit_reused`): after a crash, a commit that was not durable yet
                // may name terms that did not reach `delta.vocab`.
                let needs = delta_ids_end(pending.iter().map(|(_, q)| q));
                if needs > dvocab_len {
                    if torn(next_seq(&out))? {
                        break;
                    }
                    return Err(Error::Corrupt(format!(
                        "{}: the transaction ending at byte {} names delta term {}, beyond the {dvocab_len} terms of delta.vocab",
                        from.path.display(),
                        (i + 1) * WAL_REC,
                        needs - 1
                    )));
                }
                // A commit of a group syncs its annotation together with its WAL records,
                // and the kernel may write the records back first: after a crash, a commit
                // that was not acknowledged can lack the annotation it asked for. It is
                // then a torn tail like one that names terms the vocabulary lacks. When a
                // later record shows the commit was durable, its fence synced the
                // annotation as well, so the file lost it afterwards: the commit stays.
                if let Some(set) = from.annotated
                    && flags & commit::WAL_FLAG_ANNOTATED != 0
                    && !set.contains(&seq)
                {
                    if torn(next_seq(&out))? {
                        break;
                    }
                    tracing::warn!(
                        target: "sparkles::annotations",
                        commit = seq,
                        "the annotation of a durable commit is missing from annotations.bin"
                    );
                }
                let (mut ins, mut del) = (0i64, 0i64);
                let touched: Vec<[Id; 4]> = if from.keep_touched {
                    pending.iter().map(|(_, q)| *q).collect()
                } else {
                    Vec::new()
                };
                let default_graph = pending.iter().any(|(_, q)| q[3] == Id::DEFAULT_GRAPH);
                // A sealed all-insert transaction over an empty delta has
                // no tombstones to undo. Keep receipt and probe order intact,
                // using the existing first-touch map for the distinct run.
                let packed = pending.len() >= 4096
                    && out.delta.is_empty()
                    && pending.iter().all(|(op, _)| *op == WAL_INSERT);
                for batch in pending.chunks(64) {
                    let membership =
                        wal::base_membership(probe.perm(Perm::Spo), cache, batch, |(_, q)| *q)?;
                    for (i, &(op, q)) in batch.iter().enumerate() {
                        let k = Perm::Spo.to_key(&q);
                        let in_base = membership[i];
                        let spo = Perm::Spo.index();
                        let present = *start.entry(k).or_insert_with(|| {
                            out.delta.ins[spo].contains(&k)
                                || (in_base && !out.delta.del[spo].contains(&k))
                        });
                        match (op == WAL_INSERT, present) {
                            (true, false) => ins += 1,
                            (true, true) => del -= 1,
                            (false, true) => del += 1,
                            (false, false) => ins -= 1,
                        }
                        if !packed {
                            apply(
                                &probe.generation,
                                &mut out.delta,
                                &q,
                                op == WAL_INSERT,
                                in_base,
                            );
                        }
                    }
                }
                if packed {
                    let mut fresh: Vec<_> = std::mem::take(&mut start)
                        .into_iter()
                        .filter_map(|(key, present)| (!present).then_some(key))
                        .collect();
                    fresh.sort_unstable();
                    staged_load::insert_sorted(&probe.generation, &mut out.delta, &fresh, &|| {
                        Ok(())
                    })?;
                }
                pending.clear();
                start.clear();
                let (ins, del) = (ins.max(0) as u64, del.max(0) as u64);
                quads = (quads + ins).saturating_sub(del);
                out.next_bnode = out.next_bnode.max(q[0].0);
                out.version += 1;
                let prev = out.commits.last().copied().unwrap_or(from.base);
                if seq != prev.seq + 1 {
                    return Err(Error::Corrupt(format!(
                        "{}: commit {seq} follows commit {}",
                        from.path.display(),
                        prev.seq
                    )));
                }
                out.commits.push(CommitInfo {
                    seq,
                    timestamp_ms: ts,
                    kind,
                    inserted: ins,
                    deleted: del,
                    quads,
                    generation: from.gen_no,
                    bulk: false,
                    exact: true,
                    reconstructed: false,
                    default_graph,
                    unvalidated: flags & commit::WAL_FLAG_UNVALIDATED != 0,
                });
                if from.keep_touched {
                    out.touched.push((seq, touched));
                }
                if let Some(frame) = frame {
                    out.control
                        .push(crate::control::WalFrame { commit: seq, frame });
                }
                // The original framing/term/sequence rules accepted this
                // complete event. A lost/orphan reference refuses here, before
                // any caller may truncate a tail or publish recovered data.
                let point = wal::WalPoint {
                    seq,
                    offset: ((i + 1) * WAL_REC) as u64,
                };
                configuration(wal::probe::WalCommitObservation {
                    start_offset: (txn_start * WAL_REC) as u64,
                    point,
                    configuration: configuration_digest,
                    metadata: Some((ts, kind, flags)),
                })?;
                out.good = (i + 1) * WAL_REC;
                out.index.note(point);
                txn_start = i + 1;
            }
            // A commit that overwrites preallocated space may reach the disk in any
            // order of its pages, so a crash can leave zeros in the middle of it, before
            // its commit record. Space preallocated after the last commit is zeros too.
            // Truncating damage that a later record proves durable would drop the
            // committed transactions after it.
            op => {
                if torn(next_seq(&out))? {
                    break;
                }
                return Err(Error::Corrupt(format!(
                    "{}: unknown record type {op} at byte {}, before the last commit",
                    from.path.display(),
                    i * WAL_REC
                )));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::RdfFormat;

    fn collect_len(src: &Source) -> usize {
        let mut n = 0;
        crate::io::parse_source_into(src, |_| {
            n += 1;
            Ok(())
        })
        .unwrap();
        n
    }

    #[test]
    fn the_read_ahead_of_a_slow_stream_stops_at_the_deadline() {
        struct Slow;
        impl std::io::Read for Slow {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                std::thread::sleep(std::time::Duration::from_millis(25));
                buf[0] = b' ';
                Ok(1)
            }
        }
        stops_at_the_deadline(|| Source::from_reader(Slow, RdfFormat::NTriples, None));
    }

    /// A load and a replace of the stream `src` into a store that holds a quad stop at a
    /// near deadline, at the default threshold, where the plan reads the stream's size,
    /// and at the largest, where it reads none.
    fn stops_at_the_deadline(src: impl Fn() -> Source) {
        for threshold in [StoreOptions::default().bulk_threshold, u64::MAX] {
            for load in [false, true] {
                let store = Store::in_memory(StoreOptions {
                    bulk_threshold: threshold,
                    ..Default::default()
                });
                store
                    .load(&[Source::from_bytes(
                        b"<http://e/a> <http://e/b> <http://e/c> .".to_vec(),
                        RdfFormat::NTriples,
                        None,
                    )])
                    .unwrap();
                let o = crate::guard::WriteOptions {
                    deadline: Some(
                        std::time::Instant::now() + std::time::Duration::from_millis(30),
                    ),
                    ..Default::default()
                };
                let t = std::time::Instant::now();
                let e = if load {
                    store.load_with(&[src()], CommitKind::Load, &o).map(|_| ())
                } else {
                    store
                        .replace_with(ReplaceTarget::All, &[src()], CommitKind::Transaction, &o)
                        .map(|_| ())
                }
                .unwrap_err();
                let case = format!("threshold {threshold}, load {load}");
                assert!(matches!(e, Error::Timeout), "{case}: {e}");
                assert!(
                    t.elapsed() < std::time::Duration::from_millis(500),
                    "{case}: {:?}",
                    t.elapsed()
                );
                assert_eq!(store.snapshot().len(), 1, "{case}");
            }
        }
    }

    #[test]
    fn format6_rejects_interior_label_gaps_at_ingress_and_sealed_replay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:a> <urn:b> <urn:c> }",
            &Default::default(),
        )
        .unwrap();
        store
            .compact_with(&CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        let snap = store.snapshot();
        let a = snap.lookup_iri("urn:a").unwrap();
        let b = snap.lookup_iri("urn:b").unwrap();
        let gap = Id(a.0 + 1);
        assert!(gap.0 < b.0 && snap.generation.vocab.rank(gap).is_none());
        let q = [gap, b, a, Id::DEFAULT_GRAPH];
        {
            let mut tx = store.write();
            assert!(tx.insert(q).is_err());
            assert!(tx.delete(q).is_err());
            assert!(tx.insert_bulk(vec![q]).is_err());
            assert!(tx.replace_graph_bulk(Id::DEFAULT_GRAPH, vec![q]).is_err());
            assert!(!tx.is_dirty());
        }
        let path = snap.generation.dir.as_ref().unwrap().join("wal.log");
        let seq = snap.commit + 1;
        drop(store);
        let mut data = [0; WAL_REC];
        data[0] = WAL_INSERT;
        for (bytes, id) in data[1..].as_chunks_mut::<8>().0.iter_mut().zip(q) {
            bytes.copy_from_slice(&id.0.to_le_bytes());
        }
        let mut seal = [0; WAL_REC];
        seal[0] = WAL_COMMIT;
        commit::seal_wal_commit(&mut seal, seq, 1, CommitKind::Update, 0, &data);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(WAL_REC);
        bytes.extend(data);
        bytes.extend(seal);
        std::fs::write(&path, &bytes).unwrap();
        let from = wal::WalPoint {
            seq: snap.commit,
            offset: WAL_REC as u64,
        };
        let to = wal::WalPoint {
            seq,
            offset: bytes.len() as u64,
        };
        for replay in [
            wal::apply_forward::<crate::budgeted::Unlimited>,
            wal::apply_backward,
        ] {
            let result = replay(
                &path,
                &snap.generation,
                &snap.cache,
                &mut Delta::default(),
                from,
                to,
                &crate::budgeted::Unlimited,
            );
            assert!(
                matches!(result, Err(Error::Corrupt(e)) if e.contains("unknown base vocabulary label"))
            );
        }
        drop(snap);
        assert!(
            matches!(Store::open(dir.path(), Default::default()), Err(Error::Corrupt(e)) if e.contains("unknown base vocabulary label"))
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn a_publish_hook_that_waits_past_the_deadline_publishes_nothing() {
        let quads = |n: usize| {
            (0..n)
                .map(|i| format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"))
                .collect::<String>()
                .into_bytes()
        };
        // the bulk path into an empty store, and a transaction into one that holds data
        for filled in [false, true] {
            let store = Store::in_memory(StoreOptions::default());
            if filled {
                store
                    .load(&[Source::from_bytes(quads(2), RdfFormat::NTriples, None)])
                    .unwrap();
            }
            let before = store.snapshot().len();
            let o = crate::guard::WriteOptions {
                deadline: Some(std::time::Instant::now() + std::time::Duration::from_millis(200)),
                before_publish: Some(crate::guard::PublishHook::new(|| {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    Ok(())
                })),
                ..Default::default()
            };
            let src = Source::from_bytes(quads(50), RdfFormat::NTriples, None);
            let e = store.load_with(&[src], CommitKind::Load, &o).unwrap_err();
            assert!(matches!(e, Error::Timeout), "{e}");
            assert_eq!(store.snapshot().len(), before, "filled {filled}");
            store
                .load(&[Source::from_bytes(quads(1), RdfFormat::NTriples, None)])
                .unwrap();
        }
    }

    #[test]
    fn a_gzip_header_that_trickles_stops_at_the_deadline() {
        /// A gzip header that names a file, whose name never ends.
        struct Header(usize);
        impl std::io::Read for Header {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                // magic, deflate, the FNAME flag, time, flags and OS
                const START: [u8; 10] = [0x1f, 0x8b, 8, 0x08, 0, 0, 0, 0, 0, 3];
                if self.0 < START.len() {
                    let n = buf.len().min(START.len() - self.0);
                    buf[..n].copy_from_slice(&START[self.0..self.0 + n]);
                    self.0 += n;
                    return Ok(n);
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
                buf[0] = b'a';
                Ok(1)
            }
        }
        stops_at_the_deadline(|| Source::from_reader(Header(0), RdfFormat::NTriples, None));
    }

    #[test]
    fn a_failing_publish_hook_abandons_the_write() {
        let quads = |n: usize| {
            (0..n)
                .map(|i| format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"))
                .collect::<String>()
                .into_bytes()
        };
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        let o = crate::guard::WriteOptions {
            before_publish: Some(crate::guard::PublishHook::new(move || {
                seen.fetch_add(1, Ordering::Relaxed);
                Err(Error::Cancelled)
            })),
            ..Default::default()
        };
        // the bulk path into an empty store, and a transaction into one that holds data
        for filled in [false, true] {
            let store = Store::in_memory(StoreOptions::default());
            if filled {
                store
                    .load(&[Source::from_bytes(quads(2), RdfFormat::NTriples, None)])
                    .unwrap();
            }
            let before = store.snapshot().len();
            let src = Source::from_bytes(quads(50), RdfFormat::NTriples, None);
            let e = store.load_with(&[src], CommitKind::Load, &o).unwrap_err();
            assert!(matches!(e, Error::Cancelled), "{e}");
            assert_eq!(store.snapshot().len(), before);
            // the store still takes writes
            store
                .load(&[Source::from_bytes(quads(1), RdfFormat::NTriples, None)])
                .unwrap();
        }
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_short_stream_loads_an_empty_store_by_a_transaction() {
        let lines = |n: usize| {
            (0..n)
                .map(|i| format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"))
                .collect::<String>()
                .into_bytes()
        };
        for (n, transactional) in [(3usize, true), (400_000, false)] {
            let store = Store::in_memory(StoreOptions::default());
            let src =
                Source::from_reader(std::io::Cursor::new(lines(n)), RdfFormat::NTriples, None);
            assert_eq!(store.load(&[src]).unwrap(), n as u64);
            let snap = store.snapshot();
            assert_eq!(snap.len(), n as u64);
            // a rebuild leaves the quads in the base, a transaction in the delta
            assert_eq!(!snap.delta.is_empty(), transactional, "{n}");
        }
    }

    #[test]
    fn unknown_length_bulk_preview_stops_before_the_tail() {
        use std::io::Read;
        struct LongStream(std::io::Cursor<Vec<u8>>, Arc<AtomicBool>);
        impl Read for LongStream {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.read(buf)?;
                if n == 0 {
                    self.1.store(true, Ordering::Relaxed);
                }
                Ok(n)
            }
        }
        let exhausted = Arc::new(AtomicBool::new(false));
        let data = b"<urn:s> <urn:p> <urn:o> .\n".repeat(500_000);
        let src = Source::from_reader(
            LongStream(std::io::Cursor::new(data), exhausted.clone()),
            RdfFormat::NTriples,
            None,
        );
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        });
        let opts = crate::guard::WriteOptions {
            dry_run: Some(Default::default()),
            max_bulk_preview_quads: Some(2),
            ..Default::default()
        };
        let err = store
            .load_with(&[src], CommitKind::Load, &opts)
            .unwrap_err();
        assert_eq!(err.code(), "preview-too-large", "{err}");
        assert!(!exhausted.load(Ordering::Relaxed));
        assert!(store.snapshot().is_empty());
    }

    #[test]
    fn a_large_stream_replaces_through_the_bulk_path() {
        let lines = |n: usize| {
            (0..n)
                .map(|i| format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"))
                .collect::<String>()
                .into_bytes()
        };
        let stream =
            |n| Source::from_reader(std::io::Cursor::new(lines(n)), RdfFormat::NTriples, None);
        // the read-ahead decides, and the stream still parses in full afterwards
        let big = stream(1000);
        let o = crate::guard::WriteOptions::default();
        assert!(streams_exceed(std::slice::from_ref(&big), 800, &o).unwrap());
        let small = stream(3);
        assert!(!streams_exceed(std::slice::from_ref(&small), 800, &o).unwrap());
        assert!(
            !streams_exceed(
                &[Source::from_bytes(lines(1000), RdfFormat::NTriples, None)],
                800,
                &o
            )
            .unwrap()
        );
        // a compressed stream is measured by its decompressed bytes, however well it packs
        let packed = |n| {
            let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            std::io::Write::write_all(&mut w, &lines(n)).unwrap();
            w.finish().unwrap()
        };
        let gz = Source::from_reader(
            std::io::Cursor::new(packed(300_000)),
            RdfFormat::NTriples,
            None,
        );
        assert!(streams_exceed(std::slice::from_ref(&gz), SMALL_STREAM_BYTES, &o).unwrap());
        assert_eq!(collect_len(&gz), 300_000);
        let gz = Source::from_reader(std::io::Cursor::new(packed(30)), RdfFormat::NTriples, None);
        assert!(!streams_exceed(std::slice::from_ref(&gz), SMALL_STREAM_BYTES, &o).unwrap());
        assert_eq!(collect_len(&gz), 30);
        for (src, n) in [(big, 1000u64), (small, 3)] {
            let store = Store::in_memory(StoreOptions {
                bulk_threshold: 10,
                ..StoreOptions::default()
            });
            store
                .load(&[Source::from_bytes(lines(5), RdfFormat::NTriples, None)])
                .unwrap();
            assert_eq!(store.replace(ReplaceTarget::All, &[src]).unwrap(), n);
            assert_eq!(store.snapshot().len(), n);
        }
    }

    #[test]
    fn corrupt_intermediate_vocab_probe_cannot_allocate_a_duplicate_delta_id() {
        use crate::vocab::FC_BLOCK;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: 1,
                ..crate::store::flat_options()
            },
        )
        .unwrap();
        let rows: String = (0..128 * FC_BLOCK)
            .map(|i| format!("<urn:s{i:05}> <urn:p> <urn:o> .\n"))
            .collect();
        store
            .load(&[Source::from_bytes(
                rows.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let id = (95 * FC_BLOCK) as u64;
        let (key, path) = {
            let snap = store.snapshot();
            let key = snap
                .generation
                .vocab
                .get(crate::vocab::VocabRank(id))
                .unwrap();
            assert_eq!(
                snap.lookup_key(&key),
                Some(
                    snap.generation
                        .vocab
                        .id_for_rank(crate::vocab::VocabRank(id))
                )
            );
            (
                key,
                dir.path().join(&snap.generation.name).join("vocab.off"),
            )
        };
        drop(store);

        // Block 95 itself is intact. Searching for it probes block 92,
        // whose upper bound comes from the damaged offset of block 93.
        let mut offsets = std::fs::read(&path).unwrap();
        offsets[93 * 8..94 * 8].fill(0);
        std::fs::write(path, offsets).unwrap();
        let reopened = Store::open(dir.path(), crate::store::flat_options()).unwrap();
        let mut w = reopened.write();
        assert_eq!(
            w.base
                .generation
                .vocab
                .get(crate::vocab::VocabRank(id))
                .as_ref(),
            Some(&key)
        );
        let before = w.mutation_mark();
        assert!(matches!(w.intern_key(&key), Err(Error::Corrupt(_))));
        assert!(!w.mutated_since(before));
        assert_eq!(w.base.generation.dvocab.find(&key), None);
        assert!(!w.commit().unwrap().committed);
    }

    #[test]
    fn poisoned_writer_refuses_transaction_admission_and_vocabulary_appends() {
        let store = Store::in_memory(StoreOptions::default());
        store.writer.lock().poisoned = true;
        assert!(matches!(
            store.try_write_with(CommitKind::Load, Default::default()),
            Err(Error::Poisoned)
        ));
        let before = store.snapshot().generation.dvocab.len();
        let mut txn = store.write();
        assert!(matches!(txn.intern_key(b"unused"), Err(Error::Poisoned)));
        assert_eq!(store.snapshot().generation.dvocab.len(), before);
    }

    std::thread_local! {
        pub(super) static WRITE_BASE_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// rows of an old snapshot that `write_snapshot` read on this thread
        pub(super) static SNAPSHOT_ROWS_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// The quads of a store as N-Quads lines, with every blank-node label made the same
    /// so that two stores that numbered their nodes apart compare.
    fn normalized_quads(store: &Store) -> Vec<String> {
        let mut out: Vec<String> = super::branch_tests::dump(store)
            .into_iter()
            .map(|l| {
                l.split(' ')
                    .map(|t| if t.starts_with("_:") { "_:b" } else { t })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_whole_dataset_bulk_replace_reads_none_of_the_old_rows() {
        let mut old = String::new();
        for i in 0..400 {
            old.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/p> \"{i}\" .\n"
            ));
            old.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/p> _:b{i} <http://ex.org/g{}> .\n",
                i % 7
            ));
        }
        let new = "<http://ex.org/a> <http://ex.org/p> <http://ex.org/b> .\n\
                   <http://ex.org/a> <http://ex.org/q> _:x <http://ex.org/g1> .\n\
                   <http://ex.org/c> <http://ex.org/p> \"new\" <http://ex.org/h> .\n";
        let source = || Source::from_bytes(new.as_bytes().to_vec(), RdfFormat::NQuads, None);
        let populated = |threshold: u64| {
            let store = Store::in_memory(StoreOptions {
                bulk_threshold: threshold,
                ..Default::default()
            });
            store
                .load(&[Source::from_bytes(
                    old.as_bytes().to_vec(),
                    RdfFormat::NQuads,
                    None,
                )])
                .unwrap();
            // a committed delta on top of the generation, which the replace drops too
            let mut w = store.write();
            let q = w
                .encode_quad(&quad("delta", "p", "o"), &mut Default::default())
                .unwrap();
            assert!(w.insert(q).unwrap());
            w.commit().unwrap();
            assert_eq!(store.snapshot().len(), 801);
            store
        };
        let replace = |store: &Store, o: &crate::guard::WriteOptions| {
            store.replace_with(ReplaceTarget::All, &[source()], CommitKind::GspPut, o)
        };
        let dry = crate::guard::WriteOptions {
            dry_run: Some(crate::preview::DryRun::default()),
            ..Default::default()
        };
        let preview_of = |r: Result<(u64, Receipt)>| match r {
            Err(Error::DryRun(p)) => (p.commit.map(|c| (c.inserted, c.deleted, c.quads)), {
                let mut g = p.graphs.clone();
                g.sort_by_key(|c| c.graph.to_string());
                g
            }),
            other => panic!("not a dry run: {:?}", other.map(|(n, _)| n)),
        };

        // the reference: a transactional replace
        let tx = populated(u64::MAX);
        let tx_preview = preview_of(replace(&tx, &dry));
        let (tx_parsed, tx_receipt) = replace(&tx, &Default::default()).unwrap();
        assert!(!tx_receipt.commit.bulk);

        let bulk = populated(0);
        let bulk_preview = preview_of(replace(&bulk, &dry));
        let head = bulk.snapshot().commit;
        let next_bnode = bulk.writer.lock().next_bnode;
        SNAPSHOT_ROWS_READ.with(|n| n.set(0));
        let (parsed, receipt) = replace(&bulk, &Default::default()).unwrap();
        assert_eq!(
            SNAPSHOT_ROWS_READ.with(|n| n.get()),
            0,
            "the builder read rows of the dataset it replaces"
        );
        assert!(receipt.committed && receipt.commit.bulk);
        assert_eq!(receipt.commit.seq, head + 1);
        assert_eq!(parsed, tx_parsed);
        assert_eq!(
            (
                receipt.commit.inserted,
                receipt.commit.deleted,
                receipt.commit.quads
            ),
            (
                tx_receipt.commit.inserted,
                tx_receipt.commit.deleted,
                tx_receipt.commit.quads
            )
        );
        assert_eq!((receipt.commit.inserted, receipt.commit.deleted), (3, 801));
        assert_eq!(bulk_preview, tx_preview);
        assert_eq!(normalized_quads(&bulk), normalized_quads(&tx));
        // the replacement's blank node is numbered past every node handed out before
        let snap = bulk.snapshot();
        let mut nodes = Vec::new();
        snap.for_each_quad(|q| {
            nodes.extend(q.iter().filter(|id| id.tag() == Tag::BNode).copied());
            Ok(())
        })
        .unwrap();
        assert_eq!(nodes.len(), 1);
        assert!(nodes[0].payload() >= next_bnode);
        assert!(bulk.writer.lock().next_bnode > nodes[0].payload());

        // a replace of some graphs still reads the rows it keeps
        let bulk = populated(0);
        SNAPSHOT_ROWS_READ.with(|n| n.set(0));
        bulk.replace_with(
            ReplaceTarget::Named(NamedNode::new_unchecked("http://ex.org/g1")),
            &[Source::from_bytes(
                b"<http://ex.org/a> <http://ex.org/p> <http://ex.org/b> .\n".to_vec(),
                RdfFormat::NTriples,
                Some(NamedNode::new_unchecked("http://ex.org/g1")),
            )],
            CommitKind::GspPut,
            &Default::default(),
        )
        .unwrap();
        assert!(SNAPSHOT_ROWS_READ.with(|n| n.get()) > 0);
    }

    /// A quad that names a delta-vocabulary term is never looked up in the physical
    /// base, and every answer stays the same whether the quad repeats, is rolled back,
    /// moves into the base vocabulary by a compaction, is read through a linked branch,
    /// or comes with blank nodes merged in from another branch's range.
    #[test]
    fn delta_vocabulary_quads_skip_the_base_probe() {
        use crate::branch::BranchOptions;
        let probes = || WRITE_BASE_PROBES.with(|n| n.replace(0));
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
        store
            .load(&[Source::from_bytes(
                b"<http://ex.org/base> <http://ex.org/p> <http://ex.org/o> .\n\
                  <http://ex.org/base> <http://ex.org/p> _:n .\n"
                    .to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let encode = |w: &mut WriteTxn<'_>, s: &str| {
            w.encode_quad(&quad(s, "p", "o"), &mut Default::default())
                .unwrap()
        };

        let mut w = store.write();
        let base = encode(&mut w, "base");
        assert!(base.iter().all(|id| id.tag() != Tag::Delta));
        let new = encode(&mut w, "new");
        assert_eq!(new[0].tag(), Tag::Delta);
        probes();
        // a quad of base terms is probed, a quad of a new term is not
        assert!(!w.insert(base).unwrap());
        assert_eq!(probes(), 1);
        assert!(!w.contains(&new).unwrap());
        assert!(!w.delete(new).unwrap());
        assert!(w.insert(new).unwrap());
        assert!(!w.insert(new).unwrap(), "a repeat is found in the delta");
        assert!(w.contains(&new).unwrap());
        assert!(w.delete(new).unwrap());
        assert!(!w.delete(new).unwrap());
        assert!(w.insert(new).unwrap());
        assert_eq!(probes(), 0);
        // a rolled back term and quad leave nothing behind
        w.discard_terms().unwrap();
        drop(w);
        let mut w = store.write();
        let again = encode(&mut w, "new");
        assert_eq!(again[0].tag(), Tag::Delta);
        assert!(!w.contains(&again).unwrap());
        assert!(w.insert(again).unwrap());
        assert_eq!(probes(), 0);
        w.commit().unwrap();
        // committed, the quad is in the base snapshot's delta
        let mut w = store.write();
        assert!(!w.insert(again).unwrap());
        assert!(w.contains(&again).unwrap());
        assert_eq!(probes(), 0);
        drop(w);
        // a compaction moves the term into the base vocabulary and the quad into the
        // physical base, where it is probed and found
        store.compact().unwrap();
        let mut w = store.write();
        let compacted = encode(&mut w, "new");
        assert_eq!(compacted[0].tag(), Tag::Vocab);
        assert!(!w.insert(compacted).unwrap());
        assert_eq!(probes(), 1);
        assert!(w.delete(compacted).unwrap());
        assert_eq!(probes(), 1);
        drop(w);

        // a linked branch reads its upstream's built files
        store
            .create_branch("dev", &BranchOptions::default())
            .unwrap();
        let dev = store.branch("dev").unwrap();
        assert!(dev.snapshot().generation.linked().is_some());
        let mut w = dev.write();
        let inherited = encode(&mut w, "new");
        assert_eq!(inherited[0].tag(), Tag::Vocab);
        assert!(!w.insert(inherited).unwrap());
        assert_eq!(probes(), 1);
        let own = encode(&mut w, "devonly");
        assert_eq!(own[0].tag(), Tag::Delta);
        assert!(w.insert(own).unwrap());
        assert!(!w.insert(own).unwrap());
        assert_eq!(probes(), 0);
        w.commit().unwrap();
        // a blank node of the branch's range, merged into main
        super::branch_tests::apply(&dev, "+<http://ex.org/m> <http://ex.org/p> _:fresh .");
        drop(dev);
        store
            .merge("dev", crate::branch::MAIN, &Default::default())
            .unwrap();
        let find = |snap: &Snapshot, s: &str| {
            let s = snap.lookup_iri(&format!("http://ex.org/{s}")).unwrap();
            let mut found = Vec::new();
            snap.for_each_quad(|q| {
                if q[0] == s {
                    found.push(*q);
                }
                Ok(())
            })
            .unwrap();
            found
        };
        let check = |store: &Store, merged: [Id; 4], devonly: [Id; 4]| {
            let mut w = store.write();
            assert!(w.bnode_allocated(merged[2]));
            assert!(!w.insert(merged).unwrap());
            assert!(!w.insert(devonly).unwrap());
            assert!(w.contains(&merged).unwrap() && w.contains(&devonly).unwrap());
            assert!(w.delete(merged).unwrap());
            assert!(!w.contains(&merged).unwrap());
            assert!(w.insert(merged).unwrap());
            assert!(w.delete(devonly).unwrap());
            assert!(w.insert(devonly).unwrap());
            assert!(!w.commit().unwrap().committed, "all changes cancel");
        };
        let snap = store.snapshot();
        let [merged] = find(&snap, "m")[..] else {
            panic!("one merged quad")
        };
        let [devonly] = find(&snap, "devonly")[..] else {
            panic!("one merged quad")
        };
        assert_eq!(merged[2].tag(), Tag::BNode);
        check(&store, merged, devonly);
        // and once the merged quads are in the physical base
        store.compact().unwrap();
        let snap = store.snapshot();
        let [merged] = find(&snap, "m")[..] else {
            panic!("one merged quad")
        };
        let [devonly] = find(&snap, "devonly")[..] else {
            panic!("one merged quad")
        };
        assert!(
            merged
                .iter()
                .chain(&devonly)
                .all(|id| id.tag() != Tag::Delta)
        );
        check(&store, merged, devonly);
    }

    /// A large `CLEAR` as the last operation of a request drops its graphs from the
    /// commit's rebuild, with the counts, preview and data of the quad-by-quad clear.
    #[test]
    fn a_large_trailing_clear_drops_its_graphs_from_the_rebuild() {
        use crate::sparql::QueryOptions;
        use crate::sparql::update::update_as;
        let mut data = String::new();
        for i in 0..200 {
            data.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/p> \"{i}\" <http://ex.org/g> .\n"
            ));
        }
        for i in 0..5 {
            data.push_str(&format!(
                "<http://ex.org/t{i}> <http://ex.org/p> \"{i}\" <http://ex.org/h> .\n\
                 <http://ex.org/d{i}> <http://ex.org/p> \"{i}\" .\n"
            ));
        }
        let populated = |threshold: u64| {
            let store = Store::in_memory(StoreOptions {
                bulk_threshold: threshold,
                ..Default::default()
            });
            store
                .load(&[Source::from_bytes(
                    data.as_bytes().to_vec(),
                    RdfFormat::NQuads,
                    None,
                )])
                .unwrap();
            store
        };
        let dry = QueryOptions {
            write: crate::guard::WriteOptions {
                dry_run: Some(crate::preview::DryRun::default()),
                ..Default::default()
            },
            ..Default::default()
        };
        for (request, deleted) in [
            ("CLEAR GRAPH <http://ex.org/g>", 200),
            (
                "INSERT DATA { GRAPH <http://ex.org/g> { <http://ex.org/x> <http://ex.org/p> 1 } } ;\
                 DELETE DATA { GRAPH <http://ex.org/g> { <http://ex.org/s0> <http://ex.org/p> \"0\" } } ;\
                 DROP GRAPH <http://ex.org/g>",
                // the deleted quad, then the 199 quads and the inserted one the drop takes
                201,
            ),
            ("CLEAR ALL", 210),
            ("DROP NAMED", 205),
        ] {
            let run = |threshold: u64| {
                let store = populated(threshold);
                let preview = match update_as(&store, request, &dry, CommitKind::GspDelete) {
                    Err(Error::DryRun(p)) => {
                        let mut g = p.graphs.clone();
                        g.sort_by_key(|c| c.graph.to_string());
                        (p.commit.map(|c| (c.inserted, c.deleted, c.quads)), g)
                    }
                    other => panic!("not a dry run: {:?}", other.map(|s| s.deleted)),
                };
                let stats =
                    update_as(&store, request, &Default::default(), CommitKind::GspDelete).unwrap();
                let c = stats.commit.as_ref().unwrap().commit;
                (store, preview, stats.deleted, c)
            };
            let (tx, tx_preview, tx_deleted, tx_commit) = run(u64::MAX);
            let (bulk, bulk_preview, bulk_deleted, bulk_commit) = run(10);
            assert!(!tx_commit.bulk, "{request}");
            assert!(bulk_commit.bulk, "{request}");
            assert_eq!(bulk_deleted, tx_deleted, "{request}");
            assert_eq!(tx_deleted, deleted, "{request}");
            assert_eq!(
                (bulk_commit.inserted, bulk_commit.deleted, bulk_commit.quads),
                (tx_commit.inserted, tx_commit.deleted, tx_commit.quads),
                "{request}"
            );
            assert_eq!(bulk_preview, tx_preview, "{request}");
            assert_eq!(normalized_quads(&bulk), normalized_quads(&tx), "{request}");
        }
        // a clear that a later operation reads stays quad by quad, so the read sees it
        let store = populated(10);
        let stats = update_as(
            &store,
            "CLEAR GRAPH <http://ex.org/g> ;\
             INSERT { <http://ex.org/copy> <http://ex.org/p> ?o } \
             WHERE { GRAPH <http://ex.org/g> { ?s ?p ?o } }",
            &Default::default(),
            CommitKind::Update,
        )
        .unwrap();
        assert_eq!((stats.deleted, stats.inserted), (200, 0));
        assert!(!stats.commit.unwrap().commit.bulk);
        // a small clear stays quad by quad
        let store = populated(10);
        let stats = update_as(
            &store,
            "CLEAR GRAPH <http://ex.org/h>",
            &Default::default(),
            CommitKind::Update,
        )
        .unwrap();
        assert_eq!(stats.deleted, 5);
        assert!(!stats.commit.unwrap().commit.bulk);
    }

    /// 200 quads in `<g>`, 5 in `<h>`, 5 in the default graph, and `more`.
    fn clear_fixture(store: &Store, more: &str) {
        let mut data = String::new();
        for i in 0..200 {
            data.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/p> \"{i}\" <http://ex.org/g> .\n"
            ));
        }
        for i in 0..5 {
            data.push_str(&format!(
                "<http://ex.org/t{i}> <http://ex.org/p> \"{i}\" <http://ex.org/h> .\n\
                 <http://ex.org/d{i}> <http://ex.org/p> \"{i}\" .\n"
            ));
        }
        data.push_str(more);
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
    }

    /// Run `request` as the whole of an update request and return its commit.
    fn clear_commit(store: &Store, request: &str) -> (u64, Receipt) {
        let stats = crate::sparql::update::update_as(
            store,
            request,
            &Default::default(),
            CommitKind::GspDelete,
        )
        .unwrap();
        (stats.deleted, stats.commit.unwrap())
    }

    /// A guard that rejects a commit whose changed graphs it is not told, and records
    /// the graphs of each commit it checks.
    struct ChangedGraphsGuard {
        seen: std::sync::Mutex<Vec<Option<Vec<u64>>>>,
    }

    impl crate::guard::CommitGuard for ChangedGraphsGuard {
        fn check(
            &self,
            c: &crate::guard::Candidate<'_>,
        ) -> Result<crate::guard::ValidationSummary> {
            use crate::guard::{GuardMode, GuardStatus, Severity, ValidationSummary};
            let graphs = c.changes.graphs();
            let status = if graphs.is_some() {
                GuardStatus::Passed
            } else {
                GuardStatus::Rejected
            };
            self.seen.lock().unwrap().push(graphs);
            Ok(ValidationSummary::empty(
                status,
                GuardMode::Reject,
                Severity::Violation,
            ))
        }

        fn describe(&self) -> String {
            "changed-graphs".into()
        }
    }

    /// A large clear under a write guard stays on the WAL path, so the guard is told the
    /// graphs it changes and does not validate graphs the clear leaves alone.
    #[test]
    fn a_guarded_large_clear_reports_the_graphs_it_changes() {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        });
        clear_fixture(&store, "");
        let guard = Arc::new(ChangedGraphsGuard {
            seen: Default::default(),
        });
        store.set_guard(Some(guard.clone()));
        let (deleted, r) = clear_commit(&store, "CLEAR GRAPH <http://ex.org/g>");
        assert_eq!(deleted, 200);
        assert!(r.committed && !r.commit.bulk);
        let g = store.snapshot().lookup_iri("http://ex.org/g").unwrap();
        assert_eq!(*guard.seen.lock().unwrap(), vec![Some(vec![g.0])]);
        assert_eq!(store.snapshot().len(), 10);

        // without a guard, the same clear drops its graph from the rebuild
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        });
        clear_fixture(&store, "");
        let (deleted, r) = clear_commit(&store, "CLEAR GRAPH <http://ex.org/g>");
        assert_eq!(deleted, 200);
        assert!(r.committed && r.commit.bulk);
    }

    /// A clear rebuilds the dataset only when it removes at least half of it, so a
    /// small graph of a large store is cleared quad by quad.
    #[test]
    fn a_large_clear_of_a_small_part_of_the_store_stays_quad_by_quad() {
        let mut more = String::new();
        for i in 0..1000 {
            more.push_str(&format!(
                "<http://ex.org/m{i}> <http://ex.org/p> \"{i}\" .\n"
            ));
        }
        let populated = || {
            let store = Store::in_memory(StoreOptions {
                bulk_threshold: 10,
                ..Default::default()
            });
            clear_fixture(&store, &more);
            assert_eq!(store.snapshot().len(), 1210);
            store
        };
        // 200 of 1210 quads
        let store = populated();
        let (deleted, r) = clear_commit(&store, "CLEAR GRAPH <http://ex.org/g>");
        assert_eq!(deleted, 200);
        assert!(r.committed && !r.commit.bulk);
        assert_eq!(store.snapshot().len(), 1010);
        // 1005 of 1210 quads
        let store = populated();
        let (deleted, r) = clear_commit(&store, "CLEAR DEFAULT");
        assert_eq!(deleted, 1005);
        assert!(r.committed && r.commit.bulk);
        assert_eq!(store.snapshot().len(), 205);
        // the whole dataset
        let store = populated();
        let (deleted, r) = clear_commit(&store, "CLEAR ALL");
        assert_eq!(deleted, 1210);
        assert!(r.committed && r.commit.bulk);
        assert!(store.snapshot().is_empty());
    }

    /// With the change log on, a clear takes the bulk path only when the states before
    /// and after it fit the log's bulk limit together, so the log, and its recovery
    /// after a crash, can list each quad the clear removes.
    #[test]
    fn a_large_clear_keeps_its_quad_history_in_the_change_log() {
        let run = |cap: u64, change_log: bool| {
            let store = Store::in_memory(StoreOptions {
                bulk_threshold: 10,
                change_log,
                change_log_bulk_max_quads: cap,
                ..Default::default()
            });
            clear_fixture(&store, "");
            let (deleted, r) = clear_commit(&store, "CLEAR GRAPH <http://ex.org/g>");
            assert_eq!(deleted, 200);
            assert!(r.committed);
            r.commit.bulk
        };
        // 210 quads before and 10 after
        assert!(run(220, true));
        assert!(!run(219, true));
        assert!(!run(0, true));

        // A persistent store with the change log on clears through the WAL, so the
        // change record lists each removed quad and survives a reopen. With the log off
        // the same clear takes the bulk path.
        let persistent = |change_log: bool| {
            let dir = tempfile::tempdir().unwrap();
            let options = StoreOptions {
                bulk_threshold: 10,
                change_log,
                ..Default::default()
            };
            let (before, r) = {
                let store = Store::open(dir.path(), options.clone()).unwrap();
                clear_fixture(&store, "");
                let before = store.snapshot().commit;
                let (deleted, r) = clear_commit(&store, "CLEAR GRAPH <http://ex.org/g>");
                assert_eq!(deleted, 200);
                assert!(r.committed);
                (before, r)
            };
            (dir, options, before, r)
        };
        let (_dir, _, _, r) = persistent(false);
        assert!(
            r.commit.bulk,
            "a clear without the change log takes the bulk path"
        );
        let (dir, options, before, r) = persistent(true);
        assert!(
            !r.commit.bulk,
            "a clear with the change log stays on the WAL"
        );
        let store = Store::open(dir.path(), options).unwrap();
        assert_eq!(store.snapshot().len(), 10);
        let page = store
            .changes(before, &crate::store::ChangesOptions::default())
            .unwrap();
        assert_eq!(page.commits.len(), 1);
        let entry = &page.commits[0];
        assert_eq!(entry.commit.seq, r.commit.seq);
        assert!(entry.complete(), "the clear's change record is exact");
        let mut removed: Vec<String> = entry
            .iter()
            .map(|(op, q)| {
                assert_eq!(op, crate::store::DiffOp::Remove);
                assert_eq!(q.graph_name.to_string(), "<http://ex.org/g>");
                q.subject.to_string()
            })
            .collect();
        removed.sort();
        let mut expected: Vec<String> = (0..200).map(|i| format!("<http://ex.org/s{i}>")).collect();
        expected.sort();
        assert_eq!(removed, expected);
    }

    /// A clear stages no drop for a graph without committed quads: the quads the
    /// request added to it are deleted, which cancels them, and the default graph is
    /// marked changed only when it had quads.
    #[test]
    fn a_large_clear_drops_only_graphs_with_committed_quads() {
        use crate::sparql::QueryOptions;
        use crate::sparql::update::update_as;
        let mut insert = String::from("INSERT DATA { GRAPH <http://ex.org/e> {");
        for i in 0..20 {
            insert.push_str(&format!(" <http://ex.org/e{i}> <http://ex.org/p> {i} ."));
        }
        insert.push_str(" } }");
        let dry = QueryOptions {
            write: crate::guard::WriteOptions {
                dry_run: Some(crate::preview::DryRun::default()),
                ..Default::default()
            },
            ..Default::default()
        };
        let small = |threshold: u64| {
            let store = Store::in_memory(StoreOptions {
                bulk_threshold: threshold,
                ..Default::default()
            });
            store
                .load(&[Source::from_bytes(
                    b"<http://ex.org/d> <http://ex.org/p> \"d\" .\n".to_vec(),
                    RdfFormat::NQuads,
                    None,
                )])
                .unwrap();
            store
        };
        // fill an empty graph past the threshold and clear it again: no net change
        for request in [
            format!("{insert} ; CLEAR GRAPH <http://ex.org/e>"),
            format!("{insert} ; DROP GRAPH <http://ex.org/e>"),
        ] {
            for threshold in [10, u64::MAX] {
                let store = small(threshold);
                let head = store.snapshot().commit;
                let preview = match update_as(&store, &request, &dry, CommitKind::Update) {
                    Err(Error::DryRun(p)) => p,
                    other => panic!("not a dry run: {:?}", other.map(|s| s.deleted)),
                };
                assert!(preview.commit.is_none(), "{request} at {threshold}");
                let stats =
                    update_as(&store, &request, &Default::default(), CommitKind::Update).unwrap();
                assert_eq!((stats.inserted, stats.deleted), (20, 20));
                let r = stats.commit.unwrap();
                assert!(!r.committed, "{request} at {threshold}");
                assert_eq!(store.snapshot().commit, head);
                assert_eq!(store.snapshot().len(), 1);
            }
        }

        // a graph filled by the request is cleared with the graphs that had quads
        let mixed = |threshold: u64| {
            let store = Store::in_memory(StoreOptions {
                bulk_threshold: threshold,
                ..Default::default()
            });
            clear_fixture(&store, "");
            let (deleted, r) = clear_commit(&store, &format!("{insert} ; CLEAR NAMED"));
            assert_eq!(deleted, 225);
            (store, r.commit)
        };
        let (tx, tx_commit) = mixed(u64::MAX);
        let (bulk, bulk_commit) = mixed(10);
        assert!(!tx_commit.bulk && bulk_commit.bulk);
        assert_eq!(
            (bulk_commit.inserted, bulk_commit.deleted, bulk_commit.quads),
            (tx_commit.inserted, tx_commit.deleted, tx_commit.quads)
        );
        assert_eq!(bulk_commit.quads, 5);
        assert_eq!(normalized_quads(&bulk), normalized_quads(&tx));

        // `CLEAR ALL` of a dataset whose default graph is empty leaves it unchanged
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        });
        let mut named = String::new();
        for i in 0..50 {
            named.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/p> \"{i}\" <http://ex.org/g> .\n"
            ));
        }
        store
            .load(&[Source::from_bytes(
                named.clone().into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let (deleted, r) = clear_commit(&store, "CLEAR ALL");
        assert_eq!(deleted, 50);
        assert!(r.committed && r.commit.bulk);
        assert!(!r.commit.default_graph);
        // and so does one whose empty default graph the request fills before clearing
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        });
        store
            .load(&[Source::from_bytes(
                named.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let mut fill = String::from("INSERT DATA {");
        for i in 0..20 {
            fill.push_str(&format!(" <http://ex.org/d{i}> <http://ex.org/p> {i} ."));
        }
        fill.push_str(" }");
        let (deleted, r) = clear_commit(&store, &format!("{fill} ; CLEAR ALL"));
        assert_eq!(deleted, 70);
        assert!(r.committed && r.commit.bulk);
        assert!(!r.commit.default_graph);
        assert_eq!(store.snapshot().len(), 0);
        // and a default graph with quads is marked changed
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        });
        clear_fixture(&store, "");
        let (_, r) = clear_commit(&store, "CLEAR ALL");
        assert!(r.committed && r.commit.bulk && r.commit.default_graph);
    }

    /// A preview of a large clear leaves a running compaction alone.
    #[test]
    fn a_large_clear_preview_leaves_an_active_compaction_alone() {
        use crate::sparql::QueryOptions;
        use crate::sparql::update::update_as;
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        // without the change log, a persistent store's large clear takes the bulk path
        let store = Store::open(
            &dir.path().join("ds"),
            StoreOptions {
                bulk_threshold: 10,
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();
        clear_fixture(&store, "");
        // a committed delta, so that the compaction has work
        clear_commit(
            &store,
            "INSERT DATA { <http://ex.org/x> <http://ex.org/p> 1 }",
        );
        let head = store.snapshot().commit;
        let ran = Arc::new(AtomicBool::new(false));
        store.set_failpoint(
            "compact-built",
            Some(Arc::new({
                let ran = Arc::clone(&ran);
                move |st: &Store| {
                    let dry = QueryOptions {
                        write: crate::guard::WriteOptions {
                            dry_run: Some(crate::preview::DryRun::default()),
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    match update_as(
                        st,
                        "CLEAR GRAPH <http://ex.org/g>",
                        &dry,
                        CommitKind::Update,
                    ) {
                        Err(Error::DryRun(p)) => {
                            let c = p.commit.expect("a clear that changes quads");
                            assert!(c.bulk);
                            assert_eq!(c.deleted, 200);
                        }
                        other => panic!("not a dry run: {:?}", other.map(|s| s.deleted)),
                    }
                    ran.store(true, Ordering::Release);
                }
            })),
        );
        let report = store.compact_with(&Default::default()).unwrap();
        store.set_failpoint("compact-built", None);
        assert!(ran.load(Ordering::Acquire));
        assert_eq!(report.abandoned, None, "{report:?}");
        assert_eq!(store.snapshot().commit, head);
        assert_eq!(store.snapshot().len(), 211);
    }

    #[test]
    fn bulk_limits_replacement_polls_within_32_merge_steps() {
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions::default());
        for i in 0..32 {
            spooler
                .push([
                    Id::bnode(i),
                    Id::new(crate::id::Tag::Vocab, 1),
                    Id::new(crate::id::Tag::Vocab, 2),
                    Id::DEFAULT_GRAPH,
                ])
                .unwrap();
        }
        let runs = spooler.finish().unwrap();
        let started = std::cell::Cell::new(false);
        let result = diff_staged_runs_checked(None, Some(&runs), &runs, || {
            if started.replace(true) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[test]
    fn bulk_limits_replacement_polls_overlapping_runs_before_deduplication() {
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: 16,
            max_merge_fan_in: 3,
            ..Default::default()
        });
        for _ in 0..2 {
            for i in 0..16 {
                spooler
                    .push([
                        Id::bnode(i),
                        Id::new(crate::id::Tag::Vocab, 1),
                        Id::new(crate::id::Tag::Vocab, 2),
                        Id::DEFAULT_GRAPH,
                    ])
                    .unwrap();
            }
        }
        let runs = spooler.finish().unwrap();
        assert_eq!(runs.run_count(), 2);
        assert_eq!(runs.exact_len(), None);
        let mut old = SortedQuadSpooler::new(QuadRunOptions::default());
        old.push([
            Id::bnode(0),
            Id::new(crate::id::Tag::Vocab, 1),
            Id::new(crate::id::Tag::Vocab, 2),
            Id::DEFAULT_GRAPH,
        ])
        .unwrap();
        let old = old.finish().unwrap();
        for old in [None, Some(&old)] {
            let started = std::cell::Cell::new(false);
            let result = diff_staged_runs_checked(old, None, &runs, || {
                if started.replace(true) {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            });
            assert!(matches!(result, Err(Error::Cancelled)));
            assert_eq!(runs.exact_len(), None);
        }
        assert_eq!(
            runs.iter_keys()
                .unwrap()
                .collect::<Result<Vec<_>>>()
                .unwrap()
                .len(),
            16
        );
    }

    /// Per-quad edits of a graph staged for bulk replacement cost a lookup each, and
    /// give the answers of a scan of the staged quads, repeats included.
    #[test]
    fn edits_of_a_graph_staged_for_bulk_replacement_use_an_index() {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        });
        let mut w = store.write();
        let g = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/g",
            )))
            .unwrap();
        let p = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/p",
            )))
            .unwrap();
        let s = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://ex.org/s",
            )))
            .unwrap();
        let q = |i: i64| [s, p, Id::from_i64(i).unwrap(), g];
        let other = [s, p, Id::from_i64(0).unwrap(), Id::DEFAULT_GRAPH];
        // a staged batch elsewhere, which the edits of `g` leave alone
        w.insert_bulk((0..20).map(|_| other).collect()).unwrap();
        // the replacement holds a repeat
        let mut staged: Vec<_> = (0..20).map(q).collect();
        staged.push(q(3));
        w.replace_graph_bulk(g, staged).unwrap();
        assert_eq!(w.staged_bulk_drop_graphs(), &[g]);
        assert!(w.contains(&q(3)).unwrap());
        assert!(w.delete(q(3)).unwrap(), "a repeat goes with its quad");
        assert!(!w.contains(&q(3)).unwrap());
        assert!(!w.delete(q(3)).unwrap());
        const N: i64 = 50_000;
        for i in 20..N {
            assert!(w.insert(q(i)).unwrap());
        }
        assert!(!w.insert(q(7)).unwrap());
        for i in (0..N).filter(|i| i % 3 == 0 && *i != 3) {
            assert!(w.delete(q(i)).unwrap(), "{i}");
        }
        assert!(w.insert(q(3)).unwrap());
        for i in 0..N {
            assert_eq!(w.contains(&q(i)).unwrap(), i % 3 != 0 || i == 3, "{i}");
        }
        let in_g: std::collections::BTreeSet<_> = w
            .staged_bulk_quads()
            .iter()
            .filter(|x| x[3] == g)
            .copied()
            .collect();
        assert_eq!(
            in_g.len(),
            w.staged_bulk_quads().iter().filter(|x| x[3] == g).count()
        );
        assert_eq!(in_g.len() as i64, N - (N + 2) / 3 + 1);
        // a later batch for the dropped graph joins the index on the next edit
        w.insert_bulk(vec![q(N), q(N)]).unwrap();
        assert!(w.contains(&q(N)).unwrap());
        assert!(w.delete(q(N)).unwrap());
        assert!(!w.contains(&q(N)).unwrap());
        let r = w.commit().unwrap();
        assert!(r.commit.bulk);
        // the rebuild gave the graph's new term a base-vocabulary id
        let snap = store.snapshot();
        let g = snap.lookup_iri("http://ex.org/g").unwrap();
        assert_eq!(
            snap.count(Perm::Gspo, &[g.0]).unwrap() as i64,
            N - (N + 2) / 3 + 1
        );
        assert_eq!(snap.count(Perm::Gspo, &[Id::DEFAULT_GRAPH.0]).unwrap(), 1);
    }

    #[test]
    fn effective_changes_reuse_delta_membership_and_probe_base_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let store = Store::open(&path, StoreOptions::default()).unwrap();
        let base_quad = quad("base", "p", "object");
        store
            .load(&[Source::from_bytes(
                format!("{base_quad} .\n").into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        // the base quad's terms move into the base vocabulary and the quad into the
        // physical base
        store.compact().unwrap();
        let mut w = store.write();
        let base = w.encode_quad(&base_quad, &mut Default::default()).unwrap();
        let added = w
            .encode_quad(&quad("added", "p", "object"), &mut Default::default())
            .unwrap();
        assert!(base.iter().all(|id| id.tag() != Tag::Delta));
        assert_eq!(added[0].tag(), Tag::Delta);
        assert!(w.delete(base).unwrap());
        assert!(w.insert(added).unwrap());
        w.commit().unwrap();
        drop(store);
        // Admission now starts from nonempty del/ins reconstructed by WAL replay.
        let store = Store::open(&path, StoreOptions::default()).unwrap();
        let held = store.snapshot();
        let mut w = store.write();
        let sequence = [
            (base, false, false, 0),
            (base, true, true, 0),
            (base, true, false, 1),
            (base, false, true, 1),
            // a quad of a delta-vocabulary term is never in the physical base
            (added, true, false, 0),
            (added, false, true, 0),
            (added, false, false, 0),
            (added, true, true, 0),
        ];
        let mut expected = std::collections::BTreeSet::from([added]);
        for (q, insert, changed, probes) in sequence {
            WRITE_BASE_PROBES.with(|n| n.set(0));
            assert_eq!(
                if insert { w.insert(q) } else { w.delete(q) }.unwrap(),
                changed
            );
            assert_eq!(WRITE_BASE_PROBES.with(|n| n.get()), probes);
            if insert {
                expected.insert(q);
            } else {
                expected.remove(&q);
            }
            let view = w.view();
            for p in Perm::ALL {
                let actual: std::collections::BTreeSet<_> = view
                    .scan_keys(p, &[])
                    .unwrap()
                    .iter()
                    .map(|k| p.to_quad(k))
                    .collect();
                assert_eq!(actual, expected, "{p:?}");
            }
        }
        assert!(!w.commit().unwrap().committed, "all changes cancel");
        assert_eq!(store.snapshot().commit, held.commit);
        for p in Perm::ALL {
            assert_eq!(
                held.scan_keys(p, &[]).unwrap(),
                store.snapshot().scan_keys(p, &[]).unwrap()
            );
        }
    }

    const TTL: &str = r#"
@prefix ex: <http://ex.org/> .
ex:a ex:p 1, 2, 3 . ex:b ex:p 2 . ex:c ex:q "hello"@en .
"#;

    fn src() -> Source {
        Source::from_bytes(TTL.as_bytes().to_vec(), RdfFormat::Turtle, None)
    }

    /// `<http://ex.org/s> <http://ex.org/p> <http://ex.org/o>` in the default graph.
    fn quad(s: &str, p: &str, o: &str) -> Quad {
        let n = |x: &str| NamedNode::new_unchecked(format!("http://ex.org/{x}"));
        Quad::new(n(s), n(p), n(o), GraphName::DefaultGraph)
    }

    #[test]
    fn commits_keep_the_disk_reserve_and_the_memory_limit() {
        let many = |n: usize| {
            let mut nt = String::new();
            for i in 0..n {
                nt.push_str(&format!(
                    "<http://ex.org/s{i}> <http://ex.org/p> \"{i}\" .\n"
                ));
            }
            Source::from_bytes(nt.into_bytes(), RdfFormat::NTriples, None)
        };
        let full = |e: Error| assert!(matches!(e, Error::StorageFull(_)), "{e}");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        Store::open(&root, StoreOptions::default())
            .unwrap()
            .load(&[src()])
            .unwrap();
        // a reserve no disk has: small commits, rebuilds and compaction are refused
        let opts = StoreOptions {
            min_free_disk_bytes: Some(u64::MAX / 2),
            ..Default::default()
        };
        let store = Store::open(&root, opts).unwrap();
        let head = store.head_commit().seq;
        let entries = || std::fs::read_dir(&root).unwrap().count();
        let before = entries();
        full(store.load(&[many(10)]).unwrap_err());
        full(store.load(&[many(300_000)]).unwrap_err());
        full(store.compact().unwrap_err());
        assert_eq!(store.head_commit().seq, head);
        assert_eq!(store.snapshot().len(), 5);
        assert_eq!(entries(), before, "no unfinished generation is left behind");
        drop(store);
        // a reserve the disk keeps
        let opts = StoreOptions {
            min_free_disk_bytes: Some(1),
            ..Default::default()
        };
        Store::open(&root, opts).unwrap().load(&[many(10)]).unwrap();

        // in memory: growth past the limit is refused, whichever path the write takes
        let opts = StoreOptions {
            max_memory_bytes: Some(64 << 10),
            ..Default::default()
        };
        let mem = Store::in_memory(opts.clone());
        full(mem.load(&[many(20_000)]).unwrap_err());
        assert!(mem.snapshot().is_empty());
        mem.load(&[many(10)]).unwrap();
        full(mem.load(&[many(5_000)]).unwrap_err());
        assert_eq!(mem.snapshot().len(), 10);
        // shrinking is always allowed
        let mut t = mem.write();
        let k = mem.snapshot().scan_keys(Perm::Spo, &[]).unwrap()[0];
        assert!(t.delete(Perm::Spo.to_quad(&k)).unwrap());
        t.commit().unwrap();
        assert_eq!(mem.snapshot().len(), 9);
    }

    #[test]
    fn a_write_that_will_not_wait_fails_while_the_writer_lock_is_held() {
        use crate::guard::WriteOptions;
        let store = Store::in_memory(Default::default());
        let now = WriteOptions {
            no_wait: true,
            ..Default::default()
        };
        let held = store.write();
        let e = store
            .try_write_with(CommitKind::Update, now.clone())
            .map(|_| ())
            .unwrap_err();
        assert!(matches!(e, Error::WriterBusy), "{e}");
        drop(held);
        let mut t = store.try_write_with(CommitKind::Update, now).unwrap();
        let q = t
            .encode_quad(&quad("x", "p", "y"), &mut Default::default())
            .unwrap();
        assert!(t.insert(q).unwrap());
        assert!(t.commit().unwrap().committed);
    }

    /// Commits sync the delta vocabulary only when they added terms to it; terms of
    /// every kind of commit are there after a reopen.
    #[test]
    fn delta_terms_survive_reopen_whether_or_not_a_commit_added_any() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let store = Store::open(&root, Default::default()).unwrap();
        store.load(&[src()]).unwrap();
        let commit = |store: &Store, s: &str, o: &str, insert: bool| {
            let mut t = store.write();
            let q = t
                .encode_quad(&quad(s, "p", o), &mut Default::default())
                .unwrap();
            if insert {
                assert!(t.insert(q).unwrap());
            } else {
                assert!(t.delete(q).unwrap());
            }
            t.commit().unwrap();
        };
        // new terms, then the same terms again (nothing new to sync), then new ones
        commit(&store, "n1", "o1", true);
        commit(&store, "n1", "o1", false);
        commit(&store, "n1", "o1", true);
        commit(&store, "n2", "o2", true);
        let head = store.head_commit().seq;
        drop(store);
        let store = Store::open(&root, Default::default()).unwrap();
        assert_eq!(store.head_commit().seq, head);
        let snap = store.snapshot();
        let mut found = Vec::new();
        snap.for_each_quad(|q| {
            if let Some(t) = snap.quad_to_terms(q) {
                found.push(t.to_string());
            }
            Ok(())
        })
        .unwrap();
        for s in ["n1", "n2"] {
            assert!(
                found
                    .iter()
                    .any(|t| t.contains(&format!("http://ex.org/{s}>"))),
                "{s} after reopen: {found:?}"
            );
        }
    }

    #[test]
    fn vocabulary_worker_is_lazy_reused_and_generation_safe() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        let vocab_thread = |s: &Store| s.group.as_ref().unwrap().vocab.lock().thread_id();
        store.load_base(&[src()]).unwrap();
        assert!(vocab_thread(&store).is_none());
        let commit = |s: &str, o: &str| {
            let mut t = store.write();
            let q = t
                .encode_quad(&quad(s, "p", o), &mut Default::default())
                .unwrap();
            t.insert(q).unwrap();
            t.commit().unwrap()
        };
        // Terms in the bulk-built base do not create the worker.
        let mut t = store.write();
        let q = t
            .encode_quad(&quad("a", "p", "b"), &mut Default::default())
            .unwrap();
        t.insert(q).unwrap();
        t.commit().unwrap();
        assert!(vocab_thread(&store).is_none());
        commit("fresh1", "fresh-object1");
        let id = vocab_thread(&store).unwrap();
        commit("fresh2", "fresh-object2");
        assert_eq!(vocab_thread(&store), Some(id));
        store.compact().unwrap();
        commit("fresh3", "fresh-object3");
        assert_eq!(vocab_thread(&store), Some(id));
        let head = store.snapshot().commit;
        let len = store.snapshot().len();
        drop(store);
        let reopened = Store::open(dir.path(), Default::default()).unwrap();
        assert_eq!(reopened.snapshot().commit, head);
        assert_eq!(reopened.snapshot().len(), len);
        assert!(vocab_thread(&reopened).is_none());
    }

    #[test]
    fn vocabulary_worker_spawn_failure_keeps_commits_durable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        store.group.as_ref().unwrap().vocab.lock().fail_spawn = true;
        let mut txn = store.write();
        let q = txn
            .encode_quad(&quad("s", "p", "o"), &mut Default::default())
            .unwrap();
        txn.insert(q).unwrap();
        let receipt = txn.commit().unwrap();
        assert!(
            store
                .group
                .as_ref()
                .unwrap()
                .vocab
                .lock()
                .thread_id()
                .is_none()
        );
        drop(store);
        let store = Store::open(dir.path(), Default::default()).unwrap();
        assert_eq!(store.snapshot().commit, receipt.commit.seq);
        assert_eq!(store.snapshot().len(), 1);
    }

    #[test]
    fn a_failed_sync_of_new_terms_fails_the_commit_and_stops_writes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let store = Store::open(&root, Default::default()).unwrap();
        store.load(&[src()]).unwrap();
        let insert = |store: &Store, s: &str| {
            let mut t = store.write();
            let q = t.encode_quad(&quad(s, "p", "o"), &mut Default::default())?;
            assert!(t.insert(q)?);
            t.commit()
        };
        let head = insert(&store, "n1").unwrap().commit.seq;
        let len = store.snapshot().len();
        store.snapshot().generation.dvocab.fail_next_sync();
        // the WAL records are written and synced, the terms' sync fails
        assert!(insert(&store, "n2").is_err());
        // nothing was published, and no further write is accepted: the outcome of the
        // failed commit is known only after the next open, as for a failed WAL sync
        assert_eq!(store.head_commit().seq, head);
        assert_eq!(store.snapshot().len(), len);
        assert!(matches!(insert(&store, "n3"), Err(Error::Poisoned)));
        drop(store);
        // the terms reached the file (only their sync failed): the commit is there
        let store = Store::open(&root, Default::default()).unwrap();
        assert_eq!(store.head_commit().seq, head + 1);
        assert_eq!(insert(&store, "n3").unwrap().commit.seq, head + 2);
    }

    #[test]
    fn a_commit_kept_after_a_failed_sync_keeps_its_message_and_digest() {
        // The ordinary path: the annotation is synced before the WAL records, then the
        // commit's sync fails after its records reached the file. The commit comes back at
        // the next open, and so must its message and its change digest, or the digest
        // chain has a hole and the next commit hashes against a zero parent.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let opts = StoreOptions {
            commit_digests: true,
            group_commit: false,
            ..Default::default()
        };
        let store = Store::open(&root, opts.clone()).unwrap();
        let insert = |store: &Store, s: &str| {
            let o = crate::guard::WriteOptions {
                message: Some(format!("add {s}").into()),
                ..Default::default()
            };
            let mut t = store.write_with(CommitKind::Update, o);
            let q = t.encode_quad(&quad(s, "p", "o"), &mut Default::default())?;
            assert!(t.insert(q)?);
            t.commit()
        };
        let head = insert(&store, "n1").unwrap().commit.seq;
        store.snapshot().generation.dvocab.fail_next_sync();
        assert!(insert(&store, "n2").is_err());
        assert!(matches!(insert(&store, "n3"), Err(Error::Poisoned)));
        drop(store);
        let store = Store::open(&root, opts).unwrap();
        let kept = store.head_commit();
        assert_eq!(kept.seq, head + 1, "the failed commit's records survived");
        let a = store.annotation(kept.seq).unwrap_or_default();
        assert_eq!(a.message.as_deref(), Some("add n2"));
        let parent = a
            .digest
            .expect("the recovered commit has its change digest");
        let r = insert(&store, "n3").unwrap();
        let line = "<http://ex.org/n3> <http://ex.org/p> <http://ex.org/o> .".to_string();
        let want = crate::annotations::change_digest(
            store.dataset_id(),
            &r.commit,
            Some(&parent),
            vec![],
            vec![line],
        );
        assert_eq!(r.annotation.digest, Some(want), "the chain has no hole");
    }

    #[test]
    fn deferred_bulk_change_log_creates_only_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let opts = StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        };
        let store = Store::open(&root, opts.clone()).unwrap();
        let log = store.change_log().unwrap();
        log.set_background(false);
        store.load(&[src()]).unwrap();
        let entries = || {
            std::fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let generations = |entries: &std::collections::BTreeSet<std::ffi::OsString>| {
            entries
                .iter()
                .filter(|name| name.to_string_lossy().starts_with("gen-"))
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = entries();
        assert!(!before.contains(std::ffi::OsStr::new("changes")));
        assert_eq!(log.last(), None, "the successful record is still queued");
        let current = std::fs::read(root.join("CURRENT")).unwrap();
        let head = store.head_commit().seq;
        let data = store.snapshot().scan_keys(Perm::Spo, &[]).unwrap();
        store.flush_change_log().unwrap();
        let after = entries();
        let mut expected = before.clone();
        expected.insert("changes".into());
        assert_eq!(
            after, expected,
            "only the completed load's deferred log creates an entry"
        );
        assert_eq!(generations(&after), generations(&before));
        assert_eq!(std::fs::read(root.join("CURRENT")).unwrap(), current);
        assert_eq!(store.head_commit().seq, head);
        assert_eq!(store.snapshot().scan_keys(Perm::Spo, &[]).unwrap(), data);
        assert_eq!(log.last(), Some(head));
        drop(store);
        let reopened = Store::open(&root, opts).unwrap();
        assert_eq!(reopened.head_commit().seq, head);
        assert_eq!(std::fs::read(root.join("CURRENT")).unwrap(), current);
        assert_eq!(reopened.snapshot().scan_keys(Perm::Spo, &[]).unwrap(), data);
    }

    #[test]
    fn cancelled_and_timed_out_writes_publish_nothing() {
        use crate::guard::WriteOptions;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        // every load a rebuild, so the bulk path is covered too
        let bulk = StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        };
        let store = Store::open(&root, bulk).unwrap();
        store.load(&[src()]).unwrap();
        // The completed setup load queues its change log. Drain that legitimate
        // root-directory write before attributing any new entry to cancellation.
        store.flush_change_log().unwrap();
        let current = std::fs::read(root.join("CURRENT")).unwrap();
        let data = store.snapshot().scan_keys(Perm::Spo, &[]).unwrap();
        let head = store.head_commit().seq;
        let gens = || std::fs::read_dir(&root).unwrap().count();
        let before = gens();
        let cancelled = WriteOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        };
        let late = WriteOptions {
            deadline: Some(std::time::Instant::now()),
            ..Default::default()
        };
        let more = || {
            Source::from_bytes(
                b"<http://ex.org/x> <http://ex.org/p> \"9\" .".to_vec(),
                RdfFormat::NTriples,
                None,
            )
        };
        for o in [&cancelled, &late] {
            let e = store.load_with(&[more()], CommitKind::Load, o).unwrap_err();
            assert!(matches!(e, Error::Cancelled | Error::Timeout), "{e}");
            let e = store
                .replace_with(ReplaceTarget::All, &[more()], CommitKind::GspPut, o)
                .unwrap_err();
            assert!(matches!(e, Error::Cancelled | Error::Timeout), "{e}");
        }
        assert_eq!(store.head_commit().seq, head);
        assert_eq!(std::fs::read(root.join("CURRENT")).unwrap(), current);
        assert_eq!(store.snapshot().scan_keys(Perm::Spo, &[]).unwrap(), data);
        assert_eq!(
            gens(),
            before,
            "an interrupted rebuild leaves no generation"
        );
        drop(store);

        // the transactional path, and the wait for the writer lock
        let store = Arc::new(Store::open(&root, StoreOptions::default()).unwrap());
        let e = store
            .load_with(&[more()], CommitKind::Load, &cancelled)
            .unwrap_err();
        assert!(matches!(e, Error::Cancelled), "{e}");
        let (held, release) = (
            Arc::new(std::sync::Barrier::new(2)),
            Arc::new(std::sync::Barrier::new(2)),
        );
        let holder = std::thread::spawn({
            let (store, held, release) = (store.clone(), held.clone(), release.clone());
            move || {
                let _txn = store.write();
                held.wait();
                release.wait();
            }
        });
        held.wait();
        let o = WriteOptions {
            deadline: Some(std::time::Instant::now() + std::time::Duration::from_millis(50)),
            ..Default::default()
        };
        assert!(matches!(
            store.try_write_with(CommitKind::Update, o).err(),
            Some(Error::Timeout)
        ));
        release.wait();
        holder.join().unwrap();
        assert_eq!(store.head_commit().seq, head);
        assert_eq!(store.snapshot().len(), 5);
    }

    #[test]
    fn persistent_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        {
            let store = Store::open(&root, StoreOptions::default()).unwrap();
            assert!(store.snapshot().is_empty());
            store.load_base(&[src()]).unwrap();
            assert_eq!(store.snapshot().len(), 5);
            // update: insert + delete
            let s0 = store.snapshot();
            let mut t = store.write();
            let a = t
                .intern(&Term::NamedNode(named("http://ex.org/a")))
                .unwrap();
            let p = t
                .intern(&Term::NamedNode(named("http://ex.org/p")))
                .unwrap();
            let z = t
                .intern(&Term::NamedNode(named("http://ex.org/new")))
                .unwrap();
            assert_eq!(z.tag(), Tag::Delta);
            assert!(t.insert([a, p, z, Id::DEFAULT_GRAPH]).unwrap());
            assert!(
                t.delete([a, p, Id::from_i64(1).unwrap(), Id::DEFAULT_GRAPH])
                    .unwrap()
            );
            assert!(
                !t.delete([a, p, Id::from_i64(99).unwrap(), Id::DEFAULT_GRAPH])
                    .unwrap()
            );
            t.commit().unwrap();
            // old snapshot unaffected (MVCC)
            assert_eq!(s0.len(), 5);
            let s = store.snapshot();
            assert_eq!(s.len(), 5);
            let rows = s.scan_keys(Perm::Spo, &[a.0, p.0]).unwrap();
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().any(|k| k[2] == z.0));
            assert_eq!(s.count(Perm::Pso, &[p.0]).unwrap(), 4);
        }
        // reopen: WAL replay
        let store = Store::open(&root, StoreOptions::default()).unwrap();
        let s = store.snapshot();
        assert_eq!(s.len(), 5);
        let p = s.lookup_iri("http://ex.org/p").unwrap();
        assert_eq!(s.count(Perm::Pso, &[p.0]).unwrap(), 4);
        assert!(s.lookup_iri("http://ex.org/new").is_some());
        // compact merges delta
        store.compact().unwrap();
        let s = store.snapshot();
        assert!(s.delta.is_empty());
        assert_eq!(s.len(), 5);
        assert_eq!(s.generation.name, "gen-0003");
        let new = s.lookup_iri("http://ex.org/new").unwrap();
        assert_eq!(new.tag(), Tag::Vocab);
        drop(s);
        drop(store);
        let store = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(store.snapshot().len(), 5);
        assert!(store.prefixes().contains_key("ex"));
    }

    #[test]
    fn bulk_load_retries_after_failed_bulk_switch() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        fail_bulk_switch(&store, dir.path());
        assert_eq!(store.load_base(&[src()]).unwrap(), 5);
        assert_eq!(store.snapshot().len(), 5);
        assert_eq!(validate_current_generation(dir.path()).unwrap(), "gen-0002");
    }

    #[test]
    fn compaction_retries_after_failed_bulk_switch() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        fail_bulk_switch(&store, dir.path());
        store.compact().unwrap();
        assert!(store.snapshot().is_empty());
        assert_eq!(validate_current_generation(dir.path()).unwrap(), "gen-0002");
    }

    fn fail_bulk_switch(store: &Store, root: &Path) {
        // An empty head takes the direct bulk path. The blocker is encountered
        // at the switch, after the candidate and its commit record are ready.
        let blocker = root.join("CURRENT.tmp");
        std::fs::create_dir(&blocker).unwrap();
        let err = store.load_base(&[src()]).unwrap_err();
        assert!(
            matches!(&err, Error::Io(e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{err}"
        );
        std::fs::remove_dir(blocker).unwrap();
        assert!(store.snapshot().is_empty());
    }

    #[test]
    fn failed_bulk_switch_keeps_candidate_when_current_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        // After the switch error the writer cannot verify which generation
        // is published. Recovery must still have both candidates.
        std::fs::rename(dir.path().join("CURRENT"), dir.path().join("saved")).unwrap();
        fail_bulk_switch(&store, dir.path());
        assert!(store.writer.lock().poisoned);
        for name in ["gen-0001", "gen-0002"] {
            assert!(dir.path().join(name).join("commit.json").is_file());
        }
    }

    #[test]
    fn bulk_insert_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 10,
            ..Default::default()
        };
        let store = Store::open(&dir.path().join("db"), opts.clone()).unwrap();
        store.load(&[src()]).unwrap();
        let mut t = store.write();
        let p = t
            .intern(&Term::NamedNode(named("http://ex.org/bulk")))
            .unwrap();
        let quads: Vec<[Id; 4]> = (0..100)
            .map(|i| {
                [
                    Id::bnode(1000 + i),
                    p,
                    Id::from_i64(i as i64).unwrap(),
                    Id::DEFAULT_GRAPH,
                ]
            })
            .collect();
        t.insert_bulk(quads).unwrap();
        let a = t
            .intern(&Term::NamedNode(named("http://ex.org/a")))
            .unwrap();
        let q = t
            .intern(&Term::NamedNode(named("http://ex.org/p")))
            .unwrap();
        t.delete([a, q, Id::from_i64(1).unwrap(), Id::DEFAULT_GRAPH])
            .unwrap();
        t.commit().unwrap();
        let s = store.snapshot();
        assert_eq!(s.len(), 5 + 100 - 1);
        assert!(s.delta.is_empty());
        let p = s.lookup_iri("http://ex.org/bulk").unwrap();
        assert_eq!(p.tag(), Tag::Vocab);
        assert_eq!(s.count(Perm::Pso, &[p.0]).unwrap(), 100);
        drop(s);
        drop(store);
        let store = Store::open(&dir.path().join("db"), opts).unwrap();
        assert_eq!(store.snapshot().len(), 104);
    }

    #[test]
    fn scans_merge_the_delta_into_base_blocks() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        // several blocks per permutation, some quads in a named graph
        let mut nt = String::new();
        for i in 0..90_000u64 {
            let g = if i % 13 == 0 {
                " <http://ex.org/g>"
            } else {
                ""
            };
            nt.push_str(&format!(
                "<http://ex.org/s{}> <http://ex.org/p{}> <http://ex.org/o{}>{g} .\n",
                i % 5000,
                i % 7,
                (i * 31) % 9973
            ));
        }
        let store = Store::in_memory(StoreOptions::default());
        store
            .load_base(&[Source::from_bytes(nt.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        assert!(store.snapshot().perm(Perm::Spo).blocks.len() > 2);
        let mut model: std::collections::BTreeSet<[Id; 4]> = Default::default();
        store
            .snapshot()
            .for_each_quad(|q| {
                model.insert(*q);
                Ok(())
            })
            .unwrap();
        let quads: Vec<[Id; 4]> = model.iter().copied().collect();
        let pick = |r: u64| quads[r as usize % quads.len()];
        // deletes, inserts of new combinations of terms (clustered and spread out),
        // re-inserts of deleted quads, over a few commits
        let mut deleted = Vec::new();
        for _ in 0..4 {
            let mut t = store.write();
            for _ in 0..300 {
                match next() % 4 {
                    0 | 1 => {
                        let q = pick(next());
                        t.delete(q).unwrap();
                        model.remove(&q);
                        deleted.push(q);
                    }
                    2 => {
                        let (a, b, c) = (pick(next()), pick(next()), pick(next()));
                        let q = [a[0], b[1], c[2], pick(next())[3]];
                        t.insert(q).unwrap();
                        model.insert(q);
                    }
                    _ if !deleted.is_empty() => {
                        let q = deleted[next() as usize % deleted.len()];
                        t.insert(q).unwrap();
                        model.insert(q);
                    }
                    _ => {}
                }
            }
            t.commit().unwrap();
        }
        let snap = store.snapshot();
        for perm in Perm::ALL {
            let keys: Vec<Key> = model.iter().map(|q| perm.to_key(q)).collect();
            let mut keys = keys;
            keys.sort_unstable();
            let some = |r: u64| keys[r as usize % keys.len()];
            let mut ranges = vec![([0; 4], [u64::MAX; 4])];
            for _ in 0..6 {
                let k = some(next());
                ranges.push((pad(&k[..1], 0), pad(&k[..1], u64::MAX)));
                let (a, b) = (some(next()), some(next()));
                ranges.push((a.min(b), a.max(b)));
            }
            for (lo, hi) in ranges {
                for mask in [crate::index::ALL_COLS, 0b0001, 0b0110, 0b1000] {
                    let want: Vec<Vec<u64>> = keys
                        .iter()
                        .filter(|k| **k >= lo && **k <= hi)
                        .map(|k| {
                            (0..4)
                                .filter(|c| mask & (1 << c) != 0)
                                .map(|c| k[c])
                                .collect()
                        })
                        .collect();
                    let mut got: Vec<Vec<u64>> = Vec::new();
                    snap.scan_between_cols(perm, lo, hi, mask, |c| {
                        match c {
                            Chunk::Block(b, s, e) => got.extend((s..e).map(|i| {
                                (0..4)
                                    .filter(|c| mask & (1 << c) != 0)
                                    .map(|c| b.cols[c][i])
                                    .collect()
                            })),
                            Chunk::Row(k) => got.push(
                                (0..4)
                                    .filter(|c| mask & (1 << c) != 0)
                                    .map(|c| k[c])
                                    .collect(),
                            ),
                        }
                        Ok(true)
                    })
                    .unwrap();
                    assert_eq!(got, want, "{perm:?} {lo:?}..={hi:?} mask {mask:b}");
                }
                let n = keys.iter().filter(|k| **k >= lo && **k <= hi).count() as u64;
                assert_eq!(snap.count_between(perm, lo, hi).unwrap(), n);
            }
        }
    }

    /// The delta's per-predicate statistics, kept up by each write, against the same
    /// worked out from its keys: after inserts, removals of inserted quads, deletions
    /// of base quads and re-inserts, and in a triple-level access view.
    #[test]
    fn delta_statistics_follow_the_writes() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut nt = String::new();
        for i in 0..3_000u64 {
            nt.push_str(&format!(
                "<http://ex.org/s{}> <http://ex.org/p{}> <http://ex.org/o{}> .\n",
                i % 300,
                i % 5,
                i % 70
            ));
        }
        let store = Store::in_memory(StoreOptions::default());
        store
            .load_base(&[Source::from_bytes(nt.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        let mut base: Vec<[Id; 4]> = Vec::new();
        store
            .snapshot()
            .for_each_quad(|q| {
                base.push(*q);
                Ok(())
            })
            .unwrap();
        let pick = |r: u64| base[r as usize % base.len()];
        let mut inserted: Vec<[Id; 4]> = Vec::new();
        for _ in 0..6 {
            let mut t = store.write();
            for _ in 0..400 {
                match next() % 5 {
                    // new quads from few terms, so subjects and objects repeat
                    0 | 1 => {
                        let (a, b, c) = (pick(next()), pick(next()), pick(next()));
                        let q = [a[0], b[1], c[2], a[3]];
                        t.insert(q).unwrap();
                        inserted.push(q);
                    }
                    2 if !inserted.is_empty() => {
                        let q = inserted.swap_remove(next() as usize % inserted.len());
                        t.delete(q).unwrap();
                    }
                    3 => {
                        t.delete(pick(next())).unwrap();
                    }
                    _ => {
                        t.insert(pick(next())).unwrap();
                    }
                }
            }
            t.commit().unwrap();
            let snap = store.snapshot();
            assert!(snap.delta.inserts() > 0);
            assert!(snap.delta.predicates_consistent());
            for (p, d) in snap.delta.predicates_from_keys() {
                let base = snap.generation.stats.predicate(p).map_or(0, |b| b.count);
                assert_eq!(snap.predicate_stat(p).unwrap().count, base + d.count);
            }
        }
        // an access view hides some inserted quads and some base quads
        let snap = store.snapshot();
        let mut hidden: Vec<Key> = snap.delta.ins[Perm::Spo.index()]
            .iter()
            .step_by(3)
            .copied()
            .collect();
        hidden.extend(base.iter().step_by(7).map(|q| Perm::Spo.to_key(q)));
        hidden.sort_unstable();
        hidden.dedup();
        hidden.retain(|k| snap.contains(&Perm::Spo.to_quad(k)).unwrap());
        let view = crate::access::triples::apply(&snap, hidden, "test".into());
        assert!(view.delta.inserts() < snap.delta.inserts());
        assert!(view.delta.predicates_consistent());
    }

    #[test]
    fn predicate_stats_include_delta() {
        let store = Store::in_memory(StoreOptions::default());
        store.load_base(&[src()]).unwrap();
        let mut t = store.write();
        let p = t
            .intern(&Term::NamedNode(named("http://ex.org/new")))
            .unwrap();
        let old_p = t
            .intern(&Term::NamedNode(named("http://ex.org/p")))
            .unwrap();
        for i in 0..100 {
            let s = Id::bnode(10_000 + i % 10);
            t.insert([s, p, Id::from_i64(i as i64).unwrap(), Id::DEFAULT_GRAPH])
                .unwrap();
        }
        t.insert([
            Id::bnode(20_000),
            old_p,
            Id::from_i64(7).unwrap(),
            Id::DEFAULT_GRAPH,
        ])
        .unwrap();
        t.commit().unwrap();
        let s = store.snapshot();
        let ps = s.predicate_stat(p.0).unwrap();
        assert_eq!(
            (ps.count, ps.distinct_subjects, ps.distinct_objects),
            (100, 10, 100)
        );
        // base statistics combined with the delta
        let ps = s.predicate_stat(old_p.0).unwrap();
        assert_eq!(ps.count, 5);
        assert_eq!(ps.distinct_subjects, 3);
    }

    #[test]
    fn predicate_counts_from_statistics_match_exact_counts() {
        let store = Store::in_memory(StoreOptions::default());
        store.load_base(&[src()]).unwrap();
        let named = |t: &str| Term::NamedNode(named(&format!("http://ex.org/{t}")));
        let mut t = store.write();
        let (a, p, q, new) = (
            t.intern(&named("a")).unwrap(),
            t.intern(&named("p")).unwrap(),
            t.intern(&named("q")).unwrap(),
            t.intern(&named("new")).unwrap(),
        );
        for i in 0..40 {
            t.insert([
                Id::bnode(i % 4),
                new,
                Id::from_i64(i as i64).unwrap(),
                Id::DEFAULT_GRAPH,
            ])
            .unwrap();
        }
        t.insert([Id::bnode(9), p, Id::from_i64(9).unwrap(), Id::DEFAULT_GRAPH])
            .unwrap();
        assert!(
            t.delete([a, p, Id::from_i64(1).unwrap(), Id::DEFAULT_GRAPH])
                .unwrap()
        );
        t.commit().unwrap();
        let snap = store.snapshot();
        assert!(!snap.generation.stats.predicates.is_empty());
        let unknown = Id::bnode(77_777).0;
        for perm in [Perm::Pso, Perm::Pos] {
            for pid in [p.0, q.0, new.0, unknown] {
                assert_eq!(
                    snap.predicate_count(perm, &[pid]),
                    Some(snap.count(perm, &[pid]).unwrap()),
                    "{perm:?} {pid}"
                );
            }
        }
        assert_eq!(snap.predicate_count(Perm::Pso, &[p.0]), Some(4));
        assert_eq!(snap.predicate_count(Perm::Pso, &[new.0]), Some(40));
        // only a prefix of the predicate alone is answered from the statistics
        assert_eq!(snap.predicate_count(Perm::Pso, &[p.0, a.0]), None);
        assert_eq!(snap.predicate_count(Perm::Spo, &[a.0]), None);
        assert_eq!(snap.predicate_count(Perm::Pso, &[]), None);
    }

    #[test]
    fn predicate_counts_need_statistics_of_the_same_base() {
        let store = Store::in_memory(StoreOptions::default());
        store.load_base(&[src()]).unwrap();
        let mut snap = (*store.snapshot()).clone();
        drop(store);
        let p = snap.generation.stats.predicates[0].p;
        assert!(snap.predicate_count(Perm::Pso, &[p]).is_some());
        let g = Arc::get_mut(&mut snap.generation).expect("owned generation");
        g.stats.quads += 1;
        assert_eq!(snap.predicate_count(Perm::Pso, &[p]), None);
        Arc::get_mut(&mut snap.generation).unwrap().stats = Default::default();
        assert_eq!(snap.predicate_count(Perm::Pos, &[p]), None);
    }

    #[test]
    fn database_directory_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let a = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let err = Store::open(dir.path(), StoreOptions::default())
            .err()
            .unwrap();
        assert!(matches!(err, Error::Locked { .. }), "{err}");
        drop(a);
        Store::open(dir.path(), StoreOptions::default()).unwrap();
    }

    #[test]
    fn checked_graph_ids_stream_order_and_preserve_callback_errors() {
        let store = Store::in_memory(StoreOptions::default());
        store.load(&[Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> . <urn:g1> { <urn:s> <urn:p> <urn:o> . } <urn:g2> { <urn:s> <urn:p> <urn:o> . }".to_vec(),
            RdfFormat::TriG, None,
        )]).unwrap();
        let snap = store.snapshot();
        let mut found = Vec::new();
        snap.for_each_graph_id_checked(
            || Ok(()),
            |id| {
                found.push(id);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(found, snap.graph_ids().unwrap());
        assert_eq!(found.len(), 2);
        let mut callbacks = 0;
        let stopped = snap.for_each_graph_id_checked(
            || Ok(()),
            |_| {
                callbacks += 1;
                Err(Error::Cancelled)
            },
        );
        assert!(matches!(stopped, Err(Error::Cancelled)));
        assert_eq!(callbacks, 1);
        let denied = snap.for_each_graph_id_checked(
            || Err(Error::Timeout),
            |_| panic!("control failure must precede a graph callback"),
        );
        assert!(matches!(denied, Err(Error::Timeout)));
    }

    #[test]
    fn checked_graph_ids_poll_deleted_base_rows() {
        use std::fmt::Write as _;
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        let mut data = String::new();
        for i in 0..4096 {
            writeln!(data, "<urn:s:{i}> <urn:p> <urn:o> <urn:g> .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let before = store.snapshot();
        let graph = before.lookup_iri("urn:g").unwrap();
        assert_eq!(before.graph_ids().unwrap(), vec![graph]);
        assert_eq!(before.delta.inserts(), 0);
        let mut write = store.write();
        for key in before.scan_keys(Perm::Gspo, &[graph.0]).unwrap() {
            assert!(write.delete(Perm::Gspo.to_quad(&key)).unwrap());
        }
        write.commit().unwrap();
        let tombstones = store.snapshot();
        assert_eq!(tombstones.delta.deletes(), 4096);
        assert!(tombstones.graph_ids().unwrap().is_empty());
        let checks = std::cell::Cell::new(0);
        let mut delivered = 0;
        let result = tombstones.for_each_graph_id_checked(
            || {
                checks.set(checks.get() + 1);
                if checks.get() > 8 {
                    Err(Error::Timeout)
                } else {
                    Ok(())
                }
            },
            |_| {
                delivered += 1;
                Ok(())
            },
        );
        assert_eq!(delivered, 0);
        assert!(
            matches!(result, Err(Error::Timeout)),
            "checked graph discovery completed after only {} control checkpoints: {result:?}",
            checks.get()
        );
    }

    #[test]
    fn prepared_graph_ids_seek_past_live_prefixes_and_poll_deleted_prefixes() {
        use crate::access::Preparation;
        use crate::task::{Cancel, Control, Progress};
        use std::fmt::Write as _;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        let mut data = String::from("<urn:s> <urn:p> <urn:o> .\n");
        for graph in ["urn:alive", "urn:removed"] {
            for i in 0..(crate::index::SEG_ROWS * 4) {
                writeln!(data, "<urn:s:{i}> <urn:p> <urn:o> <{graph}> .").unwrap();
            }
        }
        data.push_str("<urn:s> <urn:p> <urn:o> _:graph .\n");
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let before = store.snapshot();
        assert_eq!(before.delta.inserts(), 0);
        let (alive, removed) = (
            before.lookup_iri("urn:alive").unwrap(),
            before.lookup_iri("urn:removed").unwrap(),
        );
        let progress = Arc::new(AtomicUsize::new(0));
        let scans = progress.clone();
        let cancel = Cancel::new();
        let stop = cancel.clone();
        let preparation = Preparation::new(
            Control {
                cancel,
                progress: Progress::new(move |_, phase| {
                    if phase == "scanning permission rows" {
                        scans.fetch_add(1, Ordering::Relaxed);
                        stop.cancel();
                    }
                }),
                deadline: None,
            },
            2 << 20,
        )
        .unwrap();
        let mut ids = Vec::new();
        before
            .scan_graph_ids_prepared(&preparation, |id| {
                ids.push(id);
                Ok(())
            })
            .unwrap();
        let expected = |snap: &Snapshot| {
            let mut ids = snap.graph_ids().unwrap();
            ids.push(Id::DEFAULT_GRAPH);
            ids.sort_unstable();
            ids
        };
        assert_eq!(ids, expected(&before));
        assert!(before.graph_exists_prepared(alive, &preparation).unwrap());
        assert_eq!(progress.load(Ordering::Relaxed), 0);

        let mut write = store.write();
        for key in before.scan_keys(Perm::Gspo, &[removed.0]).unwrap() {
            write.delete(Perm::Gspo.to_quad(&key)).unwrap();
        }
        for graph in ["urn:alive", "urn:new"] {
            let ids = write
                .encode_quad(
                    &Quad::new(
                        named("urn:inserted"),
                        named("urn:p"),
                        named("urn:o"),
                        named(graph),
                    ),
                    &mut Default::default(),
                )
                .unwrap();
            assert!(write.insert(ids).unwrap());
        }
        write.commit().unwrap();
        let after = store.snapshot();
        assert_eq!(after.delta.deletes(), crate::index::SEG_ROWS * 4);
        ids.clear();
        let result = after.scan_graph_ids_prepared(&preparation, |id| {
            ids.push(id);
            Ok(())
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(progress.load(Ordering::Relaxed), 1);
        assert!(ids.contains(&alive));
        assert!(!ids.contains(&removed));
        let cancelled = Cancel::new();
        let during_scan = cancelled.clone();
        let prep = Preparation::new(
            Control {
                cancel: cancelled,
                progress: Progress::new(move |_, phase| {
                    if phase == "scanning permission rows" {
                        during_scan.cancel();
                    }
                }),
                deadline: None,
            },
            2 << 20,
        )
        .unwrap();
        assert!(matches!(
            after.graph_exists_prepared(removed, &prep),
            Err(Error::Cancelled)
        ));
        ids.clear();
        let preparation = Preparation::new(Control::none(), 2 << 20).unwrap();
        assert!(!after.graph_exists_prepared(removed, &preparation).unwrap());
        after
            .scan_graph_ids_prepared(&preparation, |id| {
                ids.push(id);
                Ok(())
            })
            .unwrap();
        assert_eq!(ids, expected(&after));
    }

    #[test]
    fn mem_store_and_graphs() {
        let store = Store::in_memory(StoreOptions::default());
        let trig = r#"@prefix ex: <http://ex.org/> .
            ex:s ex:p ex:o .
            ex:g1 { ex:s ex:p ex:o1 . }
            ex:g2 { ex:s ex:p ex:o2 . ex:s ex:p ex:o3 . }"#;
        store
            .load_base(&[Source::from_bytes(
                trig.as_bytes().to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let s = store.snapshot();
        assert_eq!(s.len(), 4);
        let graphs = s.graph_ids().unwrap();
        assert_eq!(graphs.len(), 2);
        let mut streamed = Vec::new();
        s.for_each_graph_id_checked(
            || Ok(()),
            |g| {
                streamed.push(g);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(streamed, graphs);
        // small incremental load goes through the delta
        store
            .load(&[Source::from_bytes(
                b"<http://ex.org/x> <http://ex.org/p> \"v\" .".to_vec(),
                RdfFormat::NTriples,
                Some(named("http://ex.org/g3")),
            )])
            .unwrap();
        let s = store.snapshot();
        assert_eq!(s.len(), 5);
        assert_eq!(s.delta.inserts(), 1);
        assert_eq!(s.graph_ids().unwrap().len(), 3);
        let mut streamed = Vec::new();
        s.for_each_graph_id_checked(
            || Ok(()),
            |g| {
                streamed.push(g);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(streamed, s.graph_ids().unwrap());
        // deleting every quad of a graph through the delta drops it, and deleting some
        // of a graph's quads keeps it
        let gquad = |o: &str, g: &str| {
            Quad::new(
                named("http://ex.org/s"),
                named("http://ex.org/p"),
                named(o),
                named(g),
            )
        };
        let mut w = store.write();
        for (o, g) in [
            ("http://ex.org/o1", "http://ex.org/g1"),
            ("http://ex.org/o2", "http://ex.org/g2"),
        ] {
            let k = w
                .encode_quad(&gquad(o, g), &mut Default::default())
                .unwrap();
            assert!(w.delete(k).unwrap());
        }
        w.commit().unwrap();
        let s = store.snapshot();
        let names: Vec<_> = s
            .graph_ids()
            .unwrap()
            .into_iter()
            .filter_map(|g| s.term(g))
            .map(|t| t.to_string())
            .collect();
        assert_eq!(names, ["<http://ex.org/g2>", "<http://ex.org/g3>"]);
        let mut n = 0;
        s.for_each_quad(|_| {
            n += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 3);
    }
}

// Private diagnostic probes are scoped to one Store and one calling thread. No timed
// release build contains the observer, fault selection, or post-capture panic point:
// outside tests the three points of a solo fence in `write_prefix` call the empty functions below.
#[cfg(not(test))]
mod ordinary_sync_probe {
    use super::{Store, SyncPath};

    #[inline(always)]
    pub(super) fn published(_: &Store, _: SyncPath) {}

    #[inline(always)]
    pub(super) fn captured(_: &Store) {}

    #[inline(always)]
    pub(super) fn skip_direct(_: &Store) -> bool {
        false
    }
}

#[cfg(test)]
mod ordinary_sync_probe {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[derive(Default)]
    pub(super) struct Probe {
        target: Cell<usize>,
        pub publications: Cell<usize>,
        pub last: Cell<Option<(SyncPath, bool)>>,
        pub skip_direct: Cell<bool>,
        pub skipped: Cell<bool>,
        pub panic_after_capture: Cell<bool>,
    }

    thread_local! {
        static ACTIVE: RefCell<Option<Rc<Probe>>> = const { RefCell::new(None) };
    }

    pub(super) struct Scope(Option<Rc<Probe>>);

    impl Drop for Scope {
        fn drop(&mut self) {
            ACTIVE.with(|active| *active.borrow_mut() = self.0.take());
        }
    }

    pub(super) fn install(store: &Store, probe: &Rc<Probe>) -> Scope {
        probe.target.set(std::ptr::from_ref(store) as usize);
        Scope(ACTIVE.with(|active| active.replace(Some(probe.clone()))))
    }

    fn with_probe<T: Default>(store: &Store, f: impl FnOnce(&Probe) -> T) -> T {
        ACTIVE.with(|active| {
            let Ok(active) = active.try_borrow() else {
                return T::default();
            };
            active
                .as_ref()
                .filter(|p| p.target.get() == std::ptr::from_ref(store) as usize)
                .map_or_else(T::default, |p| f(p))
        })
    }

    pub(super) fn published(store: &Store, path: SyncPath) {
        with_probe(store, |p| {
            let writer = store.writer.try_lock();
            let free = writer.is_some();
            drop(writer);
            p.last.set(Some((path, free)));
            p.publications.set(p.publications.get() + 1);
        });
    }

    pub(super) fn captured(store: &Store) {
        // The observer itself never panics. Inject only inside a solo fence's `write_prefix`, after
        // the original sample publication (R) or sample capture (S).
        if with_probe(store, |p| p.panic_after_capture.replace(false)) {
            panic!("private diagnostic panic after ordinary sync sample");
        }
    }

    pub(super) fn skip_direct(store: &Store) -> bool {
        with_probe(store, |p| {
            let skip = p.skip_direct.replace(false);
            p.skipped.set(skip);
            skip
        })
    }
}

#[cfg(test)]
mod ordinary_sync_tests {
    use super::*;
    use crate::io::RdfFormat;
    use std::rc::Rc;

    fn transaction<'a>(store: &'a Store, name: &str) -> Result<WriteTxn<'a>> {
        let mut txn = store.write_with(CommitKind::Update, Default::default());
        let quad = Quad::new(
            NamedNode::new(format!("urn:{name}")).unwrap(),
            NamedNode::new("urn:p").unwrap(),
            NamedNode::new("urn:o").unwrap(),
            GraphName::DefaultGraph,
        );
        let q = txn.encode_quad(&quad, &mut Default::default())?;
        txn.insert(q)?;
        Ok(txn)
    }

    fn insert(store: &Store, name: &str) -> Result<Receipt> {
        transaction(store, name)?.commit()
    }

    fn insert_known_fit(store: &Store, name: &str) -> Result<Receipt> {
        let txn = transaction(store, name)?;
        assert!(
            wal::DirectLog::fits(
                txn.guard.wal_len,
                txn.wal_bytes() as usize,
                txn.guard.tail.alloc(),
            ),
            "the selected ordinary write must fit its allocated direct window"
        );
        txn.commit()
    }

    fn unavailable_handle(store: &Store) {
        let dir = store.snapshot().generation.dir.clone().unwrap();
        let missing = dir.join("private-missing-direct-candidate");
        assert!(!missing.exists());
        let wal_path = dir.join("wal.log");
        let before = std::fs::read(&wal_path).unwrap();
        let mut state = wal::Direct::Untried;
        let writer = store.writer.lock();
        let descriptor = writer.wal.as_ref().unwrap();
        assert!(state.handle(Some(&missing), descriptor).is_none());
        assert!(matches!(state, wal::Direct::Off));
        writer.tail.lock().direct = state;
        drop(writer);
        assert_eq!(std::fs::read(&wal_path).unwrap(), before);
    }

    // A requested option or an acquired handle is not capability evidence. This
    // separate successful write calibrates the real path before observing an attempt.
    fn calibrate(store: &Store, unavailable: bool) -> bool {
        insert(store, "warm").unwrap();
        if unavailable {
            unavailable_handle(store);
        }
        let before = counts(store);
        assert!(insert_known_fit(store, "calibration").unwrap().committed);
        let after = counts(store);
        let mut expected = before;
        expected[SyncPath::Direct as usize] += 1;
        let direct = after == expected;
        if !direct {
            expected = before;
            expected[SyncPath::Buffered as usize] += 1;
            assert_eq!(after, expected);
        }
        assert_eq!(
            selected_path(store, direct),
            if direct {
                SyncPath::Direct
            } else {
                SyncPath::Buffered
            }
        );
        eprintln!(
            "calibration requested_direct={} controlled_unavailable={unavailable}: successful actual {}; counts {before:?} -> {after:?}",
            store.opts.wal_direct_writes,
            if direct { "Direct" } else { "Buffered" }
        );
        direct
    }

    fn selected_path(store: &Store, calibrated_direct: bool) -> SyncPath {
        match &store.writer.lock().tail.lock().direct {
            wal::Direct::Open(_) => {
                assert!(
                    calibrated_direct,
                    "Direct requires a successful prior Direct calibration"
                );
                SyncPath::Direct
            }
            // A later EINVAL can legitimately disable even a calibrated handle.
            wal::Direct::Off => SyncPath::Buffered,
            wal::Direct::Untried => {
                panic!("known-fit calibration must resolve direct availability")
            }
        }
    }

    fn counts(store: &Store) -> [u64; 3] {
        store.commit_metrics().sync.map(|h| h.count())
    }

    fn expected_free() -> bool {
        // Reference runs explicitly request "held". The retained S test defaults
        // to its required writer-free publication invariant.
        std::env::var("SPARKLES_SYNC_PUBLICATION_EXPECT").as_deref() != Ok("held")
    }

    fn assert_observed(probe: &ordinary_sync_probe::Probe, path: SyncPath) {
        assert_eq!(probe.publications.get(), 1);
        assert_eq!(probe.last.get(), Some((path, expected_free())));
    }

    #[test]
    fn ordinary_sync_success_and_unwind_preserve_samples_and_observe_writer() {
        for (direct, unavailable) in [(false, false), (true, false), (true, true)] {
            for panic in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let store = Store::open(
                    dir.path(),
                    StoreOptions {
                        group_commit: false,
                        wal_direct_writes: direct,
                        ..Default::default()
                    },
                )
                .unwrap();
                let calibrated = calibrate(&store, unavailable);
                let before = counts(&store);
                let head = store.snapshot().commit;
                let len = store.snapshot().len();
                let probe = Rc::new(ordinary_sync_probe::Probe::default());
                probe.panic_after_capture.set(panic);
                let scope = ordinary_sync_probe::install(&store, &probe);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    insert_known_fit(&store, "observed")
                }));
                drop(scope);
                assert_eq!(result.is_err(), panic);
                if let Ok(result) = result {
                    assert!(result.unwrap().committed);
                }
                let path = selected_path(&store, calibrated);
                let mut expected = before;
                expected[path as usize] += 1;
                assert_eq!(
                    counts(&store),
                    expected,
                    "direct={direct}, unavailable={unavailable}, panic={panic}"
                );
                assert_observed(&probe, path);
                assert!(store.writer.try_lock().is_some());
                if !panic {
                    assert_eq!(store.snapshot().commit, head + 1);
                } else {
                    assert!(matches!(
                        insert(&store, "after-panic"),
                        Err(Error::Poisoned)
                    ));
                }
                drop(store);
                let reopened = Store::open(dir.path(), Default::default()).unwrap();
                // The panic occurred after the commit was already durable on disk,
                // so the poisoned store did not trim the log and reopen recovers it.
                assert_eq!(reopened.snapshot().commit, head + 1);
                assert_eq!(reopened.snapshot().len(), len + 1);
            }
        }
    }

    #[test]
    fn ordinary_sync_error_and_fallback_sample_rules_are_unchanged() {
        for (direct, unavailable) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: false,
                    wal_direct_writes: direct,
                    ..Default::default()
                },
            )
            .unwrap();
            let calibrated = calibrate(&store, unavailable);
            let before = counts(&store);
            let head = store.snapshot().commit;
            let len = store.snapshot().len();
            let probe = Rc::new(ordinary_sync_probe::Probe::default());
            let scope = ordinary_sync_probe::install(&store, &probe);
            store.snapshot().generation.dvocab.fail_next_sync();
            let error = insert_known_fit(&store, "failing").unwrap_err();
            drop(scope);
            assert!(
                error.to_string().contains("injected sync failure"),
                "{error:?}"
            );
            assert_eq!(store.snapshot().commit, head);
            let path = selected_path(&store, calibrated);
            let mut expected = before;
            if path == SyncPath::Direct {
                // A real commit_direct error precedes its sample site.
                assert_eq!(probe.publications.get(), 0);
            } else {
                expected[SyncPath::Buffered as usize] += 1;
                assert_observed(&probe, SyncPath::Buffered);
            }
            assert_eq!(counts(&store), expected);
            assert!(matches!(insert(&store, "poisoned"), Err(Error::Poisoned)));
            assert_eq!(counts(&store), expected);
            drop(store);
            let reopened = Store::open(dir.path(), Default::default()).unwrap();
            assert_eq!(reopened.snapshot().commit, head + 1);
            assert_eq!(reopened.snapshot().len(), len + 1);
        }
        for unavailable in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(
                dir.path(),
                StoreOptions {
                    group_commit: false,
                    ..Default::default()
                },
            )
            .unwrap();
            let calibrated = calibrate(&store, unavailable);
            let before = counts(&store);
            let head = store.snapshot().commit;
            let len = store.snapshot().len();
            let probe = Rc::new(ordinary_sync_probe::Probe::default());
            probe.skip_direct.set(true);
            let scope = ordinary_sync_probe::install(&store, &probe);
            insert_known_fit(&store, "fallback").unwrap();
            drop(scope);
            // This labeled control selects false before any helper mutation. If
            // acquisition was unavailable it is not called; Buffered still runs.
            assert_eq!(probe.skipped.get(), calibrated);
            assert!(matches!(
                store.writer.lock().tail.lock().direct,
                wal::Direct::Off
            ));
            let mut expected = before;
            expected[SyncPath::Buffered as usize] += 1;
            assert_eq!(counts(&store), expected);
            assert_observed(&probe, SyncPath::Buffered);
            drop(store);
            let reopened = Store::open(dir.path(), Default::default()).unwrap();
            assert_eq!(reopened.snapshot().commit, head + 1);
            assert_eq!(reopened.snapshot().len(), len + 1);
        }
    }

    #[test]
    fn ordinary_sync_excludes_noop_dry_bulk_memory_and_group_paths() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                group_commit: false,
                ..Default::default()
            },
        )
        .unwrap();
        insert(&store, "warm").unwrap();
        let before = counts(&store);
        let probe = Rc::new(ordinary_sync_probe::Probe::default());
        let scope = ordinary_sync_probe::install(&store, &probe);
        assert!(!store.write().commit().unwrap().committed);
        let mut txn = store.write_with(
            CommitKind::Update,
            crate::guard::WriteOptions {
                dry_run: Some(Default::default()),
                ..Default::default()
            },
        );
        let q = txn
            .encode_quad(
                &Quad::new(
                    NamedNode::new("urn:preview").unwrap(),
                    NamedNode::new("urn:p").unwrap(),
                    NamedNode::new("urn:o").unwrap(),
                    GraphName::DefaultGraph,
                ),
                &mut Default::default(),
            )
            .unwrap();
        txn.insert(q).unwrap();
        assert!(matches!(txn.commit(), Err(Error::DryRun(_))));
        // Actual commit_inner error before the synchronization sites.
        store.writer.lock().poisoned = true;
        assert!(matches!(store.write().commit(), Err(Error::Poisoned)));
        drop(scope);
        assert_eq!(counts(&store), before);
        assert_eq!(probe.publications.get(), 0);

        for (memory, bulk, group) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let opts = StoreOptions {
                group_commit: group,
                bulk_threshold: if bulk { 0 } else { 250_000 },
                ..Default::default()
            };
            let store = if memory {
                Store::in_memory(opts)
            } else {
                Store::open(dir.path(), opts).unwrap()
            };
            let probe = Rc::new(ordinary_sync_probe::Probe::default());
            let scope = ordinary_sync_probe::install(&store, &probe);
            if bulk {
                let mut txn = store.write();
                let q = txn
                    .encode_quad(
                        &Quad::new(
                            NamedNode::new("urn:bulk").unwrap(),
                            NamedNode::new("urn:p").unwrap(),
                            NamedNode::new("urn:o").unwrap(),
                            GraphName::DefaultGraph,
                        ),
                        &mut Default::default(),
                    )
                    .unwrap();
                txn.insert_bulk(vec![q]).unwrap();
                txn.commit().unwrap();
            } else {
                insert(&store, "other").unwrap();
            }
            drop(scope);
            assert_eq!(counts(&store), [0, 0, u64::from(group)]);
            assert_eq!(probe.publications.get(), 0);
            assert_eq!(store.snapshot().len(), 1);
            if !memory {
                drop(store);
                assert_eq!(
                    Store::open(dir.path(), Default::default())
                        .unwrap()
                        .snapshot()
                        .len(),
                    1
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ordinary_sync_owned_file_faults_preserve_sample_and_failure_rules() {
        use std::process::Command;
        const CHILD: &str = "SPARKLES_SYNC_FAULT_CHILD";
        if let Ok(case) = std::env::var(CHILD) {
            let root = PathBuf::from(std::env::var("SPARKLES_IO_ROOT").unwrap());
            let db = root.join("db");
            let direct = case.starts_with("direct-write");
            let store = Store::open(
                &db,
                StoreOptions {
                    group_commit: false,
                    wal_direct_writes: direct,
                    ..Default::default()
                },
            )
            .unwrap();
            let calibrated = calibrate(&store, case == "direct-write-unavailable");
            let before = counts(&store);
            let head = store.snapshot().commit;
            let len = store.snapshot().len();
            let probe = Rc::new(ordinary_sync_probe::Probe::default());
            let scope = ordinary_sync_probe::install(&store, &probe);
            let arm = PathBuf::from(std::env::var("SPARKLES_IO_ARM").unwrap());
            std::fs::write(&arm, b"armed").unwrap();
            let result = insert_known_fit(&store, "failed");
            std::fs::remove_file(&arm).unwrap();
            drop(scope);
            let error = result.unwrap_err();
            eprintln!("owned-file fault {case}: {error:?}");
            assert!(
                error.to_string().contains("Input/output error"),
                "{error:?}"
            );
            let mut expected = before;
            if case.starts_with("buffered-sync") {
                expected[SyncPath::Buffered as usize] += 1;
                assert_observed(&probe, SyncPath::Buffered);
            } else {
                assert_eq!(probe.publications.get(), 0);
            }
            let actual = selected_path(&store, calibrated);
            if direct && actual == SyncPath::Direct {
                assert!(calibrated);
                assert!(matches!(
                    store.writer.lock().tail.lock().direct,
                    wal::Direct::Open(_)
                ));
                eprintln!("{case}: actual Direct EIO after successful real Direct calibration");
            } else if direct {
                eprintln!(
                    "{case}: direct unavailable or subsequently refused; actual Buffered pre-sync write EIO, not Direct coverage"
                );
            }
            assert_eq!(counts(&store), expected);
            assert_eq!(store.snapshot().commit, head);
            assert!(matches!(insert(&store, "poisoned"), Err(Error::Poisoned)));
            assert_eq!(counts(&store), expected);
            drop(store);
            let reopened = Store::open(&db, Default::default()).unwrap();
            let present = case.starts_with("buffered-sync");
            assert_eq!(reopened.snapshot().commit, head + u64::from(present));
            assert_eq!(reopened.snapshot().len(), len + u64::from(present));
            return;
        }
        // Each child owns its files, fault shim and process environment. The real
        // syscall fault occurs only after the warmed store has been opened.
        let root = tempfile::tempdir().unwrap();
        let shim = root.path().join("libiofault.so");
        assert!(
            Command::new("cc")
                .args(["-shared", "-fPIC", "-O1", "-o"])
                .arg(&shim)
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/iofault.c"))
                .arg("-ldl")
                .status()
                .unwrap()
                .success()
        );
        for (case, fault) in [
            ("buffered-sync-wal", "fdatasync:wal.log:1"),
            ("buffered-sync-vocab", "fdatasync:delta.vocab:1"),
            ("buffered-write", "pwrite:wal.log:1"),
            ("direct-write", "pwrite:wal.log:1"),
            ("direct-write-unavailable", "pwrite:wal.log:1"),
        ] {
            let owned = root.path().join(case);
            std::fs::create_dir(&owned).unwrap();
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "store::ordinary_sync_tests::ordinary_sync_owned_file_faults_preserve_sample_and_failure_rules", "--nocapture"])
                .env(CHILD, case)
                .env("LD_PRELOAD", &shim)
                .env("SPARKLES_IO_ROOT", &owned)
                .env("SPARKLES_IO_ARM", owned.join("armed"))
                .env("SPARKLES_IO_LOG", owned.join("io.log"))
                .env("SPARKLES_IO_FAULT", fault)
                .output().unwrap();
            eprintln!(
                "{case}: {}\n{}\n{}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            if let Some(destination) = std::env::var_os("SPARKLES_SYNC_FAULT_EVIDENCE") {
                let destination = PathBuf::from(destination);
                std::fs::create_dir_all(&destination).unwrap();
                std::fs::copy(
                    owned.join("io.log"),
                    destination.join(format!("{case}.io.log")),
                )
                .unwrap();
            }
            assert!(out.status.success(), "owned-file fault {case}");
        }
    }

    #[test]
    fn group_enabled_idle_writer_uses_a_group_of_one_fence() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                group_commit: true,
                wal_direct_writes: false,
                ..Default::default()
            },
        )
        .unwrap();
        let probe = Rc::new(ordinary_sync_probe::Probe::default());
        let scope = ordinary_sync_probe::install(&store, &probe);
        let receipt = insert(&store, "idle").unwrap();
        drop(scope);
        assert_eq!(counts(&store), [0, 0, 1]);
        assert_eq!(store.commit_metrics().size.count(), 1);
        assert_eq!(probe.publications.get(), 0);
        assert!(receipt.committed);
        drop(store);
        let reopened = Store::open(dir.path(), Default::default()).unwrap();
        assert_eq!(reopened.snapshot().commit, receipt.commit.seq);
        assert_eq!(reopened.snapshot().len(), 1);
    }

    #[test]
    fn uncapped_snapshot_at_propagates_cancel_and_timeout_into_history_generation() {
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                build: crate::builder::BuildOptions {
                    threads: 1,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        store
            .set_retention(crate::history::Retention {
                keep_commits: Some(10),
                keep_age_ms: None,
                max_bytes: None,
            })
            .unwrap();
        let r1 = insert(&store, "first").unwrap();
        insert(&store, "second").unwrap();
        store.compact().unwrap();
        insert(&store, "third").unwrap();
        let at = crate::history::At::Commit(r1.commit.seq);
        // A composed stop must reach cold generation preparation while
        // the primary flag stays clear. Failure releases the snapshot reservation.
        let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polls = checks.clone();
        let opts = crate::sparql::QueryOptions {
            cancel: Some(Arc::new(AtomicBool::new(false))),
            cancellation: Some(crate::task::Cancellation::from_check(move || {
                polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 5
            })),
            max_memory_bytes: Some(64 << 20),
            ..Default::default()
        };
        let prep = crate::access::Preparation::for_request(&opts).unwrap();
        let baseline = prep.used();
        assert!(matches!(
            store.snapshot_at_controlled(&at, &prep),
            Err(Error::Cancelled)
        ));
        assert_eq!(prep.used(), baseline);
        let opts = crate::sparql::QueryOptions {
            cancel: opts.cancel.clone(),
            max_memory_bytes: Some(baseline + 1),
            ..Default::default()
        };
        let prep = crate::access::Preparation::for_request(&opts).unwrap();
        let baseline = prep.used();
        assert!(store.snapshot_at_controlled(&at, &prep).is_err());
        assert_eq!(prep.used(), baseline);
        assert!(store.snapshot_at(&at, &Default::default()).is_ok());

        let cancel_opts = crate::history::HistoryOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            deadline: None,
        };
        assert!(matches!(
            store.snapshot_at(&at, &cancel_opts),
            Err(Error::Cancelled)
        ));

        let expired_opts = crate::history::HistoryOptions {
            cancel: None,
            deadline: Some(Instant::now() - Duration::from_secs(1)),
        };
        assert!(matches!(
            store.snapshot_at(&at, &expired_opts),
            Err(Error::Timeout)
        ));

        // Directly verify history_generation_with forwards HistoryCeiling's ReadLimit
        // (and not a blank HistoryOptions) into authenticate_retained_generation:
        // clear the open-generation cache so the uncached !C::ACCOUNTS branch runs,
        // corrupt commit.json so authentication fails with Error::Corrupt if reached,
        // then let the entry check(0) pass once and trigger cancel/timeout inside
        // authenticate_retained_generation before commit.json is read.
        struct FailAfterFirst {
            calls: std::sync::atomic::AtomicUsize,
            timeout: bool,
        }
        impl crate::history::ReadControl for FailAfterFirst {
            fn check_read(&self) -> Result<()> {
                if self
                    .calls
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    >= 1
                {
                    if self.timeout {
                        Err(Error::Timeout)
                    } else {
                        Err(Error::Cancelled)
                    }
                } else {
                    Ok(())
                }
            }

            fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
                crate::access::Preparation::new(crate::task::Control::none(), memory_bytes)
            }
        }
        let live = store.snapshot();
        let current = commit::generation_number(&live.generation.name);
        let hist = store.history.as_ref().unwrap();
        let mut h = hist.lock();
        let owner = h.owner(r1.commit.seq, current, live.commit).unwrap();
        assert_ne!(owner, current);
        let entry = h.gens[&owner].clone();
        h.open.clear();
        std::fs::write(entry.dir.join("commit.json"), b"{corrupt").unwrap();
        // Confirm the tampered fixture fails authentication with Error::Corrupt when uninterrupted.
        assert!(matches!(
            store.history_generation_with(
                &mut h,
                owner,
                current,
                &live,
                &entry,
                r1.commit.seq,
                &crate::budgeted::Unlimited,
            ),
            Err(Error::Corrupt(_))
        ));
        let cancel_after_first = FailAfterFirst {
            calls: std::sync::atomic::AtomicUsize::new(0),
            timeout: false,
        };
        let cancel_ceiling = HistoryCeiling {
            limit: crate::history::ReadLimit {
                options: &cancel_after_first,
                memory: None,
                held: 0,
            },
            ceiling: u64::MAX,
        };
        assert!(matches!(
            store.history_generation_with(
                &mut h,
                owner,
                current,
                &live,
                &entry,
                r1.commit.seq,
                &cancel_ceiling,
            ),
            Err(Error::Cancelled)
        ));
        let timeout_after_first = FailAfterFirst {
            calls: std::sync::atomic::AtomicUsize::new(0),
            timeout: true,
        };
        let timeout_ceiling = HistoryCeiling {
            limit: crate::history::ReadLimit {
                options: &timeout_after_first,
                memory: None,
                held: 0,
            },
            ceiling: u64::MAX,
        };
        assert!(matches!(
            store.history_generation_with(
                &mut h,
                owner,
                current,
                &live,
                &entry,
                r1.commit.seq,
                &timeout_ceiling,
            ),
            Err(Error::Timeout)
        ));
    }

    #[test]
    fn bulk_txn_stage_prefixes_commits_without_deadlock_and_respects_guard_dry_run_and_preflight() {
        use crate::guard::{CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary};
        use oxrdf::{GraphName, Literal, NamedNode, Quad};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct PrefixReadingGuard {
            store: Arc<Store>,
            reject: AtomicBool,
            seen_calls: AtomicUsize,
        }

        impl CommitGuard for PrefixReadingGuard {
            fn check(&self, _c: &crate::guard::Candidate<'_>) -> Result<ValidationSummary> {
                // Reading `Store::prefixes()` from inside the commit guard MUST NOT deadlock
                // when the bulk transaction staged prefixes.
                let _ = self.store.prefixes();
                self.seen_calls.fetch_add(1, Ordering::Relaxed);
                let status = if self.reject.load(Ordering::Relaxed) {
                    GuardStatus::Rejected
                } else {
                    GuardStatus::Passed
                };
                Ok(ValidationSummary::empty(
                    status,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }

            fn describe(&self) -> String {
                "prefix-reading-guard".into()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(
            Store::open(
                dir.path(),
                StoreOptions {
                    bulk_threshold: 2,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let guard = Arc::new(PrefixReadingGuard {
            store: store.clone(),
            reject: AtomicBool::new(false),
            seen_calls: AtomicUsize::new(0),
        });
        store.set_guard(Some(guard.clone()));

        let make_bulk = |tx: &mut WriteTxn<'_>, base: usize| -> Vec<[Id; 4]> {
            let mut labels = std::collections::HashMap::new();
            (0..4)
                .map(|i| {
                    let q = Quad::new(
                        NamedNode::new_unchecked(format!("http://example.org/s{}", base + i)),
                        NamedNode::new_unchecked("http://example.org/p"),
                        Literal::from((base + i) as i64),
                        GraphName::DefaultGraph,
                    );
                    tx.encode_quad(&q, &mut labels).unwrap()
                })
                .collect()
        };

        // 1. Dry-run bulk transaction with staged prefixes must NOT write prefixes.json.
        {
            let mut tx = store.write_with(
                CommitKind::Transaction,
                crate::guard::WriteOptions {
                    dry_run: Some(crate::preview::DryRun::default()),
                    ..Default::default()
                },
            );
            let quads = make_bulk(&mut tx, 0);
            tx.insert_bulk(quads).unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "dry".into(),
                "http://example.org/dry/".into(),
            )]));
            assert!(matches!(tx.commit(), Err(Error::DryRun(_))));
        }
        assert!(!store.prefixes().contains_key("dry"));
        assert!(!dir.path().join("prefixes.json").exists());
        assert_eq!(store.snapshot().len(), 0);

        // 2. Guard-rejected bulk transaction must NOT write prefixes.json or deadlock.
        guard.reject.store(true, Ordering::Relaxed);
        {
            let mut tx = store.write();
            let quads = make_bulk(&mut tx, 10);
            tx.insert_bulk(quads).unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "rej".into(),
                "http://example.org/rej/".into(),
            )]));
            assert!(matches!(tx.commit(), Err(Error::Rejected(_))));
        }
        assert!(!store.prefixes().contains_key("rej"));
        assert!(!dir.path().join("prefixes.json").exists());
        guard.reject.store(false, Ordering::Relaxed);

        // 3. `before_publish` refusal on bulk transaction must NOT write prefixes.json.
        {
            let mut tx = store.write_with(
                CommitKind::Transaction,
                crate::guard::WriteOptions {
                    before_publish: Some(crate::guard::PublishHook::new(|| Err(Error::Cancelled))),
                    ..Default::default()
                },
            );
            let quads = make_bulk(&mut tx, 20);
            tx.insert_bulk(quads).unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "hook".into(),
                "http://example.org/hook/".into(),
            )]));
            assert!(matches!(tx.commit(), Err(Error::Cancelled)));
        }
        assert!(!store.prefixes().contains_key("hook"));
        assert!(!dir.path().join("prefixes.json").exists());

        // 4. Blocked `prefixes.json` (directory obstacle) aborts bulk transaction BEFORE
        //    publishing bulk quads.
        std::fs::create_dir(dir.path().join("prefixes.json")).unwrap();
        {
            let mut tx = store.write();
            let quads = make_bulk(&mut tx, 30);
            tx.insert_bulk(quads).unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "blk".into(),
                "http://example.org/blk/".into(),
            )]));
            assert!(matches!(tx.commit(), Err(Error::Io(_))));
        }
        assert_eq!(store.snapshot().len(), 0);
        assert!(!store.prefixes().contains_key("blk"));
        std::fs::remove_dir(dir.path().join("prefixes.json")).unwrap();

        // 5. Successful bulk transaction with staged prefixes commits without deadlock and
        //    persists both quads and prefixes durably across reopen.
        let receipt = {
            let mut tx = store.write();
            let quads = make_bulk(&mut tx, 40);
            tx.insert_bulk(quads).unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "blk".into(),
                "http://example.org/blk/".into(),
            )]));
            tx.commit().unwrap()
        };
        assert!(receipt.committed);
        assert_eq!(store.snapshot().len(), 4);
        assert_eq!(
            store.prefixes().get("blk").map(String::as_str),
            Some("http://example.org/blk/")
        );
        assert!(guard.seen_calls.load(Ordering::Relaxed) >= 3);
        assert!(!dir.path().join(STAGED_PREFIXES_FILE).exists());

        store.set_guard(None);
        drop(guard);
        drop(store);
        let reopened = Store::open(dir.path(), Default::default()).unwrap();
        assert_eq!(reopened.snapshot().len(), 4);
        assert_eq!(
            reopened.prefixes().get("blk").map(String::as_str),
            Some("http://example.org/blk/")
        );
    }

    #[test]
    fn transactional_load_prefixes_require_explicit_opt_in_even_with_both_checks() {
        use crate::guard::{Precondition, PublishHook, WriteOptions};

        for opt_in in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(
                dir.path(),
                StoreOptions {
                    bulk_threshold: u64::MAX,
                    ..Default::default()
                },
            )
            .unwrap();
            crate::sparql::update::update(
                &store,
                "INSERT DATA { <urn:seed> <urn:p> 1 }",
                &Default::default(),
            )
            .unwrap();
            let before = store.snapshot().commit;
            let events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let filter = events.clone();
            store.set_prefix_filter(Some(Arc::new(move |name| {
                assert_eq!(name, "fresh");
                filter.lock().unwrap().push("filter");
                true
            })));
            let metadata = events.clone();
            // An MCP queue write can have both checks without asking for staging.
            let mut opts = WriteOptions {
                precondition: Some(Precondition::new(|_| Ok(()))),
                before_publish: Some(PublishHook::branch_metadata(move || {
                    metadata.lock().unwrap().push("metadata");
                    Ok(())
                })),
                ..Default::default()
            };
            if opt_in {
                opts.stage_transactional_load_prefixes();
            }
            let input = Source::from_bytes(
                b"@prefix fresh: <urn:fresh:> . fresh:s fresh:p fresh:o .".to_vec(),
                RdfFormat::Turtle,
                None,
            );
            let receipt = store
                .load_with(&[input], CommitKind::Update, &opts)
                .unwrap();
            assert_eq!(receipt.commit.seq, before + 1);
            assert!(!receipt.commit.bulk);
            assert_eq!(store.prefixes()["fresh"], "urn:fresh:");
            let expected = if opt_in {
                ["filter", "metadata"]
            } else {
                ["metadata", "filter"]
            };
            assert_eq!(events.lock().unwrap().as_slice(), expected);
        }
    }

    #[test]
    fn prefix_edits_and_replaced_graphs_publish_prefixes_with_their_commit() {
        use crate::guard::{PublishHook, WriteOptions};

        #[derive(Clone, Copy, Debug)]
        enum Write {
            Patch(&'static str),
            Replace,
        }
        let run = |store: &Store, write: Write, opts: WriteOptions| match write {
            Write::Patch(text) => store
                .apply_patch(
                    text.as_bytes(),
                    &patch_apply::PatchOptions {
                        write: opts,
                        binary: false,
                    },
                )
                .map(|o| {
                    assert_eq!((o.prefixes_set, o.prefixes_removed), (1, 1), "{text}");
                    o.receipt
                }),
            Write::Replace => {
                let input = Source::from_bytes(
                    b"@prefix fresh: <urn:fresh:> . <urn:s> <urn:p> <urn:o> .".to_vec(),
                    RdfFormat::Turtle,
                    None,
                );
                store
                    .replace_with(ReplaceTarget::Default, &[input], CommitKind::GspPut, &opts)
                    .map(|(_, r)| r)
            }
        };
        for (write, commits) in [
            (
                Write::Patch("PA \"fresh\" <urn:fresh:> .\nPD \"old\" .\n"),
                false,
            ),
            (
                Write::Patch(
                    "A <urn:s> <urn:p> <urn:o> .\nPA \"fresh\" <urn:fresh:> .\nPD \"old\" .\n",
                ),
                true,
            ),
            (
                Write::Patch(
                    "D <urn:seed> <urn:p> <urn:o> .\nPA \"fresh\" <urn:fresh:> .\nPD \"old\" .\n",
                ),
                true,
            ),
            (Write::Replace, true),
        ] {
            for bulk_threshold in [u64::MAX, 0] {
                let what = format!("{write:?} {bulk_threshold}");
                let dir = tempfile::tempdir().unwrap();
                let store = Arc::new(
                    Store::open(
                        dir.path(),
                        StoreOptions {
                            bulk_threshold,
                            ..Default::default()
                        },
                    )
                    .unwrap(),
                );
                crate::sparql::update::update(
                    &store,
                    "INSERT DATA { <urn:seed> <urn:p> <urn:o> }",
                    &Default::default(),
                )
                .unwrap();
                store.set_prefix("old", "urn:old:").unwrap();
                let before = store.snapshot().commit;
                let prefixes = store.prefixes();
                let options = |hook| {
                    let mut opts = WriteOptions {
                        before_publish: Some(hook),
                        ..Default::default()
                    };
                    opts.stage_transactional_load_prefixes();
                    opts
                };

                // a write refused at the publication boundary keeps the prefixes
                let refuse = PublishHook::branch_metadata(|| {
                    Err(Error::PreconditionFailed("renamed".into()))
                });
                let error = run(&store, write, options(refuse)).unwrap_err();
                assert!(
                    matches!(error, Error::PreconditionFailed(_)),
                    "{what}: {error}"
                );
                assert_eq!(store.snapshot().commit, before, "{what}");
                assert_eq!(store.prefixes(), prefixes, "{what}");

                // neither the data nor the prefixes are visible before the last check
                let seen = Arc::downgrade(&store);
                let expected = prefixes.clone();
                let accept = PublishHook::branch_metadata(move || {
                    let store = seen.upgrade().unwrap();
                    assert_eq!(store.snapshot().commit, before);
                    assert_eq!(store.prefixes(), expected);
                    Ok(())
                });
                let receipt = run(&store, write, options(accept)).unwrap();
                assert_eq!(receipt.committed, commits, "{what}");
                assert_eq!(receipt.commit.seq, before + u64::from(commits), "{what}");
                assert!(!dir.path().join(STAGED_PREFIXES_FILE).exists(), "{what}");
                let after = store.prefixes();
                assert_eq!(after["fresh"], "urn:fresh:", "{what}");
                assert_eq!(
                    after.contains_key("old"),
                    matches!(write, Write::Replace),
                    "{what}"
                );
                drop(store);
                let reopened = Store::open(dir.path(), Default::default()).unwrap();
                assert_eq!(reopened.prefixes(), after, "{what}");
                assert_eq!(reopened.snapshot().commit, receipt.commit.seq, "{what}");
            }
        }
    }

    #[test]
    fn transactional_load_prefixes_do_not_exempt_explicit_staging_from_protection() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        store.set_prefix("reviewed", "urn:reviewed:").unwrap();
        let before = store.snapshot().commit;
        store.set_branch_protected("main", true).unwrap();
        let mut opts = crate::guard::WriteOptions::default();
        opts.stage_transactional_load_prefixes();
        let mut txn = store.write_with(CommitKind::Upload, opts);
        txn.stage_prefixes(BTreeMap::from([(
            "reviewed".into(),
            "urn:reviewed:".into(),
        )]));
        assert_eq!(txn.commit().unwrap_err().code(), "branch-protected");
        assert_eq!(store.snapshot().commit, before);
        assert_eq!(store.prefixes()["reviewed"], "urn:reviewed:");
    }

    #[test]
    fn transactional_load_prefixes_compare_live_bindings_at_publication() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: u64::MAX,
                ..Default::default()
            },
        )
        .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:seed> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        store.set_prefix("reviewed", "urn:reviewed:").unwrap();
        let before = store.snapshot().commit;
        store.set_branch_protected("main", true).unwrap();
        // A prefix edit takes no RDF writer lock. Change an exact match after
        // parsing, before the publication checks run, without moving the head.
        store.set_failpoint(
            "before-publish-gate",
            Some(Arc::new(|s| {
                s.set_prefix("reviewed", "urn:other:").unwrap();
            })),
        );
        let mut opts = crate::guard::WriteOptions::default();
        opts.stage_transactional_load_prefixes();
        let input = Source::from_bytes(
            b"@prefix reviewed: <urn:reviewed:> .".to_vec(),
            RdfFormat::Turtle,
            None,
        );
        let error = store
            .load_with(&[input], CommitKind::Upload, &opts)
            .unwrap_err();
        assert_eq!(error.code(), "branch-protected");
        assert_eq!(store.prefixes()["reviewed"], "urn:other:");
        assert_eq!(store.snapshot().commit, before);
    }

    #[test]
    fn transactional_load_prefixes_preflight_before_publishing_data() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: u64::MAX,
                ..Default::default()
            },
        )
        .unwrap();
        crate::sparql::update::update(
            &store,
            "INSERT DATA { <urn:seed> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        let before = store.snapshot().commit;
        let mut opts = crate::guard::WriteOptions::default();
        opts.stage_transactional_load_prefixes();
        let input = Source::from_bytes(
            b"@prefix fresh: <urn:fresh:> . fresh:s fresh:p fresh:o .".to_vec(),
            RdfFormat::Turtle,
            None,
        );
        std::fs::create_dir(dir.path().join("prefixes.tmp")).unwrap();
        assert!(matches!(
            store.load_with(&[input], CommitKind::Upload, &opts),
            Err(Error::Io(_))
        ));
        assert_eq!(store.snapshot().commit, before);
        assert_eq!(store.snapshot().len(), 1);
        assert!(!store.prefixes().contains_key("fresh"));
        assert!(!dir.path().join(STAGED_PREFIXES_FILE).exists());
    }

    #[test]
    fn prefix_only_txn_runs_before_publish_hook() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        let mut tx = store.write_with(
            CommitKind::Transaction,
            crate::guard::WriteOptions {
                before_publish: Some(crate::guard::PublishHook::new(|| Err(Error::Cancelled))),
                ..Default::default()
            },
        );
        tx.stage_prefixes(BTreeMap::from([(
            "only".into(),
            "http://example.org/only/".into(),
        )]));
        assert!(matches!(tx.commit(), Err(Error::Cancelled)));
        assert!(!store.prefixes().contains_key("only"));
        assert!(!dir.path().join("prefixes.json").exists());
    }

    #[test]
    fn staged_prefixes_crash_recovery_aligns_with_commit_point_and_refuses_unknown_version() {
        use oxrdf::{GraphName, Literal, NamedNode, Quad};

        let insert_quad = |tx: &mut WriteTxn<'_>, n: i64| {
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked(format!("http://example.org/s{n}")),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(n),
                GraphName::DefaultGraph,
            );
            let id = tx.encode_quad(&q, &mut labels).unwrap();
            tx.insert(id).unwrap();
        };

        // 1. Crash AFTER writing `prefixes.staged.tmp` and BEFORE WAL commit -> reopen must
        //    keep old quads + old prefixes and remove `prefixes.staged.tmp`.
        let dir1 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir1.path(), Default::default()).unwrap();
            store.set_prefix("old", "http://example.org/old/").unwrap();
            store.set_failpoint(
                "prefixes-staged",
                Some(Arc::new(|_| panic!("simulated crash before WAL commit"))),
            );
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut tx = store.write();
                insert_quad(&mut tx, 1);
                tx.stage_prefixes(BTreeMap::from([(
                    "newp".into(),
                    "http://example.org/new/".into(),
                )]));
                let _ = tx.commit();
            }));
            assert!(panicked.is_err());
            assert!(dir1.path().join(STAGED_PREFIXES_FILE).is_file());
        }
        let reopened1 = Store::open(dir1.path(), Default::default()).unwrap();
        assert_eq!(reopened1.snapshot().len(), 0);
        assert_eq!(
            reopened1.prefixes().get("old").map(String::as_str),
            Some("http://example.org/old/")
        );
        assert!(!reopened1.prefixes().contains_key("newp"));
        assert!(!dir1.path().join(STAGED_PREFIXES_FILE).exists());

        // 2. Crash AFTER WAL commit and BEFORE `prefixes.json` install -> reopen must
        //    reconcile `prefixes.staged.tmp` so new quads AND new prefixes are both present.
        let dir2 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir2.path(), Default::default()).unwrap();
            store.set_prefix("old", "http://example.org/old/").unwrap();
            store.set_failpoint(
                "prefixes-before-install",
                Some(Arc::new(|_| {
                    panic!("simulated crash after WAL before prefixes.json install")
                })),
            );
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut tx = store.write();
                insert_quad(&mut tx, 2);
                tx.stage_prefixes(BTreeMap::from([(
                    "newp".into(),
                    "http://example.org/new/".into(),
                )]));
                let _ = tx.commit();
            }));
            assert!(panicked.is_err());
            assert!(dir2.path().join(STAGED_PREFIXES_FILE).is_file());
        }
        let reopened2 = Store::open(dir2.path(), Default::default()).unwrap();
        assert_eq!(reopened2.snapshot().len(), 1);
        assert_eq!(
            reopened2.prefixes().get("newp").map(String::as_str),
            Some("http://example.org/new/")
        );
        assert!(!dir2.path().join(STAGED_PREFIXES_FILE).exists());

        // 3. Crash AFTER bulk CURRENT switch and BEFORE `prefixes.json` install -> reopen
        //    installs the staged bulk prefixes alongside the new generation.
        let dir3 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(
                dir3.path(),
                StoreOptions {
                    bulk_threshold: 2,
                    ..Default::default()
                },
            )
            .unwrap();
            store.set_failpoint(
                "prefixes-before-install",
                Some(Arc::new(|_| {
                    panic!("simulated crash after CURRENT switch before prefixes.json install")
                })),
            );
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut tx = store.write();
                let mut labels = std::collections::HashMap::new();
                let bulk: Vec<[Id; 4]> = (0..4)
                    .map(|i| {
                        let q = Quad::new(
                            NamedNode::new_unchecked(format!("http://example.org/b{i}")),
                            NamedNode::new_unchecked("http://example.org/p"),
                            Literal::from(i as i64),
                            GraphName::DefaultGraph,
                        );
                        tx.encode_quad(&q, &mut labels).unwrap()
                    })
                    .collect();
                tx.insert_bulk(bulk).unwrap();
                tx.stage_prefixes(BTreeMap::from([(
                    "bulkp".into(),
                    "http://example.org/bulkp/".into(),
                )]));
                let _ = tx.commit();
            }));
            assert!(panicked.is_err());
            assert!(dir3.path().join(STAGED_PREFIXES_FILE).is_file());
        }
        let reopened3 = Store::open(dir3.path(), Default::default()).unwrap();
        assert_eq!(reopened3.snapshot().len(), 4);
        assert_eq!(
            reopened3.prefixes().get("bulkp").map(String::as_str),
            Some("http://example.org/bulkp/")
        );
        assert!(!dir3.path().join(STAGED_PREFIXES_FILE).exists());

        // 4. Unknown format_version in `prefixes.staged.tmp` is refused cleanly on open.
        std::fs::write(
            dir3.path().join(STAGED_PREFIXES_FILE),
            br#"{"format_version":99,"commit_seq":1,"prefixes":{}}"#,
        )
        .unwrap();
        drop(reopened3);
        let err = match Store::open(dir3.path(), Default::default()) {
            Err(e) => e,
            Ok(_) => panic!("expected Unsupported error for unknown staged prefixes version"),
        };
        assert!(matches!(err, Error::Unsupported(_)), "{err:?}");
    }

    #[test]
    fn concurrent_add_prefixes_and_set_prefix_layer_preserve_disjointness_and_capacity() {
        let store = Arc::new(Store::in_memory(StoreOptions {
            max_prefixes: 4,
            ..Default::default()
        }));
        let s1 = store.clone();
        let s2 = store.clone();
        let t1 = std::thread::spawn(move || {
            for i in 0..200 {
                let mut m = BTreeMap::new();
                m.insert(format!("p{}", i % 4), format!("http://example.org/{i}/"));
                m.insert("shared".into(), "http://example.org/shared/".into());
                s1.add_prefixes(m).unwrap();
            }
        });
        let t2 = std::thread::spawn(move || {
            for i in 0..200 {
                let mut removed = BTreeSet::new();
                removed.insert("shared".into());
                removed.insert(format!("p{}", i % 4));
                s2.set_prefix_layer(BTreeMap::new(), removed).unwrap();
                let r = s2.removed_prefixes.lock();
                let p = s2.prefixes.lock();
                for k in r.iter() {
                    assert!(
                        !p.contains_key(k),
                        "prefix {k:?} became both bound and removed"
                    );
                }
                assert!(
                    p.len() + r.len() <= 4,
                    "combined prefix + removal count exceeded max_prefixes"
                );
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();
    }

    #[test]
    fn failed_prefix_stage_after_rename_cannot_attach_to_later_unrelated_commit() {
        use oxrdf::{GraphName, Literal, NamedNode, Quad};

        let insert_quad = |tx: &mut WriteTxn<'_>, n: i64| {
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked(format!("http://example.org/r48s{n}")),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(n),
                GraphName::DefaultGraph,
            );
            let id = tx.encode_quad(&q, &mut labels).unwrap();
            tx.insert(id).unwrap();
        };

        // 1. Post-rename staging error where cleanup succeeds: sidecar is durably cleared so
        //    an unrelated commit reusing that sequence number never inherits the refused
        //    prefixes on reopen.
        let dir1 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir1.path(), Default::default()).unwrap();
            {
                let _g = staged_prefix_test_hooks::install(staged_prefix_test_hooks::Faults {
                    fail_after_stage_rename: true,
                    ..Default::default()
                });
                let mut tx = store.write();
                insert_quad(&mut tx, 1);
                tx.stage_prefixes(BTreeMap::from([(
                    "aborted".into(),
                    "http://example.org/aborted/".into(),
                )]));
                assert!(tx.commit().is_err());
            }
            assert!(
                !dir1.path().join(STAGED_PREFIXES_FILE).exists(),
                "failed post-rename stage must clear prefixes.staged.tmp"
            );
            let mut unrelated = store.write();
            insert_quad(&mut unrelated, 2);
            unrelated.commit().unwrap();
        }
        let reopened1 = Store::open(dir1.path(), Default::default()).unwrap();
        assert_eq!(reopened1.snapshot().len(), 1);
        assert!(
            !reopened1.prefixes().contains_key("aborted"),
            "refused prefixes must not be recovered on an unrelated commit"
        );

        // 2. Post-rename staging error where cleanup ALSO fails: the writer is poisoned so no
        //    later unrelated commit can reuse the sequence number, and reopen discards the
        //    uncommitted sidecar.
        let dir2 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir2.path(), Default::default()).unwrap();
            {
                let _g = staged_prefix_test_hooks::install(staged_prefix_test_hooks::Faults {
                    fail_after_stage_rename: true,
                    fail_clear_staged: true,
                });
                let mut tx = store.write();
                insert_quad(&mut tx, 10);
                tx.stage_prefixes(BTreeMap::from([(
                    "ghost".into(),
                    "http://example.org/ghost/".into(),
                )]));
                assert!(tx.commit().is_err());
            }
            assert!(dir2.path().join(STAGED_PREFIXES_FILE).is_file());
            let mut unrelated = store.write();
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked("http://example.org/r48s11"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(11i64),
                GraphName::DefaultGraph,
            );
            let res = unrelated
                .encode_quad(&q, &mut labels)
                .and_then(|id| unrelated.insert(id))
                .and_then(|_| unrelated.commit());
            assert!(
                matches!(res, Err(Error::Poisoned)),
                "writer must be poisoned when staged prefix cleanup fails, got {res:?}"
            );
        }
        let reopened2 = Store::open(dir2.path(), Default::default()).unwrap();
        assert_eq!(reopened2.snapshot().len(), 0);
        assert!(!reopened2.prefixes().contains_key("ghost"));
        assert!(!dir2.path().join(STAGED_PREFIXES_FILE).exists());

        // 3. Tracked write with post-rename staging error + failed cleanup + successful
        //    `CommitIntent::retire`: writer MUST remain poisoned despite intent retirement
        //    succeeding, so no later data-only commit can reuse seq 1 and reopen discards
        //    the refused prefix sidecar.
        struct OkIntent(std::sync::atomic::AtomicU64);
        impl crate::guard::CommitIntent for OkIntent {
            fn persist(&self, _: u64) -> Result<()> {
                Ok(())
            }
            fn retire(&self, seq: u64) -> Result<()> {
                self.0.store(seq, Ordering::SeqCst);
                Ok(())
            }
        }
        let dir3 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir3.path(), Default::default()).unwrap();
            let intent = OkIntent(std::sync::atomic::AtomicU64::new(0));
            {
                let _g = staged_prefix_test_hooks::install(staged_prefix_test_hooks::Faults {
                    fail_after_stage_rename: true,
                    fail_clear_staged: true,
                });
                let mut tx = store.write();
                insert_quad(&mut tx, 20);
                tx.stage_prefixes(BTreeMap::from([(
                    "ghost-tracked".into(),
                    "http://example.org/ghost-tracked/".into(),
                )]));
                assert!(tx.commit_with_hook(Some(&intent)).is_err());
            }
            assert_eq!(intent.0.load(Ordering::SeqCst), 1);
            assert!(dir3.path().join(STAGED_PREFIXES_FILE).is_file());
            let mut unrelated = store.write();
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked("http://example.org/r48s21"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(21i64),
                GraphName::DefaultGraph,
            );
            let res = unrelated
                .encode_quad(&q, &mut labels)
                .and_then(|id| unrelated.insert(id))
                .and_then(|_| unrelated.commit());
            assert!(
                matches!(res, Err(Error::Poisoned)),
                "tracked write with failed staged-prefix rollback must keep writer poisoned, got {res:?}"
            );
        }
        let reopened3 = Store::open(dir3.path(), Default::default()).unwrap();
        assert_eq!(reopened3.snapshot().len(), 0);
        assert!(!reopened3.prefixes().contains_key("ghost-tracked"));
        assert!(!dir3.path().join(STAGED_PREFIXES_FILE).exists());
    }

    #[test]
    fn bulk_annotation_rollback_failure_keeps_writer_poisoned_and_reopen_discards() {
        use oxrdf::{GraphName, Literal, NamedNode, Quad};

        struct OkIntent(std::sync::atomic::AtomicU64);
        impl crate::guard::CommitIntent for OkIntent {
            fn persist(&self, _: u64) -> Result<()> {
                Ok(())
            }
            fn retire(&self, seq: u64) -> Result<()> {
                self.0.store(seq, Ordering::SeqCst);
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 1,
            commit_digests: false,
            ..Default::default()
        };
        let dataset_id = {
            let _g = crate::annotations::annotation_test_hooks::install(
                crate::annotations::annotation_test_hooks::Faults {
                    fail_sync: true,
                    fail_cut: true,
                    // Keep the abandoned tail intact across `Store::drop` so `Store::open`
                    // below genuinely exercises reopen-time truncation (as after a crash).
                    fail_trim: true,
                },
            );
            let store = Store::open(dir.path(), opts.clone()).unwrap();
            let dataset_id = store.dataset_id();
            let intent = OkIntent(std::sync::atomic::AtomicU64::new(0));
            {
                let write_opts = crate::guard::WriteOptions {
                    message: Some("abandoned bulk".into()),
                    ..Default::default()
                };
                let mut tx = store
                    .try_write_with(CommitKind::Transaction, write_opts)
                    .unwrap();
                let mut labels = std::collections::HashMap::new();
                let mut bulk = Vec::new();
                for i in 0..2i64 {
                    let q = Quad::new(
                        NamedNode::new_unchecked(format!("http://example.org/ann-bulk-{i}")),
                        NamedNode::new_unchecked("http://example.org/p"),
                        Literal::from(i),
                        GraphName::DefaultGraph,
                    );
                    bulk.push(tx.encode_quad(&q, &mut labels).unwrap());
                }
                tx.insert_bulk(bulk).unwrap();
                let err = tx
                    .commit_with_hook(Some(&intent))
                    .expect_err("injected annotation sync_data failure must abort bulk commit");
                assert!(matches!(err, Error::Io(_)), "{err:?}");
            }
            assert_eq!(intent.0.load(Ordering::SeqCst), 1);
            // The complete annotation record for seq 1 remains in `annotations.bin` because
            // the rollback cut failed.
            assert!(
                crate::annotations::seqs_of(dir.path(), dataset_id).is_some_and(|s| s.contains(&1)),
                "abandoned seq 1 annotation record should remain on disk after failed cut"
            );

            // A subsequent message-free WAL commit must NOT reuse seq 1 and inherit the
            // abandoned annotation: the writer must remain poisoned despite intent retirement.
            let mut next = store.write();
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked("http://example.org/ann-bulk-after"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(99i64),
                GraphName::DefaultGraph,
            );
            let res = next
                .encode_quad(&q, &mut labels)
                .and_then(|id| next.insert(id))
                .and_then(|_| next.commit());
            assert!(
                matches!(res, Err(Error::Poisoned)),
                "tracked bulk write with failed annotation rollback must keep writer poisoned, got {res:?}"
            );
            // Drop `store` while `fail_trim` is armed so `Store::drop` cannot trim the
            // abandoned tail before reopen.
            drop(store);
            dataset_id
        };

        // Confirm the abandoned seq 1 annotation record is still on disk after close and
        // before reopen, proving `Store::open` itself performs reopen-time truncation.
        assert!(
            crate::annotations::seqs_of(dir.path(), dataset_id).is_some_and(|s| s.contains(&1)),
            "abandoned seq 1 annotation record must survive close to test reopen-time truncation"
        );

        // Reopen truncates `annotations.bin` past the durable head (seq 0), discarding the
        // abandoned annotation record, so a fresh message-free commit at seq 1 has no message.
        let reopened = Store::open(dir.path(), opts).unwrap();
        assert_eq!(reopened.snapshot().len(), 0);
        assert_eq!(reopened.head_commit().seq, 0);
        assert!(reopened.annotation(1).is_none());
        assert!(
            !crate::annotations::seqs_of(dir.path(), reopened.dataset_id())
                .is_some_and(|s| s.contains(&1)),
            "reopen must truncate the abandoned seq 1 annotation record on disk"
        );

        let mut fresh = reopened.write();
        let mut labels = std::collections::HashMap::new();
        let q = Quad::new(
            NamedNode::new_unchecked("http://example.org/ann-bulk-reopen"),
            NamedNode::new_unchecked("http://example.org/p"),
            Literal::from(100i64),
            GraphName::DefaultGraph,
        );
        let id = fresh.encode_quad(&q, &mut labels).unwrap();
        fresh.insert(id).unwrap();
        let receipt = fresh.commit().unwrap();
        assert_eq!(receipt.commit.seq, 1);
        assert!(reopened.annotation(1).is_none());
    }

    #[test]
    fn control_only_txn_staged_prefixes_align_with_refusal_and_publication() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        store.enable_control().unwrap();

        // 1. Refused control-only transaction must NOT persist or expose staged prefixes.
        store.refuse_next_control_frame(|| Error::Cancelled);
        {
            let cap = store.control_writer(ControlOwner::Jobs).unwrap();
            let mut tx = store.write();
            tx.set_control(cap).unwrap();
            tx.control_put(b"jobs/refused", Arc::from(&b"no"[..]))
                .unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "refusedp".into(),
                "http://example.org/refused/".into(),
            )]));
            assert!(matches!(tx.commit(), Err(Error::Cancelled)));
        }
        assert!(!store.prefixes().contains_key("refusedp"));
        assert!(!dir.path().join("prefixes.json").exists());
        assert!(!dir.path().join(STAGED_PREFIXES_FILE).exists());

        // 2. Successful control-only transaction publishes both control key and prefixes.
        {
            let cap = store.control_writer(ControlOwner::Jobs).unwrap();
            let mut tx = store.write();
            tx.set_control(cap).unwrap();
            tx.control_put(b"jobs/ok", Arc::from(&b"yes"[..])).unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "okp".into(),
                "http://example.org/ok/".into(),
            )]));
            let receipt = tx.commit().unwrap();
            assert!(!receipt.committed);
        }
        assert_eq!(
            store.prefixes().get("okp").map(String::as_str),
            Some("http://example.org/ok/")
        );
        assert!(!dir.path().join(STAGED_PREFIXES_FILE).exists());

        // 3. Crash after control-only frame append and before prefixes.json install reconciles
        //    on reopen.
        store.set_failpoint(
            "prefixes-before-install",
            Some(Arc::new(|_| {
                panic!("simulated crash after control-only append before prefix install")
            })),
        );
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let cap = store.control_writer(ControlOwner::Jobs).unwrap();
            let mut tx = store.write();
            tx.set_control(cap).unwrap();
            tx.control_put(b"jobs/crash", Arc::from(&b"durable"[..]))
                .unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "ctrlp".into(),
                "http://example.org/ctrl/".into(),
            )]));
            let _ = tx.commit();
        }));
        assert!(panicked.is_err());
        assert!(dir.path().join(STAGED_PREFIXES_FILE).is_file());
        drop(store);

        let reopened = Store::open(dir.path(), Default::default()).unwrap();
        assert_eq!(
            reopened.prefixes().get("ctrlp").map(String::as_str),
            Some("http://example.org/ctrl/")
        );
        assert!(!reopened.prefixes().contains_key("refusedp"));
        assert!(!dir.path().join(STAGED_PREFIXES_FILE).exists());
    }

    #[test]
    fn unknown_staged_prefixes_version_refuses_open_before_wal_tail_truncation() {
        use oxrdf::{GraphName, Literal, NamedNode, Quad};

        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path(), Default::default()).unwrap();
            let mut tx = store.write();
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked("http://example.org/s"),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(1i64),
                GraphName::DefaultGraph,
            );
            let id = tx.encode_quad(&q, &mut labels).unwrap();
            tx.insert(id).unwrap();
            tx.commit().unwrap();
        }
        let gen_name = std::fs::read_to_string(dir.path().join("CURRENT"))
            .unwrap()
            .trim()
            .to_string();
        let wal_path = dir.path().join(&gen_name).join("wal.log");
        // Append a torn tail byte that WAL repair would truncate if open progressed past
        // staged-prefix version preflight.
        {
            let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
            std::io::Write::write_all(&mut f, &[0xAB, 0xCD, 0xEF]).unwrap();
        }
        let wal_bytes_before = std::fs::read(&wal_path).unwrap();
        std::fs::write(
            dir.path().join(STAGED_PREFIXES_FILE),
            br#"{"format_version":99,"commit_seq":1,"prefixes":{}}"#,
        )
        .unwrap();

        let err = match Store::open(dir.path(), Default::default()) {
            Err(e) => e,
            Ok(_) => panic!("expected Unsupported error for unknown staged prefixes version"),
        };
        assert!(matches!(err, Error::Unsupported(_)), "{err:?}");
        let wal_bytes_after = std::fs::read(&wal_path).unwrap();
        assert_eq!(
            wal_bytes_after, wal_bytes_before,
            "unknown staged prefixes version must refuse open before modifying wal.log"
        );
    }

    #[test]
    fn staged_prefix_cleanup_failure_fences_standalone_mutators_until_reopen() {
        use oxrdf::{GraphName, Literal, NamedNode, Quad};

        let insert_quad = |tx: &mut WriteTxn<'_>, n: i64| {
            let mut labels = std::collections::HashMap::new();
            let q = Quad::new(
                NamedNode::new_unchecked(format!("http://example.org/r54s{n}")),
                NamedNode::new_unchecked("http://example.org/p"),
                Literal::from(n),
                GraphName::DefaultGraph,
            );
            let id = tx.encode_quad(&q, &mut labels).unwrap();
            tx.insert(id).unwrap();
        };

        // 1. Durable quad commit whose post-install sidecar cleanup fails: standalone prefix
        //    mutators must refuse with Poisoned so reopen cannot overwrite an acknowledged edit.
        let dir1 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir1.path(), Default::default()).unwrap();
            store
                .set_prefix("keep", "http://example.org/keep/")
                .unwrap();
            {
                let _g = staged_prefix_test_hooks::install(staged_prefix_test_hooks::Faults {
                    fail_clear_staged: true,
                    ..Default::default()
                });
                let mut tx = store.write();
                insert_quad(&mut tx, 1);
                tx.stage_prefixes(BTreeMap::from([(
                    "txp".into(),
                    "http://example.org/txp/".into(),
                )]));
                assert!(tx.commit().is_err());
            }
            assert!(dir1.path().join(STAGED_PREFIXES_FILE).is_file());
            assert!(matches!(
                store.set_prefix("later", "http://example.org/later/"),
                Err(Error::Poisoned)
            ));
            assert!(matches!(store.remove_prefix("keep"), Err(Error::Poisoned)));
            assert!(matches!(
                store.add_prefixes(BTreeMap::from([(
                    "addp".into(),
                    "http://example.org/add/".into(),
                )])),
                Err(Error::Poisoned)
            ));
            assert!(matches!(
                store.set_prefix_layer(BTreeMap::new(), BTreeSet::new()),
                Err(Error::Poisoned)
            ));
        }
        let reopened1 = Store::open(dir1.path(), Default::default()).unwrap();
        assert_eq!(reopened1.snapshot().len(), 1);
        assert_eq!(
            reopened1.prefixes().get("txp").map(String::as_str),
            Some("http://example.org/txp/")
        );
        assert_eq!(
            reopened1.prefixes().get("keep").map(String::as_str),
            Some("http://example.org/keep/")
        );
        assert!(!reopened1.prefixes().contains_key("later"));
        assert!(!dir1.path().join(STAGED_PREFIXES_FILE).exists());

        // 2. Durable control-only commit whose post-install sidecar cleanup fails: standalone
        //    prefix mutators must likewise refuse with Poisoned, and reopen reconciles cleanly.
        let dir2 = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir2.path(), Default::default()).unwrap();
            store.enable_control().unwrap();
            {
                let _g = staged_prefix_test_hooks::install(staged_prefix_test_hooks::Faults {
                    fail_clear_staged: true,
                    ..Default::default()
                });
                let cap = store.control_writer(ControlOwner::Jobs).unwrap();
                let mut tx = store.write();
                tx.set_control(cap).unwrap();
                tx.control_put(b"jobs/cleanup-fail", Arc::from(&b"ok"[..]))
                    .unwrap();
                tx.stage_prefixes(BTreeMap::from([(
                    "ctrltx".into(),
                    "http://example.org/ctrltx/".into(),
                )]));
                assert!(tx.commit().is_err());
            }
            assert!(dir2.path().join(STAGED_PREFIXES_FILE).is_file());
            assert!(matches!(
                store.set_prefix("later", "http://example.org/later/"),
                Err(Error::Poisoned)
            ));
        }
        let reopened2 = Store::open(dir2.path(), Default::default()).unwrap();
        assert_eq!(
            reopened2.prefixes().get("ctrltx").map(String::as_str),
            Some("http://example.org/ctrltx/")
        );
        assert!(!reopened2.prefixes().contains_key("later"));
        assert!(!dir2.path().join(STAGED_PREFIXES_FILE).exists());
    }

    #[test]
    fn staged_prefixes_v1_and_v2_version_contract_and_reader_fence() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        store.enable_control().unwrap();

        // Trigger crash after staging a control-only v2 sidecar so it stays on disk.
        store.set_failpoint(
            "prefixes-before-install",
            Some(Arc::new(|_| panic!("simulated crash before install"))),
        );
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let cap = store.control_writer(ControlOwner::Jobs).unwrap();
            let mut tx = store.write();
            tx.set_control(cap).unwrap();
            tx.control_put(b"jobs/v2", Arc::from(&b"ok"[..])).unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "v2p".into(),
                "http://example.org/v2p/".into(),
            )]));
            let _ = tx.commit();
        }));
        assert!(panicked.is_err());
        drop(store);

        // Sidecar must carry format_version 2 and `dataset.json` must require reader 10,
        // fencing older binaries (reader <= 9) before WAL repair or catalog open.
        let staged_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(STAGED_PREFIXES_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            staged_json["format_version"],
            STAGED_PREFIXES_FORMAT_VERSION
        );
        assert!(staged_json["control_seq"].as_u64().is_some());

        let ds_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("dataset.json")).unwrap())
                .unwrap();
        assert!(
            ds_json["minimumReader"].as_u64().unwrap() >= u64::from(STAGED_PREFIXES_V2_READER),
            "dataset.json must raise minimumReader before writing v2 staged prefixes: {ds_json}"
        );
        assert!(
            matches!(
                commit::check_dataset_value_as(&ds_json, STAGED_PREFIXES_V2_READER - 1),
                Err(Error::Unsupported(_))
            ),
            "older reader (<= 9) must refuse dataset with v2 staged prefixes before startup writes"
        );

        // Current build recovers v2 cleanly.
        let reopened = Store::open(dir.path(), Default::default()).unwrap();
        assert_eq!(
            reopened.prefixes().get("v2p").map(String::as_str),
            Some("http://example.org/v2p/")
        );
        drop(reopened);

        // A v1 sidecar illegally carrying `control_seq` must be rejected as corrupt.
        std::fs::write(
            dir.path().join(STAGED_PREFIXES_FILE),
            br#"{"format_version":1,"commit_seq":0,"control_seq":1,"prefixes":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            Store::open(dir.path(), Default::default()),
            Err(Error::Corrupt(_))
        ));

        // A v2 sidecar missing `control_seq` or carrying `"control_seq": null` must be
        // rejected as corrupt during preflight BEFORE WAL repair and must never replay
        // an uncommitted prefix map as a quad commit.
        let wal_path = dir.path().join("wal.log");
        let orig_wal = std::fs::read(&wal_path).unwrap_or_default();
        let mut torn_wal = orig_wal.clone();
        torn_wal.extend_from_slice(b"torn-tail-bytes");
        std::fs::write(&wal_path, &torn_wal).unwrap();
        let orig_prefixes = std::fs::read(dir.path().join("prefixes.json")).unwrap();
        for bad_v2 in [
            br#"{"format_version":2,"commit_seq":0,"prefixes":{"uncommitted":"http://example.org/u/"}}"#.as_slice(),
            br#"{"format_version":2,"commit_seq":0,"control_seq":null,"prefixes":{"uncommitted":"http://example.org/u/"}}"#.as_slice(),
        ] {
            std::fs::write(dir.path().join(STAGED_PREFIXES_FILE), bad_v2).unwrap();
            assert!(
                matches!(
                    Store::open(dir.path(), Default::default()),
                    Err(Error::Corrupt(_))
                ),
                "v2 sidecar without integer control_seq must be rejected as corrupt"
            );
            assert_eq!(
                std::fs::read(&wal_path).unwrap(),
                torn_wal,
                "corrupt v2 sidecar must fail preflight before WAL repair"
            );
            assert_eq!(
                std::fs::read(dir.path().join("prefixes.json")).unwrap(),
                orig_prefixes,
                "corrupt v2 sidecar must never replace prefixes.json"
            );
        }
        std::fs::write(&wal_path, &orig_wal).unwrap();

        // A valid v1 sidecar (without `control_seq`) remains readable and reconciles cleanly.
        std::fs::write(
            dir.path().join(STAGED_PREFIXES_FILE),
            br#"{"format_version":1,"commit_seq":0,"prefixes":{"v1p":"http://example.org/v1p/"}}"#,
        )
        .unwrap();
        let reopened_v1 = Store::open(dir.path(), Default::default()).unwrap();
        assert_eq!(
            reopened_v1.prefixes().get("v1p").map(String::as_str),
            Some("http://example.org/v1p/")
        );
        assert!(!dir.path().join(STAGED_PREFIXES_FILE).exists());
    }

    #[test]
    fn apply_patch_refuses_when_prefixes_poisoned_after_caught_panic() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        store.enable_control().unwrap();

        store.set_failpoint(
            "prefixes-before-install",
            Some(Arc::new(|_| {
                panic!("simulated panic during prefix install")
            })),
        );
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let cap = store.control_writer(ControlOwner::Jobs).unwrap();
            let mut tx = store.write();
            tx.set_control(cap).unwrap();
            tx.control_put(b"jobs/panic", Arc::from(&b"ok"[..]))
                .unwrap();
            tx.stage_prefixes(BTreeMap::from([(
                "p1".into(),
                "http://example.org/p1/".into(),
            )]));
            let _ = tx.commit();
        }));
        assert!(panicked.is_err());

        let patch = b"TX .\nPA \"late\" <http://example.org/late/> .\nTC .\n";
        let res = store.apply_patch(patch.as_slice(), &Default::default());
        assert!(
            matches!(res, Err(Error::Poisoned)),
            "expected Err(Error::Poisoned) from apply_patch after prefixes_poisoned, got {res:?}"
        );
        assert!(
            !store.prefixes().contains_key("late"),
            "apply_patch must not mutate prefixes after prefixes_poisoned is set"
        );
    }

    #[test]
    fn unknown_staged_prefixes_version_in_branch_refuses_main_open_before_wal_repair() {
        use oxrdf::{GraphName, Literal, NamedNode, Quad};

        for retained in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("db");
            let branch_id = {
                let store = Store::open(&root, Default::default()).unwrap();
                let mut tx = store.write();
                let mut labels = std::collections::HashMap::new();
                let q = Quad::new(
                    NamedNode::new_unchecked("http://example.org/s"),
                    NamedNode::new_unchecked("http://example.org/p"),
                    Literal::from(1i64),
                    GraphName::DefaultGraph,
                );
                let id = tx.encode_quad(&q, &mut labels).unwrap();
                tx.insert(id).unwrap();
                tx.commit().unwrap();
                let b = store.create_branch("bad", &Default::default()).unwrap();
                if retained {
                    store
                        .create_branch(
                            "child",
                            &crate::branch::BranchOptions {
                                from: "bad".into(),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    store
                        .delete_branch_with(
                            "bad",
                            &crate::branch::DeleteOptions {
                                force: true,
                                reparent: true,
                                release_holds: false,
                            },
                        )
                        .unwrap();
                }
                b.id
            };

            let gen_name = std::fs::read_to_string(root.join("CURRENT"))
                .unwrap()
                .trim()
                .to_string();
            let wal_path = root.join(&gen_name).join("wal.log");
            {
                let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
                std::io::Write::write_all(&mut f, &[0xDE, 0xAD, 0xBE]).unwrap();
            }
            let wal_bytes_before = std::fs::read(&wal_path).unwrap();

            let branch_dir = root.join("branches").join(branch_id.to_string());
            assert!(branch_dir.is_dir());
            std::fs::write(
                branch_dir.join(STAGED_PREFIXES_FILE),
                br#"{"format_version":99,"commit_seq":1,"prefixes":{}}"#,
            )
            .unwrap();

            let err = match Store::open(&root, Default::default()) {
                Err(e) => e,
                Ok(_) => panic!(
                    "expected Unsupported error for unsupported staged prefixes in branch (retained={retained})"
                ),
            };
            assert!(matches!(err, Error::Unsupported(_)), "{err:?}");
            assert!(err.to_string().contains(&branch_id.to_string()), "{err}");
            assert_eq!(
                std::fs::read(&wal_path).unwrap(),
                wal_bytes_before,
                "branch staged-prefix preflight must refuse before modifying main wal.log (retained={retained})"
            );
        }
    }

    #[test]
    fn replace_graph_bulk_rebuilds_drops_rolls_back_and_persists_reifiers() {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        };
        let graph_iri = "urn:g:inferred";
        let other_iri = "urn:g:other";

        {
            let store = Store::open(dir.path(), opts.clone()).unwrap();
            let mut txn = store.write();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(graph_iri)))
                .unwrap();
            let other = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(other_iri)))
                .unwrap();
            let s1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s1")))
                .unwrap();
            let s2 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s2")))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let o1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o1")))
                .unwrap();
            let o2 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o2")))
                .unwrap();
            txn.insert([s1, p, o1, g]).unwrap();
            txn.insert([s2, p, o2, g]).unwrap();
            txn.insert([s1, p, o1, other]).unwrap();
            txn.commit().unwrap();

            // Uncommitted `replace_graph_bulk` rolls back cleanly when dropped.
            {
                let mut aborted = store.write();
                let g = aborted
                    .intern(&Term::NamedNode(NamedNode::new_unchecked(graph_iri)))
                    .unwrap();
                aborted.replace_graph_bulk(g, Vec::new()).unwrap();
                assert_eq!(aborted.staged_bulk_drop_graphs(), &[g]);
            }
            let snap_after_abort = store.snapshot();
            let g_id = snap_after_abort.lookup_iri(graph_iri).unwrap();
            assert_eq!(snap_after_abort.count(Perm::Gspo, &[g_id.0]).unwrap(), 2);

            // Committed `replace_graph_bulk` replaces `g` with new quads (including `rdf:reifies`)
            // while leaving `other` untouched.
            let gen_before = snap_after_abort.generation.uid;
            let mut txn = store.write();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(graph_iri)))
                .unwrap();
            let r = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:r")))
                .unwrap();
            let reifies = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(
                    crate::reifiers::RDF_REIFIES,
                )))
                .unwrap();
            let tt = txn
                .intern(&Term::Triple(Box::new(oxrdf::Triple::new(
                    NamedNode::new_unchecked("urn:ts"),
                    NamedNode::new_unchecked("urn:tp"),
                    NamedNode::new_unchecked("urn:to"),
                ))))
                .unwrap();
            let s3 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s3")))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let o3 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o3")))
                .unwrap();
            txn.replace_graph_bulk(g, vec![[r, reifies, tt, g], [s3, p, o3, g]])
                .unwrap();
            let receipt = txn.commit().unwrap();
            assert!(receipt.committed);
            let snap = store.snapshot();
            assert_ne!(snap.generation.uid, gen_before);
            let g_id = snap.lookup_iri(graph_iri).unwrap();
            let other_id = snap.lookup_iri(other_iri).unwrap();
            assert_eq!(snap.count(Perm::Gspo, &[g_id.0]).unwrap(), 2);
            assert_eq!(snap.count(Perm::Gspo, &[other_id.0]).unwrap(), 1);
            assert!(snap.generation.reifiers.is_indexed());
        }

        // Reopen persistent store and verify durability + bulk emptying (`replace_graph_bulk(g, [])`).
        let reopened = Store::open(dir.path(), opts).unwrap();
        let snap = reopened.snapshot();
        let g_id = snap.lookup_iri(graph_iri).unwrap();
        let other_id = snap.lookup_iri(other_iri).unwrap();
        assert_eq!(snap.count(Perm::Gspo, &[g_id.0]).unwrap(), 2);
        assert_eq!(snap.count(Perm::Gspo, &[other_id.0]).unwrap(), 1);
        assert!(snap.generation.reifiers.is_indexed());

        let mut txn = reopened.write();
        let g = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(graph_iri)))
            .unwrap();
        txn.replace_graph_bulk(g, Vec::new()).unwrap();
        assert!(txn.commit().unwrap().committed);
        let snap_empty = reopened.snapshot();
        assert!(
            snap_empty
                .lookup_iri(graph_iri)
                .is_none_or(|id| snap_empty.count(Perm::Gspo, &[id.0]).unwrap() == 0)
        );
        let other_id = snap_empty.lookup_iri(other_iri).unwrap();
        assert_eq!(snap_empty.count(Perm::Gspo, &[other_id.0]).unwrap(), 1);
    }

    #[test]
    fn replace_graph_bulk_intra_txn_ordering_and_mixed_counts() {
        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        let g_iri = "urn:g:target";
        let other_iri = "urn:g:other";

        // Seed 2 committed quads in `g` and 1 in `other`.
        {
            let mut txn = store.write();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(g_iri)))
                .unwrap();
            let other = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(other_iri)))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let s1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s1")))
                .unwrap();
            let s2 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s2")))
                .unwrap();
            let o = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o")))
                .unwrap();
            txn.insert([s1, p, o, g]).unwrap();
            txn.insert([s2, p, o, g]).unwrap();
            txn.insert([s1, p, o, other]).unwrap();
            txn.commit().unwrap();
        }

        // Case 1: `insert` + `insert_bulk` in `g`, then `replace_graph_bulk(g, [C1, C2])`,
        // then smaller `replace_graph_bulk(g, [C1])` (below threshold, stays on bulk path),
        // then `insert(D in g)` and `delete(C1 in g)`.
        let receipt = {
            let mut txn = store.write();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(g_iri)))
                .unwrap();
            let other = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(other_iri)))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let o = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o")))
                .unwrap();
            let staged_x = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:stagedX")))
                .unwrap();
            let bulk_old = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:bulkOld")))
                .unwrap();
            let bulk_other = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:bulkOther")))
                .unwrap();
            let c1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:c1")))
                .unwrap();
            let c2 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:c2")))
                .unwrap();
            let d = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:d")))
                .unwrap();

            // Staged delta insert + bulk inserts before `replace_graph_bulk`.
            txn.insert([staged_x, p, o, g]).unwrap();
            txn.insert_bulk(vec![[bulk_old, p, o, g], [bulk_other, p, o, other]])
                .unwrap();

            // Replace `g` with [C1, C2], then replace again with [C1] (size <= bulk_threshold).
            txn.replace_graph_bulk(g, vec![[c1, p, o, g], [c2, p, o, g]])
                .unwrap();
            txn.replace_graph_bulk(g, vec![[c1, p, o, g]]).unwrap();

            // Subsequent per-quad insert and delete on `g`.
            assert!(txn.insert([d, p, o, g]).unwrap());
            assert!(!txn.insert([d, p, o, g]).unwrap());
            assert!(txn.delete([c1, p, o, g]).unwrap());
            assert!(!txn.delete([c1, p, o, g]).unwrap());
            assert!(txn.contains(&[d, p, o, g]).unwrap());
            assert!(!txn.contains(&[c1, p, o, g]).unwrap());

            txn.commit().unwrap()
        };

        // Commit counts: 2 committed quads dropped from `g` (not 3 including `staged_x`),
        // 2 quads added (`d` in `g`, `bulk_other` in `other`), final total = 3.
        assert_eq!(receipt.commit.deleted, 2);
        assert_eq!(receipt.commit.inserted, 2);
        assert_eq!(receipt.commit.quads, 3);

        let snap = store.snapshot();
        let g = snap.lookup_iri(g_iri).unwrap();
        let other = snap.lookup_iri(other_iri).unwrap();
        let p = snap.lookup_iri("urn:p").unwrap();
        let o = snap.lookup_iri("urn:o").unwrap();
        let d = snap.lookup_iri("urn:d").unwrap();
        let bulk_other = snap.lookup_iri("urn:bulkOther").unwrap();
        assert_eq!(snap.count(Perm::Gspo, &[g.0]).unwrap(), 1);
        assert!(snap.contains(&[d, p, o, g]).unwrap());
        assert_eq!(snap.count(Perm::Gspo, &[other.0]).unwrap(), 2);
        assert!(snap.contains(&[bulk_other, p, o, other]).unwrap());
    }

    #[test]
    fn replace_graph_bulk_guard_sees_pre_txn_base_and_preview_keeps_unrelated_deletes() {
        use crate::guard::{CommitGuard, GuardMode, GuardStatus, Severity, ValidationSummary};
        use std::sync::atomic::AtomicU64;

        struct BaseCheckingGuard {
            seen_base_len: AtomicU64,
            seen_candidate_len: AtomicU64,
        }

        impl CommitGuard for BaseCheckingGuard {
            fn check(&self, c: &crate::guard::Candidate<'_>) -> Result<ValidationSummary> {
                self.seen_base_len.store(c.base.len(), Ordering::Relaxed);
                self.seen_candidate_len
                    .store(c.view.len(), Ordering::Relaxed);
                Ok(ValidationSummary::empty(
                    GuardStatus::Passed,
                    GuardMode::Reject,
                    Severity::Violation,
                ))
            }

            fn describe(&self) -> String {
                "base-checking-guard".into()
            }
        }

        let store = Store::in_memory(StoreOptions {
            bulk_threshold: 1,
            ..Default::default()
        });
        let g_iri = "urn:g:bulk";
        let other_iri = "urn:g:other";
        {
            let mut txn = store.write();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(g_iri)))
                .unwrap();
            let other = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(other_iri)))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let s1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s1")))
                .unwrap();
            let s2 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s2")))
                .unwrap();
            let o = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o")))
                .unwrap();
            txn.insert([s1, p, o, g]).unwrap();
            txn.insert([s2, p, o, g]).unwrap();
            txn.insert([s1, p, o, other]).unwrap();
            txn.commit().unwrap();
        }
        assert_eq!(store.snapshot().len(), 3);

        let guard = Arc::new(BaseCheckingGuard {
            seen_base_len: AtomicU64::new(u64::MAX),
            seen_candidate_len: AtomicU64::new(u64::MAX),
        });
        store.set_guard(Some(guard.clone()));

        // Dry-run mixing a per-quad delete in `other` with `replace_graph_bulk` on `g`.
        {
            let opts = crate::guard::WriteOptions {
                dry_run: Some(crate::preview::DryRun::default()),
                ..Default::default()
            };
            let mut txn = store.write_with(CommitKind::Transaction, opts);
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(g_iri)))
                .unwrap();
            let other = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(other_iri)))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let s1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s1")))
                .unwrap();
            let s3 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s3")))
                .unwrap();
            let s4 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s4")))
                .unwrap();
            let o = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o")))
                .unwrap();
            txn.delete([s1, p, o, other]).unwrap();
            txn.replace_graph_bulk(g, vec![[s3, p, o, g], [s4, p, o, g]])
                .unwrap();
            let err = txn.commit().expect_err("dry run returns Error::DryRun");
            let Error::DryRun(preview) = err else {
                panic!("expected DryRun, got {err:?}");
            };
            // Guard saw committed pre-transaction `base` (len == 3), NOT delta-bearing `view` (len == 2).
            assert_eq!(guard.seen_base_len.load(Ordering::Relaxed), 3);
            assert_eq!(guard.seen_candidate_len.load(Ordering::Relaxed), 2);
            // Preview preserves the delete tally on unrelated graph `other`.
            let other_change = preview
                .graphs
                .iter()
                .find(|gc| gc.graph == GraphName::NamedNode(NamedNode::new_unchecked(other_iri)))
                .expect("unrelated graph delete must appear in dry-run preview");
            assert_eq!(other_change.deleted, 1);
            assert_eq!(other_change.inserted, 0);
        }
    }

    #[test]
    fn replace_graph_bulk_after_delete_records_deleted_row_in_bounded_changelog() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                bulk_threshold: 1,
                change_log: true,
                ..Default::default()
            },
        )
        .unwrap();
        let g_iri = "urn:g:changelog";

        // Commit 1: seed two rows in `G`.
        let r1 = {
            let mut txn = store.write();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(g_iri)))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let s1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s1")))
                .unwrap();
            let s2 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s2")))
                .unwrap();
            let o = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o")))
                .unwrap();
            txn.insert([s1, p, o, g]).unwrap();
            txn.insert([s2, p, o, g]).unwrap();
            txn.commit().unwrap()
        };

        // Commit 2: delete committed row `s1` in `G`, then call `replace_graph_bulk(G, [s3, s4])`.
        let r2 = {
            let mut txn = store.write();
            let g = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked(g_iri)))
                .unwrap();
            let p = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:p")))
                .unwrap();
            let s1 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s1")))
                .unwrap();
            let s3 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s3")))
                .unwrap();
            let s4 = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:s4")))
                .unwrap();
            let o = txn
                .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:o")))
                .unwrap();
            assert!(txn.delete([s1, p, o, g]).unwrap());
            txn.replace_graph_bulk(g, vec![[s3, p, o, g], [s4, p, o, g]])
                .unwrap();
            txn.commit().unwrap()
        };

        // Bounded changelog must record exact history including the `s1` deletion that
        // occurred before `replace_graph_bulk` reverted `self.log`.
        let page = store
            .changes(r1.commit.seq, &crate::store::ChangesOptions::default())
            .unwrap();
        assert_eq!(page.commits.len(), 1);
        let entry = &page.commits[0];
        assert_eq!(entry.commit.seq, r2.commit.seq);
        assert!(entry.complete(), "bounded changelog entry must be complete");
        let removed: Vec<String> = entry
            .iter()
            .filter(|(op, _)| *op == crate::store::DiffOp::Remove)
            .map(|(_, q)| q.subject.to_string())
            .collect();
        let added: Vec<String> = entry
            .iter()
            .filter(|(op, _)| *op == crate::store::DiffOp::Add)
            .map(|(_, q)| q.subject.to_string())
            .collect();
        assert_eq!(
            removed,
            vec!["<urn:s1>".to_string(), "<urn:s2>".to_string()]
        );
        assert_eq!(added, vec!["<urn:s3>".to_string(), "<urn:s4>".to_string()]);
    }
}
