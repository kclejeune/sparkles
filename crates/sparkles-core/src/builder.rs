//! Bulk index builder (QLever `IndexImpl::createFromFiles` pipeline, TDB2 `xloader` role).
//!
//! 1. **Parse & encode** (parallel): each parser chunk owns an [`Encoder`] that maps
//!    terms to inline ids / blank-node ids, or to *batch-local* ids for vocabulary terms.
//!    Every `batch_quads` quads, the batch's distinct keys are sorted and written as a
//!    partial vocabulary (front-coded and compressed blocks, see
//!    [`vocabmerge::write_partial`]) together with the batch's quads (compressed blocks
//!    of columns, in the format of a sorted run). Keys that recur across batches are
//!    kept in memory and written once, as one more partial vocabulary (see [`hotkeys`]).
//! 2. **Vocabulary merge**: k-way merge of all partial vocabularies into the sorted,
//!    front-coded base vocabulary; per-batch `rank → global id` maps are written
//!    along the way as delta-coded records (see [`vocabmerge::Maps`]).
//! 3. **Remap and sort**: the batches are read once, in chunks of `sort_mem_quads`
//!    quads, and remapped to global ids in parallel. Each chunk gives SPO, OSP and PSO
//!    (and GSPO with named graphs). PSO can reuse the SPO sort. Each is written as a
//!    compressed sorted run per order (see [`runs`]). Input that fits into the budget is
//!    one chunk, kept in memory.
//! 4. **Permutations**: the runs of each order are merged in bounded key ranges
//!    and streamed into its permutation. The order's partner permutation (SOP from SPO, OPS
//!    from OSP, POS from PSO) shares its first column and is produced from the same
//!    stream by sorting each run of that column (QLever builds its permutations in
//!    these pairs). Without named graphs GSPO is SPO behind the one graph. Writers run
//!    in threads of their own. Statistics for the planner are gathered on the way.

pub(crate) mod binary;
pub use binary::Sets;
mod codec;
pub mod correlations;
mod hotkeys;
mod iostat;
mod keysort;
mod labels;
mod lines;
pub(crate) mod memory;
#[doc(hidden)]
pub use memory::{capacity as memory_capacity, headroom as memory_headroom};
#[cfg(test)]
mod equivalence;
mod positional;
mod predicate;
pub mod quad_runs;
mod ranges;
mod runs;
mod sort;
pub(crate) mod stats_collector;
use stats_collector::StatsCollector;
mod vocabmerge;

pub use labels::LabelScope;
use memory::BuildPlan;
pub use quad_runs::{
    DEFAULT_MAX_BLOCK_ROWS, DEFAULT_MAX_MERGE_FAN_IN, DEFAULT_MAX_RUN_QUADS,
    DEFAULT_MERGE_IO_BUF_BYTES, QuadRunOptions, SortedKeyIter, SortedQuadIter, SortedQuadRuns,
    SortedQuadSpooler, compaction_working_set_bytes, replay_working_set_bytes,
};

use crate::error::{Error, Result};
use crate::format6::writer::full::{Full, Output};
use crate::id::{self, Id, Tag};
use crate::index::{Key, Perm, PermWriter};
use crate::io::{QuadSink, Source};
use crate::sparql::cdt;
use crate::store::QuadKey;
use crate::task::{LoadPhase, LoadTracker};
use crate::vocab::Vocab;
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term};
use parking_lot::Mutex;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct BuildOptions {
    /// Worker limit. Zero selects the offline or server policy at admission.
    pub threads: usize,
    /// Working-set memory budget for the bulk build, in bytes (`None`: derived
    /// automatically from physical or cgroup memory capacity).
    pub memory_budget: Option<u64>,
    /// Test-only override for quads per partial vocabulary batch.
    #[cfg(test)]
    pub(crate) batch_quads: Option<usize>,
    /// Test-only override for distinct vocabulary key bytes per batch.
    #[cfg(test)]
    pub(crate) batch_key_bytes: Option<usize>,
    /// Test-only override for max quads sorted in memory at once.
    #[cfg(test)]
    pub(crate) sort_mem_quads: Option<usize>,
    /// Test-only override for recurring hot-key memory.
    #[cfg(test)]
    pub(crate) hot_key_bytes: Option<usize>,
    /// First blank node id to allocate.
    pub first_bnode: u64,
    /// Build the predicate patterns (`patterns.bin`, see [`crate::patterns`]).
    pub patterns: bool,
    /// Memory for the map of distinct predicate patterns while the build collects them.
    /// Past it the generation is built without patterns, and the reason is recorded.
    pub pattern_bytes: usize,
    /// How the vocabulary stores its keys' suffixes. [`VocabCodec::Fsst`] makes the
    /// generation format 5 (`fsst-vocab`). `None` is [`VocabCodec::default`] for a new database, and
    /// the codec of the generation it replaces for a compaction or a bulk commit.
    pub vocab_codec: Option<VocabCodec>,
    /// The index format of the first generation built over an empty base index of a
    /// persistent dataset. `None` is [`IndexFormat::process_default`]. A dataset whose
    /// base already holds data keeps the format of the generation it replaces.
    pub index_format: Option<IndexFormat>,
    /// Distinct node signatures the node-set pass counts exactly at most
    /// ([`correlations::MAX_NODE_SETS_SEEN`] by default). If the subject
    /// candidates exhaust their byte allowance, the node pass caps candidates at
    /// [`correlations::MAX_NODE_SETS`]. When either the count or the byte
    /// allowance for distinct signatures runs out, a sketch selects up to
    /// [`correlations::MAX_NODE_SETS`] candidates within this count limit.
    /// The byte allowance is independent of the thread count.
    pub node_sets_seen: usize,
}

impl BuildOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn worker_limit(&self, online: bool) -> usize {
        use sparkles_budget::cpu::CpuProfile;
        let profile = if online {
            CpuProfile::BackgroundOnline
        } else {
            CpuProfile::BatchOffline
        };
        profile.with_override(self.threads).threads()
    }

    pub fn with_threads(mut self, threads: usize) -> Self {
        self.threads = threads;
        self
    }

    pub fn with_memory_budget(mut self, bytes: u64) -> Self {
        self.memory_budget = Some(bytes);
        self
    }

    pub fn with_patterns(mut self, patterns: bool) -> Self {
        self.patterns = patterns;
        self
    }

    pub fn with_vocab_codec(mut self, codec: VocabCodec) -> Self {
        self.vocab_codec = Some(codec);
        self
    }

    pub fn with_index_format(mut self, format: IndexFormat) -> Self {
        self.index_format = Some(format);
        self
    }

    /// Refuse a selection of `lsm` that this process cannot write.
    pub(crate) fn check_index_format(&self) -> Result<()> {
        if self.index_format == Some(IndexFormat::Lsm) && !*crate::format6::runs::WRITE {
            return Err(Error::Unsupported(
                "the lsm index format is selected for the whole process: start it with \
                 SPARKLES_INDEX_FORMAT=lsm on a Unix host"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// The index formats a new persistent dataset can select. `meta.json` and the wire
/// protocols record the number that [`format_version`](Self::format_version) gives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum IndexFormat {
    /// `flat` (`format_version` 5): one file per permutation column set and one
    /// vocabulary.
    Flat,
    /// `partitioned` (`format_version` 6): partitioned vocabularies and immutable
    /// permutation ranges (spec X16 Phase 7).
    #[default]
    Partitioned,
    /// `lsm` (`format_version` 7): a partitioned base with linked immutable runs. Its
    /// writer changes the delta representation of every store in the process, so it is
    /// selected for the whole process with `SPARKLES_INDEX_FORMAT=lsm`, on Unix only.
    /// Opening a dataset with this value in any other process is an error.
    Lsm,
}

impl IndexFormat {
    /// The format that `SPARKLES_INDEX_FORMAT` names, read once per process, else
    /// `partitioned`. An unknown name is reported and ignored, and so is `lsm` where
    /// its writer is not available.
    pub fn process_default() -> Self {
        static DEFAULT: std::sync::LazyLock<IndexFormat> = std::sync::LazyLock::new(|| {
            let Some(value) = std::env::var_os("SPARKLES_INDEX_FORMAT") else {
                return IndexFormat::default();
            };
            match value.to_str().and_then(IndexFormat::parse) {
                Some(IndexFormat::Lsm) if !cfg!(unix) => {
                    tracing::warn!(
                        target: "sparkles::builder",
                        "the lsm index format needs a Unix host, using partitioned"
                    );
                    IndexFormat::default()
                }
                Some(format) => format,
                None => {
                    tracing::warn!(
                        target: "sparkles::builder",
                        ?value,
                        "SPARKLES_INDEX_FORMAT must be flat, partitioned or lsm, using partitioned"
                    );
                    IndexFormat::default()
                }
            }
        });
        *DEFAULT
    }

    /// The format called `name`: `flat`, `partitioned` or `lsm`, or the number `5`, `6`
    /// or `7` as an older alias.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "flat" | "5" => Some(Self::Flat),
            "partitioned" | "6" => Some(Self::Partitioned),
            "lsm" | "7" => Some(Self::Lsm),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Partitioned => "partitioned",
            Self::Lsm => "lsm",
        }
    }

    /// The `format_version` that a generation of this format records.
    pub fn format_version(self) -> u32 {
        match self {
            Self::Flat => FORMAT_VERSION,
            Self::Partitioned => crate::format6::VERSION,
            Self::Lsm => crate::format6::runs::VERSION,
        }
    }
}

impl std::fmt::Display for IndexFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            threads: 0,
            memory_budget: None,
            #[cfg(test)]
            batch_quads: None,
            #[cfg(test)]
            batch_key_bytes: None,
            #[cfg(test)]
            sort_mem_quads: None,
            #[cfg(test)]
            hot_key_bytes: None,
            first_bnode: 0,
            patterns: true,
            pattern_bytes: crate::patterns::DEFAULT_BUDGET,
            vocab_codec: None,
            index_format: None,
            node_sets_seen: correlations::MAX_NODE_SETS_SEEN,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PredicateStat {
    pub p: u64,
    pub count: u64,
    pub distinct_subjects: u64,
    pub distinct_objects: u64,
}

/// Planner statistics gathered at build time (ids are base ids).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Stats {
    pub quads: u64,
    pub distinct_subjects: u64,
    pub distinct_predicates: u64,
    pub distinct_objects: u64,
    pub predicates: Vec<PredicateStat>,
    /// (graph id, quads)
    pub graphs: Vec<(u64, u64)>,
    /// (class id, distinct instances) for `rdf:type`
    pub classes: Vec<(u64, u64)>,
    /// the characteristic sets of the subjects, most subjects first (see [`CharSet`])
    #[serde(default)]
    pub charsets: Sets,
    /// Immutable set file, consumed when the generation opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<crate::format6::File>,
    /// subjects whose characteristic set is not in `charsets` (rare sets beyond
    /// [`MAX_CHARSETS`])
    #[serde(default)]
    pub charset_others: u64,
    /// the remainders of the subject sets and the node sets, versioned on their own (see
    /// [`correlations`])
    #[serde(
        default,
        skip_serializing_if = "correlations::CorrelationSlot::is_unwritten"
    )]
    pub correlations: correlations::CorrelationSlot,
}

/// A characteristic set (Neumann and Moerkotte, ICDE 2011): a set of predicates, the
/// number of subjects whose predicates are exactly these, and the number of triples each
/// predicate has over those subjects. The classes a subject has by `rdf:type` count as
/// predicates of their own (see [`class_item`]), so that a set tells which predicates the
/// instances of a class have.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CharSet {
    /// sorted: the predicates, then the classes
    pub preds: Vec<u64>,
    pub subjects: u64,
    /// per predicate of `preds`
    pub triples: Vec<u64>,
}

/// Characteristic sets kept in the statistics at most, those of the most subjects. The
/// subjects of the others are counted in the remainder of [`Stats::correlations`].
pub const MAX_CHARSETS: usize = 32_768;

/// The item standing for class `class` (a base vocabulary id) in a characteristic set: its
/// payload under a tag no term has, so that it sorts after every predicate.
pub fn class_item(class: u64) -> Option<u64> {
    (Id(class).tag() == Tag::Vocab).then_some(0xF << id::PAYLOAD_BITS | (class & id::PAYLOAD_MASK))
}

/// The class a characteristic set item stands for, if it is one.
pub fn item_class(item: u64) -> Option<u64> {
    (item >> id::PAYLOAD_BITS == 0xF).then(|| Id::new(Tag::Vocab, item & id::PAYLOAD_MASK).0)
}

/// Distinct characteristic sets counted while a build streams SPO at most; the subjects
/// of sets found after that are counted as others.
const MAX_CHARSETS_SEEN: usize = 1 << 20;

pub(crate) fn check_permutation_rows(perm: Perm, n: u64, rows: u64) -> Result<()> {
    if n != rows {
        return Err(Error::Corrupt(format!(
            "permutation {} has {n} rows, spo {rows}",
            perm.name()
        )));
    }
    Ok(())
}

impl Stats {
    // Both full writers finish collectors in Perm::ALL order, starting with SPO.
    pub(crate) fn record_permutation(&mut self, perm: Perm, rows: u64) -> Result<()> {
        if perm == Perm::Spo {
            self.quads = rows;
        }
        check_permutation_rows(perm, rows, self.quads)
    }

    /// Bytes the statistics hold beyond their own size.
    pub fn heap_bytes(&self) -> u64 {
        self.predicates.capacity() as u64 * std::mem::size_of::<PredicateStat>() as u64
            + (self.graphs.capacity() + self.classes.capacity()) as u64 * 16
            + self.charsets.heap_bytes()
            + self.correlations.heap_bytes()
    }

    pub fn predicate(&self, p: u64) -> Option<&PredicateStat> {
        self.predicates
            .binary_search_by_key(&p, |s| s.p)
            .ok()
            .map(|i| &self.predicates[i])
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexMeta {
    pub format_version: u32,
    pub quads: u64,
    pub terms: u64,
    pub next_bnode: u64,
    pub prefixes: BTreeMap<String, String>,
    pub created: String,
    /// The generation's predicate patterns: their file's version, or why it has none.
    /// Absent in generations written before patterns existed. Readers that do not know
    /// the member ignore it, and the file next to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<crate::patterns::PatternInfo>,
    /// The generation's reifier proposition-term index (`reifiers.bin`). Absent in
    /// generations written before item 766.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reifiers: Option<crate::reifiers::ReifierInfo>,
    /// The features of the generation that every reader of its format does not read
    /// (spec X11 §7.1), such as [`FEATURE_FSST_VOCAB`]. The list is always present from
    /// format 5, empty for a generation without one, and a reader refuses a generation
    /// whose features it does not all know.
    pub features: Vec<String>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub directory: Option<Box<crate::format6::Directory>>,
}

impl IndexMeta {
    pub(crate) fn virtual_gspo(&self) -> bool {
        self.has_feature(FEATURE_DEFAULT_GSPO)
    }

    /// Physical generation floor. Additional dataset requirements are monotonic
    /// and stay in dataset.json when this barrier is installed.
    #[doc(hidden)]
    pub fn required_reader(&self, binary_stats: bool) -> u32 {
        let mut reader = self
            .directory
            .as_ref()
            .map_or(crate::commit::OLDEST_DATASET_READER, |d| d.reader());
        if self.has_feature(FEATURE_DEFAULT_GSPO) {
            reader = reader.max(crate::format6::DEFAULT_GSPO_READER);
        }
        if binary_stats {
            reader = reader.max(binary::READER);
        }
        reader
    }

    /// Common logical metadata. The `partitioned` writer attaches its physical
    /// directory only after the ranges and all sidecar descriptors are complete.
    pub(crate) fn generation(
        quads: u64,
        terms: u64,
        next_bnode: u64,
        prefixes: BTreeMap<String, String>,
        features: Vec<String>,
        patterns: crate::patterns::PatternInfo,
        reifiers: crate::reifiers::ReifierInfo,
    ) -> Self {
        Self {
            directory: None,
            format_version: FORMAT_VERSION,
            features,
            quads,
            terms,
            next_bnode,
            prefixes,
            created: now_rfc3339(),
            patterns: Some(patterns),
            reifiers: Some(reifiers),
        }
    }

    /// Sync the generation's last file before its directory. Streaming compaction
    /// must remove and check its scratch files between those two barriers.
    pub(crate) fn sync_generation(
        dir: &Path,
        bytes: Vec<u8>,
        before_dir_sync: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        crate::store::write_synced(&dir.join("meta.json"), &bytes)?;
        drop(bytes);
        before_dir_sync()?;
        crate::store::sync_dir(dir)
    }

    // Flat compactions historically use pretty JSON without the directory size cap.
    pub(crate) fn sync_flat_compaction(
        &self,
        dir: &Path,
        before_dir_sync: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        debug_assert!(self.directory.is_none());
        Self::sync_generation(
            dir,
            serde_json::to_vec_pretty(self).map_err(std::io::Error::from)?,
            before_dir_sync,
        )
    }

    /// Bind a derived file's existing configuration fingerprint to the
    /// immutable physical build, even if a generation number is recycled.
    pub(crate) fn derived_hash(&self, config: u64) -> u64 {
        use sha2::{Digest, Sha256};
        let Some(d) = &self.directory else {
            return config;
        };
        let mut h = Sha256::new();
        h.update(config.to_le_bytes());
        h.update(d.build.as_bytes());
        if let Some(p) = d.partitions.first() {
            h.update(p.owner.dataset.as_bytes());
            h.update(p.owner.generation.to_le_bytes());
        }
        u64::from_le_bytes(h.finalize()[..8].try_into().unwrap())
    }
    pub(crate) fn encoded(&self) -> Result<Vec<u8>> {
        self.encoded_admitted(|_| Ok(()))
    }

    /// Encode after `admit` accepts the exact length. The buffer is allocated once at
    /// that length, so it never holds a second copy while it grows.
    pub(crate) fn encoded_admitted(
        &self,
        admit: impl FnOnce(u64) -> Result<()>,
    ) -> Result<Vec<u8>> {
        let length = self.encoded_len()?;
        admit(length)?;
        let mut bytes = Vec::with_capacity(length as usize);
        self.write_json(&mut bytes)?;
        debug_assert_eq!(bytes.len() as u64, length);
        Ok(bytes)
    }

    /// Write and sync `meta.json`, then its directory, without holding the encoding in
    /// memory.
    pub(crate) fn sync_streamed(&self, dir: &Path) -> Result<()> {
        self.encoded_len()?;
        let mut out = std::io::BufWriter::new(std::fs::File::create(dir.join("meta.json"))?);
        self.write_json(&mut out)?;
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        crate::store::sync_dir(dir)
    }

    /// The length of the encoding, which must not exceed the limit of `meta.json`.
    fn encoded_len(&self) -> Result<u64> {
        struct Length(u64);
        impl std::io::Write for Length {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 += bytes.len() as u64;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut length = Length(0);
        self.write_json(&mut length)?;
        if length.0 > crate::format6::LIMIT {
            return Err(Error::invalid("meta.json exceeds 64 MiB"));
        }
        Ok(length.0)
    }

    fn write_json(&self, out: impl std::io::Write) -> Result<()> {
        if self.directory.is_some() {
            serde_json::to_writer(out, self)
        } else {
            serde_json::to_writer_pretty(out, self)
        }
        .map_err(std::io::Error::from)?;
        Ok(())
    }

    pub fn has_feature(&self, f: &str) -> bool {
        self.features.iter().any(|x| x == f)
    }
}

/// The flat index format (spec X16 Phase 1), which [`Builder::finish`] writes. It holds
/// the empty first generation of every dataset, in-memory datasets, and datasets that
/// select [`IndexFormat::Flat`]. New persistent datasets otherwise build
/// [`IndexFormat::Partitioned`].
/// Each column is one frame per segment with a `.seg` directory (spec X07 §6.5), the
/// `features` of [`IndexMeta`] are always listed, and the sparse vocabulary index
/// `vocab.idx` is required. The pre-release formats 2 to 4 are refused with the
/// dump-and-reload message.
pub const FORMAT_VERSION: u32 = 5;

/// The smallest memory plan of a [`Builder`], which every partitioned build needs.
pub(crate) const MIN_PLAN_BYTES: u64 = 128 << 20;

/// The vocabulary's suffixes are FSST-coded, with the tables in `vocab.fsst` (spec X11
/// §4.1).
pub const FEATURE_FSST_VOCAB: &str = "fsst-vocab";

/// The generation writes a version 2 sparse vocabulary index.
pub const FEATURE_VOCAB_DIGEST: &str = "vocab-idx-digest";

/// A `partitioned` generation with at least one BP01 column range.
pub(crate) const FEATURE_BP128: &str = "bp128-columns";

/// GSPO projects the single default graph from physical SPO ranges.
pub(crate) const FEATURE_DEFAULT_GSPO: &str = "default-gspo-v1";

/// The features this build reads.
pub const KNOWN_FEATURES: &[&str] = &[
    FEATURE_FSST_VOCAB,
    FEATURE_VOCAB_DIGEST,
    FEATURE_BP128,
    FEATURE_DEFAULT_GSPO,
    crate::format6::runs::FEATURE,
];

/// How the base vocabulary stores the suffixes of its front-coded keys (spec X11 §4.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VocabCodec {
    /// as they are
    #[default]
    Front,
    /// FSST-coded when that is shorter, with two symbol tables trained at build time
    Fsst,
}

impl VocabCodec {
    /// Required features of a freshly written vocabulary. A linked copy
    /// of a legacy vocabulary keeps its original feature list instead.
    pub(crate) fn features(self) -> Vec<String> {
        let mut features = vec![FEATURE_VOCAB_DIGEST.into()];
        if self == Self::Fsst {
            features.push(FEATURE_FSST_VOCAB.into());
        }
        features
    }

    pub fn name(self) -> &'static str {
        match self {
            VocabCodec::Front => "front",
            VocabCodec::Fsst => "fsst",
        }
    }
}

impl std::str::FromStr for VocabCodec {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s {
            "front" => Ok(VocabCodec::Front),
            "fsst" => Ok(VocabCodec::Fsst),
            _ => Err(format!("unknown vocabulary codec `{s}`: use front or fsst")),
        }
    }
}

impl std::fmt::Display for VocabCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// The `format_version` of a generation's `meta.json` whose bytes are `bytes`, read on
/// its own so that a newer meta in another shape is refused as newer instead of being
/// reported as damaged. A missing version, or one that is not a `u32`, is
/// [`Error::Corrupt`]. `what` names the file in messages.
pub fn index_meta_version(bytes: &[u8], what: &str) -> Result<u32> {
    serde_json::from_slice::<crate::format6::Header>(bytes)
        .map(|h| h.0)
        .map_err(|e| Error::Corrupt(format!("{what}: {e}")))
}

/// Read the `meta.json` of the generation in `dir`: its version first, checked against
/// the index versions this build reads, then the rest. `written_by` names the release
/// that wrote the database, for the refusal.
pub fn read_index_meta(dir: &Path, written_by: Option<&str>) -> Result<IndexMeta> {
    let path = dir.join("meta.json");
    let md = std::fs::symlink_metadata(&path)?;
    if !md.is_file() || md.len() > crate::format6::LIMIT {
        return Err(Error::Corrupt("invalid meta.json size or file type".into()));
    }
    parse_index_meta(
        &std::fs::read(path)?,
        &dir.display().to_string(),
        written_by,
    )
}

pub fn parse_index_meta(bytes: &[u8], label: &str, written_by: Option<&str>) -> Result<IndexMeta> {
    Ok(crate::format6::parse(bytes, label, written_by, &mut crate::budgeted::Unlimited)?.value)
}

/// Refuse a generation (`what`) that lists a feature this build does not read, naming it.
pub fn check_features(what: &str, features: &[String], written_by: Option<&str>) -> Result<()> {
    let unknown: Vec<&str> = features
        .iter()
        .map(String::as_str)
        .filter(|f| !KNOWN_FEATURES.contains(f))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let by = written_by
        .map(|v| format!(", written by Sparkles {v},"))
        .unwrap_or_default();
    let s = if unknown.len() == 1 { "" } else { "s" };
    Err(Error::Unsupported(format!(
        "{what}{by} uses the index feature{s} {} that Sparkles {} does not read. It was written by a newer release: open it with that release or a later one",
        unknown
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", "),
        crate::formats::SPARKLES_VERSION
    )))
}

struct BatchInfo {
    narrow: bool,
    triple: bool,
    has_vocab_id: bool,
    id: usize,
    /// the place of the batch in the order of `id`, set before the vocabulary merge
    pos: usize,
    keys: u64,
    /// the number of hot keys the batch uses
    hot: u64,
    /// the size of the partial vocabulary file
    voc_bytes: u64,
    max_key: usize,
    quads: u64,
    /// every [`vocabmerge::SAMPLE_EVERY`]th key of the partial vocabulary
    samples: Vec<vocabmerge::Sample>,
}

/// Provenance of a failure during [`Builder::add_source_classified`].
pub(crate) enum AddSourceError {
    /// Failed while reading, decoding or parsing the input source.
    Source(Error),
    /// Failed inside the builder's sink (graph fence, interrupt, spill or batch I/O).
    Sink(Error),
}

impl AddSourceError {
    pub(crate) fn into_inner(self) -> Error {
        match self {
            AddSourceError::Source(e) | AddSourceError::Sink(e) => e,
        }
    }
}

/// Lazily start a job's compute pool. Its callers can be blocking writers
/// or themselves occupy the last worker of an unrelated Rayon pool.
pub(crate) struct BulkWorkers {
    count: usize,
    pool: std::sync::OnceLock<std::result::Result<rayon::ThreadPool, rayon::ThreadPoolBuildError>>,
}

impl BulkWorkers {
    pub(crate) fn new(count: usize) -> Self {
        Self {
            count,
            pool: Default::default(),
        }
    }

    pub(crate) fn get(&self) -> Result<&rayon::ThreadPool> {
        self.pool
            .get_or_init(|| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(self.count)
                    .thread_name(|i| format!("bulk-{i}"))
                    .build()
            })
            .as_ref()
            .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))
    }
}

/// The bulk paths a build took, which its output cannot show.
#[cfg(test)]
#[derive(Default)]
struct Dispatch {
    /// threads of the pool that sorted the chunks
    sort_pool: AtomicUsize,
    /// full sorts of a chunk
    sorts: AtomicUsize,
    /// PSO derivations started and finished
    scatters: AtomicUsize,
    derived: AtomicUsize,
    /// merges by key range, their windows split on the pool, and its threads
    range_merges: AtomicUsize,
    range_splits: AtomicUsize,
    merge_pool: AtomicUsize,
}

pub struct Builder {
    /// Rows the sorts hold at once, when they are to stay below the plan's share.
    run_quads: Option<usize>,
    full: Option<Full>,
    workers: BulkWorkers,
    dir: PathBuf,
    tmp: tempfile::TempDir,
    opts: BuildOptions,
    memory: BuildPlan,
    collector_pool: sparkles_budget::ParentHandle,
    metadata: Mutex<vocabmerge::Metadata>,
    batches: Mutex<Vec<BatchInfo>>,
    parse_disk: ParseDisk,
    // No failed encoder may leave an apparently complete generation.
    flush_error: Mutex<Option<Error>>,
    next_batch: AtomicUsize,
    next_bnode: AtomicU64,
    // Only fast_prefix submits multiple records together for object IRI probes.
    #[cfg(test)]
    window_iri_probes: AtomicUsize,
    #[cfg(test)]
    dispatch: Arc<Dispatch>,
    prefixes: Mutex<BTreeMap<String, String>>,
    input_quads: AtomicU64,
    // Includes the rows staged before parsing, shared by all parser workers.
    preview_rows: Option<(u64, AtomicU64)>,
    /// whether a quad is in a graph other than the default graph
    named_graphs: AtomicBool,
    progress: Option<MessageFn>,
    load: Option<Arc<LoadTracker>>,
    interrupt: Option<InterruptFn>,
    /// bytes written to temporary files, for the phase log (see [`iostat`])
    tmp_bytes: iostat::TmpBytes,
    /// the start of the current phase and of the build
    phases: Mutex<(iostat::Phases, iostat::Phases)>,
    hot: hotkeys::HotKeys,
    /// the quads taken from sources, as vocabulary keys, when a caller wants them
    tap: Option<ChangeTap>,
    /// the managed graphs a source quad must not be in (see [`crate::managed`])
    fence: Option<crate::managed::GraphFence>,
    /// the end of the branch ordinals whose blank nodes a source may name
    /// (see [`Source::stored_nodes`])
    stored_ordinals: u64,
    // Returned after every parser, vocabulary, sort and statistics buffer drops.
    _grant: Option<sparkles_budget::MemoryLease>,
}

/// The quads that a build takes from its sources, as vocabulary keys, up to a cap. The
/// change log reads them as the new quads of a bulk commit, so it need not compare the
/// states before and after the commit. Quads that the build copies from a snapshot are not
/// collected.
struct ChangeTap {
    cap: u64,
    count: AtomicU64,
    remaining: AtomicUsize,
    overflow: AtomicBool,
    runs: Mutex<Vec<Vec<QuadKey>>>,
}

// Bound sorting and handoff independently of the vocabulary batch size.
const CAPTURE_BATCH: usize = 4096;

impl ChangeTap {
    // Charges span all encoders and flushed batches. The tap is consumed
    // once, so no credit needs to be returned before the build ends.
    fn charge(&self, bytes: usize) -> bool {
        self.remaining
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(bytes)
            })
            .is_ok()
    }
}

/// The messages of a long-running build, one per phase (`building POS`). A build does
/// not know its fraction done, so this is not a [`ProgressFn`](crate::task::ProgressFn).
pub type MessageFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Called every [`INTERRUPT_EVERY`] quads an encoder takes and between build phases: an
/// error stops the build (a cancelled write, a deadline, too little disk space).
pub type InterruptFn = Arc<dyn Fn() -> Result<()> + Send + Sync>;

/// Quads an encoder takes between two [`InterruptFn`] calls.
pub const INTERRUPT_EVERY: u64 = 32;

pub enum Slot<'a> {
    Id(Id),
    Key(&'a [u8]),
}

/// The same optional history allowance applies to staged loads and recovery,
/// where a reference builder need not exist. No headroom means no detail.
pub(crate) fn change_log_bytes_for(opts: &BuildOptions) -> usize {
    BuildPlan::new(&mut opts.clone()).map_or(0, BuildPlan::change_tap_bytes)
}

/// Streaming compaction never allocates a bulk sort. Give its concurrent
/// working sets the corresponding build-plan phase allowance, respecting any
/// explicit [`BuildOptions::memory_budget`].
pub(crate) fn merge_memory_bytes_checked(opts: &BuildOptions) -> Result<u64> {
    BuildPlan::new(&mut opts.clone()).map(|plan| plan.share(1792) as u64)
}

#[cfg(test)]
pub(crate) fn merge_memory_bytes_for(opts: &BuildOptions) -> u64 {
    merge_memory_bytes_checked(opts).unwrap_or(0)
}

/// Bound the simultaneous row and key buffers of an incremental merge by
/// the same share as the reference build's in-memory sort, respecting any
/// explicit [`BuildOptions::memory_budget`].
pub(crate) fn staged_load_bytes_for(opts: &BuildOptions) -> usize {
    BuildPlan::new(&mut opts.clone()).map_or(0, |plan| plan.share(768))
}

/// All parsers share one generation estimate. Count compressed batches
/// (including buffered bytes) and the live blank-node spill files together.
#[derive(Clone, Default)]
struct ParseDisk(Option<Arc<Mutex<ParseSpace>>>);

struct ParseSpace {
    volume: crate::disk::Reservation,
    estimate: u64,
    scratch: u64,
}

impl ParseDisk {
    fn admit(&self, bytes: u64) -> Result<()> {
        if let Some(state) = &self.0 {
            let mut state = state.lock();
            let next = state
                .scratch
                .checked_add(bytes)
                .ok_or_else(|| Error::StorageFull("bulk scratch size overflow".into()))?;
            state.volume.grow_build(next)?;
            state.scratch = next;
        }
        Ok(())
    }

    fn release(&self, bytes: u64) {
        if let Some(state) = &self.0 {
            let mut state = state.lock();
            state.scratch -= bytes;
            let peak = state.estimate.max(state.scratch);
            state.volume.shrink_build(peak);
        }
    }
}

/// Consecutive batches of `sizes` rows that are sorted together: as many as fit in
/// `budget` rows, and at least one.
fn pack(sizes: &[u64], budget: u64) -> Vec<std::ops::Range<usize>> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut rows = 0u64;
    for (i, &n) in sizes.iter().enumerate() {
        if i > start && rows.saturating_add(n) > budget {
            chunks.push(start..i);
            start = i;
            rows = 0;
        }
        rows = rows.saturating_add(n);
    }
    if start < sizes.len() {
        chunks.push(start..sizes.len());
    }
    chunks
}

/// The fewest rows per sort, from `quads` up to `plan`, whose runs of the batches `sizes`
/// one merge reads. It is `plan` when no choice gives at most `fan_in` runs.
fn one_pass_quads(sizes: &[u64], quads: usize, plan: usize, fan_in: usize) -> usize {
    // More room never packs the batches into more runs.
    let (mut low, mut high) = (quads.min(plan), plan);
    while low < high {
        let mid = low + (high - low) / 2;
        if pack(sizes, mid as u64).len() <= fan_in {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    low.max(1)
}

pub(crate) fn preview_too_large(limit: u64) -> Error {
    Error::Component(Box::new(crate::error::ComponentError::new(
        "preview",
        "preview-too-large",
        format!("bulk preview exceeds {limit} quads. Use dryRun=estimate or a clone"),
    )))
}

impl Builder {
    #[cfg(test)]
    pub(crate) fn memory_bytes(&self) -> usize {
        self.memory.bytes
    }

    /// Start building an index generation in `dir` (must be empty or not exist).
    pub fn new(dir: &Path, mut opts: BuildOptions) -> Result<Builder> {
        let memory = BuildPlan::new(&mut opts)?;
        Self::with_plan(dir, opts, memory)
    }

    /// Reserve the peak of the successive phases before creating scratch files.
    /// Leave room for a second builder where the pool can fit two minimum plans.
    /// A race for the available credit fails before consuming a one-shot source.
    pub(crate) fn admitted(
        dir: &Path,
        mut opts: BuildOptions,
        pool: Option<&Arc<crate::sparql::pool::QueryPool>>,
    ) -> Result<Builder> {
        let (plan, grant) = Self::admit_plan(&mut opts, pool)?;
        let mut builder = Self::with_plan(dir, opts, plan)?;
        builder._grant = grant;
        Ok(builder)
    }

    pub(crate) fn admit_merge(
        opts: &mut BuildOptions,
        pool: Option<&Arc<crate::sparql::pool::QueryPool>>,
    ) -> Result<Option<sparkles_budget::MemoryLease>> {
        if pool.is_none() {
            return Ok(None);
        }
        let (plan, grant) = Self::admit_plan(opts, pool)?;
        opts.memory_budget = Some(plan.bytes as u64);
        Ok(grant)
    }

    fn admit_plan(
        opts: &mut BuildOptions,
        pool: Option<&Arc<crate::sparql::pool::QueryPool>>,
    ) -> Result<(BuildPlan, Option<sparkles_budget::MemoryLease>)> {
        opts.threads = opts.worker_limit(pool.is_some());
        let host = BuildPlan::new(opts)?;
        let Some(pool) = pool else {
            return Ok((host, None));
        };
        let bytes = (pool.capacity() / 2)
            .max(128 << 20)
            .min(host.bytes as u64)
            .min(pool.capacity().saturating_sub(pool.granted()));
        let minimum = bytes.max(128 << 20);
        let grant = pool.work_parent().reserve(minimum).map_err(|_| {
            Error::BudgetExceeded(crate::error::Budget {
                kind: crate::error::BudgetKind::ServerMemory,
                limit: pool.capacity(),
                requested: minimum,
            })
        })?;
        opts.threads = host.sort_workers;
        let plan = BuildPlan::for_bytes(opts, minimum as usize)?;
        Ok((plan, Some(grant)))
    }

    fn with_plan(dir: &Path, opts: BuildOptions, memory: BuildPlan) -> Result<Builder> {
        tracing::debug!(target: "sparkles::builder", ?memory, "bulk working sets");
        std::fs::create_dir_all(dir)?;
        // The generation layout reserves this exact name. Only remove a
        // directory this builder created, even when construction fails.
        let tmp = tempfile::Builder::new()
            .prefix("tmp")
            .rand_bytes(0)
            .tempdir_in(dir)?;
        Ok(Builder {
            full: None,
            run_quads: None,
            workers: BulkWorkers::new(memory.workers),
            dir: dir.to_path_buf(),
            tmp,
            next_bnode: AtomicU64::new(opts.first_bnode),
            #[cfg(test)]
            window_iri_probes: AtomicUsize::new(0),
            #[cfg(test)]
            dispatch: Default::default(),
            hot: hotkeys::HotKeys::new(memory.hot_key_bytes as u64),
            opts,
            memory,
            collector_pool: memory::pool(memory.share(512)),
            metadata: Mutex::new(vocabmerge::Metadata::new(
                memory::pool(memory.share(128))
                    .reserve(0)
                    .map_err(memory::refused)?,
            )),
            batches: Mutex::new(Vec::new()),
            parse_disk: ParseDisk::default(),
            flush_error: Mutex::new(None),
            next_batch: AtomicUsize::new(0),
            prefixes: Mutex::new(BTreeMap::new()),
            input_quads: AtomicU64::new(0),
            preview_rows: None,
            named_graphs: AtomicBool::new(false),
            progress: None,
            load: None,
            interrupt: None,
            tmp_bytes: Default::default(),
            phases: Mutex::new((iostat::Phases::start(), iostat::Phases::start())),
            tap: None,
            fence: None,
            stored_ordinals: 0,
            _grant: None,
        })
    }

    /// Hold at most `quads` rows in a sort instead of the share of the memory plan, and
    /// spill the rest. The sorts take more where smaller runs would need a second merge
    /// pass, and never more than the plan allows. The index is the same either way. Call
    /// it before the first encoder, since a batch is sorted whole and is bounded as well.
    pub(crate) fn with_run_quads(mut self, quads: usize) -> Self {
        let quads = quads.max(1);
        self.run_quads = Some(quads);
        self.memory.batch_quads = self.memory.batch_quads.min(quads);
        self
    }

    /// The most rows one sort of `batches` holds for sort row type `R`.
    fn sort_quads_for<R: sort::Row>(&self, batches: &[BatchInfo]) -> usize {
        let plan = self.row_budget::<R>();
        match self.run_quads {
            Some(quads) => {
                let sizes: Vec<u64> = batches.iter().map(|b| b.quads).collect();
                one_pass_quads(&sizes, quads.min(plan), plan, self.memory.fan_in)
            }
            None => plan,
        }
    }

    /// The most rows a regrouped permutation buffers, at most `plan`. Several of these
    /// buffers fill beside each other, and each holds two copies while it grows, so they
    /// take half the rows of a sort, or more where one leading key with every row would
    /// spill more runs than one merge reads.
    fn regroup_quads(&self, plan: usize) -> usize {
        let Some(quads) = self.run_quads else {
            return plan;
        };
        let one_pass = self.input_quads().div_ceil(self.memory.fan_in as u64);
        plan.min((quads / 2).max(usize::try_from(one_pass).unwrap_or(usize::MAX)))
            .max(1)
    }

    /// The estimate already includes parse scratch. Extend it only when the
    /// actual encoded output or the final input count requires more space.
    pub(crate) fn with_volume(mut self, reservation: crate::disk::Reservation) -> Self {
        self.parse_disk = ParseDisk(Some(Arc::new(Mutex::new(ParseSpace {
            estimate: reservation.bytes(),
            volume: reservation,
            scratch: 0,
        }))));
        self
    }

    pub(crate) fn grow_volume(&mut self, peak: u64) -> Result<()> {
        if let Some(state) = &self.parse_disk.0 {
            let mut state = state.lock();
            state.volume.grow_build(peak)?;
            state.estimate = state.estimate.max(peak);
        }
        Ok(())
    }

    /// Refuse the build when a source gives a quad in one of the graphs `fence` names,
    /// the graphs that a profile manages (see [`crate::managed`]).
    pub(crate) fn with_graph_fence(mut self, fence: crate::managed::GraphFence) -> Self {
        self.fence = Some(fence);
        self
    }

    /// Collect the quads that [`add_source`](Self::add_source) takes, as keys, unless
    /// the count or byte budget runs out. The keys are held in memory until
    /// [`take_tapped`](Self::take_tapped).
    pub(crate) fn with_change_tap(mut self, cap: u64, available: usize) -> Self {
        self.tap = Some(ChangeTap {
            cap,
            count: AtomicU64::new(0),
            remaining: AtomicUsize::new(available.min(self.memory.change_tap_bytes())),
            overflow: AtomicBool::new(false),
            runs: Mutex::new(Vec::new()),
        });
        self
    }

    /// Return complete source evidence and the remaining credit for publication.
    /// On overflow no keys survive and the distinct states can use the full allowance.
    pub(crate) fn take_tapped(&self, parsed: u64) -> Option<(Vec<QuadKey>, usize)> {
        let t = self.tap.as_ref()?;
        // Compare before deduplication. A missing batch must never turn a
        // prefix into purportedly complete history, even with duplicate rows.
        let runs = std::mem::take(&mut *t.runs.lock());
        if t.overflow.load(Ordering::Relaxed)
            || self.flush_error.lock().is_some()
            || runs.iter().map(|r| r.len() as u64).sum::<u64>() != parsed
            || t.count.load(Ordering::Relaxed) != parsed
        {
            return None;
        }
        // Workers can finish in any order. Merge the independently sorted
        // batches outside the lock, retaining duplicates until evidence is
        // checked against the commit's input count.
        let mut heap = std::collections::BinaryHeap::with_capacity(runs.len());
        for (i, run) in runs.iter().enumerate() {
            heap.push(Reverse((&run[0], i, 0)));
        }
        let mut keys = Vec::with_capacity(parsed as usize);
        while let Some(Reverse((q, i, j))) = heap.pop() {
            keys.push(q.clone());
            if let Some(next) = runs[i].get(j + 1) {
                heap.push(Reverse((next, i, j + 1)));
            }
        }
        Some((keys, t.remaining.load(Ordering::Relaxed)))
    }

    pub fn with_progress(mut self, f: MessageFn) -> Self {
        self.progress = Some(f);
        self
    }

    /// Report the phases and steps of the build to the load that `tracker` belongs to.
    pub(crate) fn with_load_tracker(mut self, tracker: Option<Arc<LoadTracker>>) -> Self {
        self.load = tracker;
        self
    }

    fn begin(&self, phase: LoadPhase) {
        if let Some(load) = &self.load {
            load.begin(phase);
        }
    }

    fn step(&self, phase: LoadPhase, part: f64) {
        if let Some(load) = &self.load {
            load.step(phase, part);
        }
    }

    pub fn with_interrupt(mut self, f: InterruptFn) -> Self {
        self.interrupt = Some(f);
        self
    }

    fn interrupted(&self) -> Result<()> {
        match &self.interrupt {
            Some(f) => f(),
            None => Ok(()),
        }
    }

    /// Log the phase `name` that ends now (see [`iostat`]).
    fn phase_done(&self, name: &str) {
        self.phases.lock().0.end(name, &self.tmp_bytes);
    }

    fn report(&self, msg: &str) {
        if let Some(p) = &self.progress {
            p(msg);
        }
        tracing::info!(target: "sparkles::builder", "{msg}");
    }

    pub fn add_prefixes(&self, p: BTreeMap<String, String>) {
        self.prefixes.lock().extend(p);
    }

    /// Parse and encode a source (in parallel where the format allows it).
    pub fn add_source(&self, src: &Source) -> Result<()> {
        self.add_source_classified(src)
            .map_err(AddSourceError::into_inner)
    }

    /// [`add_source`](Self::add_source), keeping errors from the builder sink (graph
    /// fences, interrupts, batch spill I/O) distinct from errors reading or parsing `src`.
    pub(crate) fn add_source_classified(
        &self,
        src: &Source,
    ) -> std::result::Result<(), AddSourceError> {
        self.report(&format!("parsing {}", src.name));
        self.parse_document(src, 1, None)
            .map(|p| self.add_prefixes(p))
    }

    /// Let sources name the blank nodes of the dataset this build replaces, whose
    /// branches have the ordinals below `ordinals`.
    pub(crate) fn allow_stored_nodes(&mut self, ordinals: u64) {
        self.stored_ordinals = ordinals;
    }

    pub(crate) fn cap_preview(&mut self, limit: u64) {
        self.preview_rows = Some((limit, AtomicU64::new(self.input_quads())));
    }

    /// Parse independent documents in bounded windows. Each active document
    /// takes one encoder slot and an equal part of the shared label and
    /// decoded-buffer allowances. One-shot streams and explicitly buffered
    /// inputs retain their single-document read and error semantics.
    pub(crate) fn add_sources_classified(
        &self,
        sources: &[Source],
    ) -> std::result::Result<(), (usize, AddSourceError)> {
        let mut lanes = if rayon::current_thread_index().is_none() {
            lines::lanes(sources, self.memory).into_iter().peekable()
        } else {
            // A blocked Rayon worker could keep the readers' chunks from being parsed.
            Vec::new().into_iter().peekable()
        };
        let mut start = 0;
        while start < sources.len() {
            if let Some(run) = lanes.next_if(|run| run.sources.start == start) {
                self.add_lanes(sources, &run)?;
                start = run.sources.end;
                continue;
            }
            // a window must not take the first files of a run
            let end = lanes.peek().map_or(sources.len(), |run| run.sources.start);
            let window = lines::document_window(&sources[start..end], self.memory);
            if window < 2 {
                self.add_source_classified(&sources[start])
                    .map_err(|e| (start, e))?;
                start += 1;
                continue;
            }
            let batch = &sources[start..start + window];
            for s in batch {
                self.report(&format!("parsing {}", s.name));
            }
            // Collect in input order inside the builder's own worker pool so
            // multi-file windows never deadlock a saturated global Rayon pool.
            let results: Vec<_> = self
                .workers
                .get()
                .map_err(|e| (start, AddSourceError::Sink(e)))?
                .install(|| {
                    batch
                        .par_iter()
                        .map(|s| self.parse_document(s, window, None))
                        .collect()
                });
            for (i, result) in results.into_iter().enumerate() {
                self.add_prefixes(result.map_err(|e| (start + i, e))?);
            }
            start += window;
        }
        Ok(())
    }

    /// Parse the sources of `run` with several readers at a time, which share the parser
    /// workers and their encoders. A batch then holds quads of several documents, and no
    /// document ends with a small batch per worker.
    ///
    /// The error returned is that of the first damaged document in the order of `sources`,
    /// as if they were read one by one. After a failure the documents before the failed
    /// one are still read, and no later one is started. Those being read are read to
    /// their end. An interrupt or a failed write ends the run without that search.
    fn add_lanes(
        &self,
        sources: &[Source],
        run: &lines::Lanes,
    ) -> std::result::Result<(), (usize, AddSourceError)> {
        let shared = self.shared_parsers(run.readers);
        let next = AtomicUsize::new(0);
        // Documents from this one on are not started.
        let end = AtomicUsize::new(usize::MAX);
        let mut results: Vec<_> = std::thread::scope(|scope| {
            let read = || {
                let mut results = Vec::new();
                while let Some(&i) = run.order.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if i >= end.load(Ordering::Relaxed) {
                        continue;
                    }
                    let parse = || {
                        let result = self.interrupted().map_err(AddSourceError::Sink);
                        let result = result.and_then(|()| {
                            self.report(&format!("parsing {}", sources[i].name));
                            self.parse_document(&sources[i], 1, Some(&shared))
                        });
                        let stop = match &result {
                            Ok(_) => usize::MAX,
                            Err(AddSourceError::Sink(
                                Error::Cancelled | Error::StorageFull(_) | Error::Io(_),
                            )) => 0,
                            Err(_) if self.interrupted().is_err() => 0,
                            Err(_) => i,
                        };
                        (result, stop)
                    };
                    // Caught here, a panic still tells its document. The callbacks for
                    // interrupts and progress are the caller's and can panic too.
                    let (result, stop) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(parse))
                            .unwrap_or_else(|_| (Err(AddSourceError::Sink(panicked())), i));
                    end.fetch_min(stop, Ordering::Relaxed);
                    results.push((i, result));
                }
                results
            };
            let handles: Vec<_> = (0..run.readers).map(|_| scope.spawn(read)).collect();
            handles
                .into_iter()
                .flat_map(|h| {
                    h.join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
        results.sort_by_key(|(i, _)| *i);
        for (i, result) in results {
            self.add_prefixes(result.map_err(|e| (i, e))?);
        }
        let flushed = self.workers.get().and_then(|pool| {
            pool.install(|| {
                shared
                    .idle
                    .into_inner()
                    .into_par_iter()
                    .try_for_each(QuadSink::finish)
            })
        });
        flushed.map_err(|e| {
            self.record_failure(&e);
            (run.sources.end - 1, AddSourceError::Sink(e))
        })
    }

    fn shared_parsers(&self, readers: usize) -> SharedParsers<'_> {
        SharedParsers {
            readers,
            workers: sparkles_io::io::LineWorkers::new(self.memory.workers),
            idle: Mutex::new(Vec::new()),
            no_scope: Arc::new(LabelScope::new(self.tmp.path(), 0, self.parse_disk.clone())),
        }
    }

    fn parse_document<'b>(
        &'b self,
        src: &Source,
        documents: usize,
        shared: Option<&SharedParsers<'b>>,
    ) -> std::result::Result<BTreeMap<String, String>, AddSourceError> {
        struct TrackedSink<'a, S> {
            src: &'a Source,
            preview_rows: Option<&'a (u64, AtomicU64)>,
            inner: S,
            sink_err: Arc<Mutex<Option<Error>>>,
        }
        impl<S: QuadSink> QuadSink for TrackedSink<'_, S> {
            fn quad(&mut self, mut q: Quad) -> Result<()> {
                if self.src.skip_dump_record(&q) {
                    return Ok(());
                }
                if let Some((limit, rows)) = self.preview_rows
                    && rows.fetch_add(1, Ordering::Relaxed) >= *limit
                {
                    self.sink_err
                        .lock()
                        .get_or_insert_with(|| preview_too_large(*limit));
                    return Err(Error::Cancelled);
                }
                self.src.link_stored(&mut q, |_, _| {});
                self.inner.quad(q).map_err(|e| {
                    self.sink_err.lock().get_or_insert(e);
                    Error::Cancelled
                })
            }
            fn finish(self) -> Result<()> {
                let sink_err = self.sink_err;
                self.inner.finish().map_err(|e| {
                    sink_err.lock().get_or_insert(e);
                    Error::Cancelled
                })
            }
            fn poll(&mut self) -> Result<()> {
                self.inner.poll().map_err(|e| {
                    self.sink_err.lock().get_or_insert(e);
                    Error::Cancelled
                })
            }
        }
        impl lines::LineSink for TrackedSink<'_, Lent<'_, '_>> {
            fn records(&mut self, rows: &[lines::Record<'_>]) -> Result<()> {
                // Probe object IRIs together before chasing the candidates'
                // key bytes. Subjects and predicates have last-value caches.
                if let [row] = rows {
                    return self.encode(*row, None);
                }
                let mut probes = [None; lines::LOOKUP_WINDOW];
                let probes = &mut probes[..rows.len()];
                for (row, slot) in rows.iter().zip(probes.iter_mut()) {
                    if let lines::Object::Iri(iri) = row.object {
                        *slot = Some(self.inner.encoder.probe_iri(iri));
                    }
                }
                for (&row, &probe) in rows.iter().zip(probes.iter()) {
                    self.encode(row, probe)?;
                }
                Ok(())
            }
        }
        impl TrackedSink<'_, Lent<'_, '_>> {
            fn encode(&mut self, row: lines::Record<'_>, probe: Option<IriProbe>) -> Result<()> {
                if row.graph == lines::Graph::Iri(crate::guard::RUNS_GRAPH)
                    && self.src.graph.is_none()
                    && !self.src.triples_only
                {
                    return Ok(());
                }
                let graph = match row.graph {
                    lines::Graph::Default => match self.src.graph.as_ref() {
                        Some(g) => lines::Graph::Iri(g.as_str()),
                        None => lines::Graph::Default,
                    },
                    other => other,
                };
                if let Some((limit, rows)) = self.preview_rows
                    && rows.fetch_add(1, Ordering::Relaxed) >= *limit
                {
                    self.sink_err
                        .lock()
                        .get_or_insert_with(|| preview_too_large(*limit));
                    return Err(Error::Cancelled);
                }
                let encoder = &mut self.inner.encoder;
                encoder
                    .encode_record(row, graph, self.src.stored_nodes, probe)
                    .map_err(|e| {
                        encoder.b.record_failure(&e);
                        self.sink_err.lock().get_or_insert(e);
                        Error::Cancelled
                    })
            }
        }
        let mut scope = LabelScope::new(
            self.tmp.path(),
            self.memory.share(512) / shared.map_or(documents, |s| s.readers),
            self.parse_disk.clone(),
        );
        scope.stored = src.stored_nodes.map(|_| labels::IssuedNodes {
            ordinals: self.stored_ordinals,
            first: self.opts.first_bnode,
        });
        let scope = Arc::new(scope);
        let sink_err: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));
        let file = self.load.as_deref().and_then(|load| load.file(src));
        let document = self.load.as_deref().map(|load| load.document(src));
        let read = document.as_ref().map(|d| move |n: u64| d.read(n));
        let on_read = read
            .as_ref()
            .filter(|_| document.as_ref().is_some_and(|d| d.counts()))
            .map(|f| f as &(dyn Fn(u64) + Sync));
        let start = debug_start();
        let make_sink = || TrackedSink {
            src,
            preview_rows: self.preview_rows.as_ref(),
            inner: {
                let idle = shared.and_then(|s| s.idle.lock().pop());
                let mut encoder = idle.unwrap_or_else(|| {
                    // Successful parsers explicitly finish their sinks. On an
                    // error, discard any incomplete batch without retrying I/O.
                    let mut encoder = self.encoder(scope.clone());
                    encoder.flush_on_drop = false;
                    encoder
                });
                encoder.start_document(scope.clone(), file);
                Lent { encoder, shared }
            },
            sink_err: Arc::clone(&sink_err),
        };
        let workers = shared.map(|s| &s.workers);
        let parsed = lines::parse(src, self.memory, documents, workers, on_read, make_sink);
        if let Some(start) = start {
            tracing::debug!(target: "sparkles::builder", source = %src.name, documents,
                elapsed_us = start.elapsed().as_micros(), "bulk document");
        }
        match parsed {
            Ok(prefixes) => {
                if let Some(document) = document {
                    document.finish();
                }
                Ok(prefixes)
            }
            Err(e) => {
                if let Some(se) = sink_err.lock().take() {
                    return Err(AddSourceError::Sink(se));
                }
                if let Some(document) = document {
                    document.fail(&e);
                }
                self.record_failure(&e);
                Err(AddSourceError::Source(e))
            }
        }
    }

    // Explicit calls return the original error. Keep a diagnostic for finish
    // even if the caller ignores that result and continues encoding.
    fn record_failure(&self, error: &Error) {
        self.flush_error
            .lock()
            .get_or_insert_with(|| Error::invalid(format!("bulk encoding failed: {error}")));
    }

    /// The quads parsed so far, duplicates included.
    pub(crate) fn input_quads(&self) -> u64 {
        self.input_quads.load(Ordering::Relaxed)
    }

    pub(crate) fn mapped(
        &self,
        produce: impl FnOnce(&mut dyn FnMut(Quad) -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        let scope = self.new_scope();
        // Use the same bounded queue and worker count as one RDF document.
        sparkles_io::io::pipe_quads(
            self.memory.workers,
            || crate::io::SinkAdapter(self.encoder(scope.clone())),
            |emit| {
                produce(&mut |q| {
                    crate::nesting::check_triple_term(&q.object)?;
                    let subject = match &q.subject {
                        NamedOrBlankNode::NamedNode(n) => n.as_str(),
                        NamedOrBlankNode::BlankNode(n) => n.as_str(),
                    };
                    let graph = match &q.graph_name {
                        GraphName::DefaultGraph => "",
                        GraphName::NamedNode(n) => n.as_str(),
                        GraphName::BlankNode(n) => n.as_str(),
                    };
                    let bytes = crate::explain::term_bytes(&q.object)
                        .saturating_add(subject.len())
                        .saturating_add(q.predicate.as_str().len())
                        .saturating_add(graph.len())
                        .saturating_add(size_of::<Quad>());
                    emit(q, bytes as u64)
                })
            },
        )
    }

    pub fn new_scope(&self) -> Arc<LabelScope> {
        Arc::new(LabelScope::new(
            self.tmp.path(),
            self.memory.share(512),
            self.parse_disk.clone(),
        ))
    }

    pub(crate) fn archive_encoder(&self, next_ordinal: u64) -> Encoder<'_> {
        let mut scope = self.new_scope();
        Arc::get_mut(&mut scope)
            .expect("fresh label scope")
            .archive_ordinals = Some(next_ordinal);
        self.encoder(scope)
    }

    pub fn encoder(&self, scope: Arc<LabelScope>) -> Encoder<'_> {
        Encoder {
            b: self,
            scope,
            keys: KeySet::default(),
            quads: QuadBuf::default(),
            order: Vec::new(),
            rank: Vec::new(),
            keybuf: Vec::with_capacity(128),
            taken: 0,
            file: None,
            file_start: 0,
            files: Vec::new(),
            flush_on_drop: true,
            last_s: u32::MAX,
            last_p: u32::MAX,
            iri_cache: Box::new([(0, u32::MAX); IRI_CACHE]),
            tapped: Vec::new(),
            tap_keys: FxHashMap::default(),
        }
    }

    /// Write a batch: its keys sorted as a partial vocabulary, and its quads with each
    /// local id replaced by the rank of its key. The hot keys of the batch (see
    /// [`hotkeys`]) are left out of the partial vocabulary. They are numbered after the
    /// ranks in the order of their hot ids, and the list of their hot ids is written
    /// instead. `order` and `rank` are buffers kept by the encoder. `files` says how many of
    /// the quads count for which source of the load.
    fn write_batch(
        &self,
        keys: &KeySet,
        quads: &QuadBuf,
        order: &mut Vec<u32>,
        rank: &mut Vec<u32>,
        files: &[(Option<usize>, u64)],
        trigger: &'static str,
    ) -> Result<()> {
        if quads.is_empty() {
            return Ok(());
        }
        let start = debug_start();
        let id = self
            .next_batch
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::invalid("bulk batch count overflow"))?;
        let key_count =
            u32::try_from(keys.len()).map_err(|_| Error::invalid("bulk key count overflow"))?;
        const NOT_HOT: u32 = u32::MAX;
        rank.clear();
        rank.resize(keys.len(), NOT_HOT);
        order.clear();
        // The first batch of each parser thread looks for no hot keys, so that a load
        // of one batch per thread does not fill the filter of seen keys. Its keys are
        // not recorded as seen either, which loses little on a load of many batches.
        if self.memory.hot_key_bytes > 0 && id >= self.opts.threads.max(1) {
            self.hot.classify_batch(keys, rank);
            order.extend((0..key_count).filter(|&i| rank[i as usize] == NOT_HOT));
        } else {
            order.extend(0..key_count);
        }
        // Its 16 bytes per key are free again before `used` takes 8 per hot key.
        keysort::sort(|id| keys.key(id), order);
        let own = order.len() as u32;
        // Numbered this way, the batch's values stay below its number of keys, as they
        // were without hot keys, and the columns of its quads compress as well.
        let mut used: Vec<(u32, u32)> = rank
            .iter()
            .enumerate()
            .filter(|(_, h)| **h != NOT_HOT)
            .map(|(i, &h)| (h, i as u32))
            .collect();
        used.par_sort_unstable();
        for (j, &(_, local)) in used.iter().enumerate() {
            rank[local as usize] = own + j as u32;
        }
        for (r, &local) in order.iter().enumerate() {
            rank[local as usize] = r as u32;
        }
        if !used.is_empty() {
            let n = hotkeys::write_list(
                &self.tmp.path().join(format!("b{id}.h")),
                used.iter().map(|&(h, _)| h),
                &self.parse_disk,
            )?;
            self.tmp_bytes.add(iostat::Tmp::HotLists, n);
        }
        let (samples, voc_bytes, max_key) = vocabmerge::write_partial(
            &self.tmp.path().join(format!("b{id}.voc")),
            order.iter().map(|&i| keys.key(i)),
            &self.metadata,
            self.memory.sample_budget(),
            &self.parse_disk,
        )?;
        self.tmp_bytes.add(iostat::Tmp::PartialVocab, voc_bytes);
        let q_bytes = runs::write_run_from(
            &self.tmp.path().join(format!("b{id}.q")),
            quads.len(),
            self.memory.flush_group,
            &self.parse_disk,
            |r, out| quads.expand(r, rank, out),
        )?;
        self.tmp_bytes.add(iostat::Tmp::Quads, q_bytes);
        self.input_quads
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(quads.len() as u64)
            })
            .map_err(|_| Error::invalid("bulk input count overflow"))?;
        if let Some(load) = &self.load {
            for &(file, quads) in files {
                load.encoded(quads, file);
            }
        }
        if quads.named_graphs() {
            self.named_graphs.store(true, Ordering::Relaxed);
        }
        // A pre-encoded Slot::Id is already a label, never a rank to shift.
        let has_vocab_id = quads.wide.iter().any(|&id| Id(id).tag() == Tag::Vocab);
        let narrow = quads.wide.iter().copied().all(sort::fits);
        let triple = quads.triple_resources();
        if let Some(start) = start {
            tracing::debug!(target: "sparkles::builder", id, files = files.len(), trigger, rows = quads.len(),
                keys = key_count, key_bytes = keys.bytes(), wide = quads.wide.len(),
                hot = used.len(), voc_bytes, elapsed_us = start.elapsed().as_micros(), "bulk flush");
        }
        self.batches.lock().push(BatchInfo {
            narrow,
            triple,
            has_vocab_id,
            id,
            pos: 0,
            keys: own as u64,
            hot: used.len() as u64,
            voc_bytes,
            max_key,
            quads: quads.len() as u64,
            samples,
        });
        Ok(())
    }

    /// Run the merge / sort phases and write the generation. Returns index metadata.
    pub fn finish(self) -> Result<IndexMeta> {
        self.finish_as(None, false, None)
    }

    /// Opt in to a full partitioned generation. The caller supplies its
    /// physical origin and raises any containing dataset's reader floor.
    pub fn finish_format6(self, dataset: uuid::Uuid, generation: u32) -> Result<IndexMeta> {
        self.finish_partitioned(
            dataset,
            generation,
            crate::format6::new_base_prefers_virtual_gspo(),
        )
    }

    pub(crate) fn finish_partitioned(
        self,
        dataset: uuid::Uuid,
        generation: u32,
        prefer_virtual: bool,
    ) -> Result<IndexMeta> {
        self.finish_as(Some((dataset, generation)), prefer_virtual, None)
    }

    /// Finish a build without sources of its own, which takes the prefixes of `store`.
    /// They are copied once the working sets of the build are gone, and a copy that does
    /// not fit in the build's memory is refused before it is made. `origin` selects a
    /// partitioned generation.
    pub(crate) fn finish_with_prefixes_of(
        self,
        store: &crate::store::Store,
        origin: Option<(uuid::Uuid, u32)>,
        prefer_virtual: bool,
    ) -> Result<IndexMeta> {
        self.finish_as(origin, prefer_virtual, Some(store))
    }

    fn finish_as(
        mut self,
        origin: Option<(uuid::Uuid, u32)>,
        prefer_virtual: bool,
        prefixes_of: Option<&crate::store::Store>,
    ) -> Result<IndexMeta> {
        if origin.is_some_and(|(dataset, _)| dataset.is_nil()) {
            return Err(Error::invalid("nil dataset UUID"));
        }
        // Keep the builder and its grant on the caller for deferred wake
        // callbacks. Never occupy a compute worker while sending batches
        // or joining permutation writers that need that same pool.
        if let Some(error) = self.flush_error.get_mut().take() {
            return Err(error);
        }
        let mut batches = std::mem::take(&mut *self.batches.lock());
        batches.sort_by_key(|b| b.id);
        for (i, b) in batches.iter_mut().enumerate() {
            b.pos = i;
        }
        let total_in = batches
            .iter()
            .try_fold(0u64, |sum, b| sum.checked_add(b.quads))
            .ok_or_else(|| Error::invalid("bulk input count overflow"))?;
        if total_in != self.input_quads() || batches.len() != *self.next_batch.get_mut() {
            return Err(Error::Corrupt("incomplete bulk batch set".into()));
        }
        // the hot keys are one more partial vocabulary, after the batches
        let hot = std::mem::replace(&mut self.hot, hotkeys::HotKeys::new(0));
        let hot_keys = hot.len() as u64;
        let hot_voc = self.tmp.path().join("hot.voc");
        let ((hot_samples, hot_bytes, hot_max), hot_order) = if hot_keys > 0 {
            self.workers.get()?.install(|| {
                hot.write(|keys| {
                    vocabmerge::write_partial(
                        &hot_voc,
                        keys,
                        &self.metadata,
                        self.memory.sample_budget(),
                        &self.parse_disk,
                    )
                })
            })?
        } else {
            ((Vec::new(), 0, 0), Vec::new())
        };
        self.tmp_bytes.add(iostat::Tmp::PartialVocab, hot_bytes);
        self.phase_done("parse");
        self.report(&format!(
            "merging {} partial vocabularies ({} input quads, {} hot keys)",
            batches.len(),
            total_in,
            hot_keys
        ));

        // ---- 2. vocabulary merge -------------------------------------------------
        self.interrupted()?;
        self.begin(LoadPhase::Vocabulary);
        let mut parts: Vec<vocabmerge::Partial> = batches
            .iter_mut()
            .map(|b| vocabmerge::Partial {
                voc: self.tmp.path().join(format!("b{}.voc", b.id)),
                keys: b.keys,
                bytes: b.voc_bytes,
                max_key: b.max_key,
                samples: std::mem::take(&mut b.samples),
            })
            .collect();
        if hot_keys > 0 {
            parts.push(vocabmerge::Partial {
                voc: hot_voc,
                keys: hot_keys,
                bytes: hot_bytes,
                max_key: hot_max,
                samples: hot_samples,
            });
        }
        let mut full = origin.map(|id| {
            Full::new(
                &self.dir,
                self.tmp.path(),
                id,
                total_in,
                self.memory.share(256),
            )
        });
        let (terms, maps) = self.workers.get()?.install(|| {
            vocabmerge::merge(
                &self.dir,
                self.tmp.path(),
                &parts,
                self.memory.workers,
                self.memory,
                self.opts.vocab_codec.unwrap_or_default(),
                full.as_mut(),
                &self.tmp_bytes,
                &self.parse_disk,
                &|| self.interrupted(),
                &|part| self.step(LoadPhase::Vocabulary, part),
            )
        })?;
        for p in parts {
            std::fs::remove_file(p.voc)?;
            self.parse_disk.release(p.bytes);
        }
        // the global id of each hot id
        let mut hot = vec![0u64; hot_keys as usize];
        if hot_keys > 0 {
            let (ids, _lease) =
                maps.read_with_room(batches.len(), hot_keys, 0, &|| self.interrupted())?;
            for (&h, g) in hot_order.iter().zip(ids) {
                hot[h as usize] = g;
            }
        }
        drop(hot_order);
        self.phase_done("vocabulary merge");
        self.report(&format!("vocabulary: {terms} terms"));

        // ---- 3. remap and sort; 4. permutations ------------------------------------
        let fsst = self.opts.vocab_codec.unwrap_or_default() == VocabCodec::Fsst;
        if let Some(full) = &mut full {
            full.set_grid(terms)?;
        }
        self.full = full;
        let vocab = match &self.full {
            Some(full) => full.vocab()?,
            None => Vocab::open_codec(&self.dir, fsst)?,
        };
        let rdf_type = vocab
            .find_id(&id::iri_key(oxrdf::vocab::rdf::TYPE.as_str()))
            .map(|id| id.0);
        let rdf_reifies = vocab.find_id(crate::reifiers::RDF_REIFIES_KEY);
        drop(vocab);
        let named = self.named_graphs.load(Ordering::Relaxed);
        let virtual_gspo = prefer_virtual && !named;
        if let Some(full) = &mut self.full {
            full.default_gspo = virtual_gspo;
        }
        let plan = Plan::new(named, virtual_gspo);
        // Decide once across all batches, before the first chunk is remapped.
        let narrow = terms <= 1 << 28
            && batches.iter().all(|b| b.narrow)
            && (self.full.is_none() || !batches.iter().any(|b| b.has_vocab_id));
        let triple = !narrow
            && !named
            && terms <= 1 << 31
            && batches.iter().all(|b| b.triple && !b.has_vocab_id);
        tracing::debug!(target: "sparkles::builder", partitioned = self.full.is_some(),
            virtual_gspo, named, narrow, triple, "bulk index plan");
        if total_in >= runs::PAR_SORT_MIN as u64 && self.memory.sort_workers > self.memory.workers {
            self.workers = BulkWorkers::new(self.memory.sort_workers);
        }
        self.begin(LoadPhase::Sorting);
        let mut resident = None;
        let in_mem_limit = if narrow || triple {
            self.sort_quads_for::<sort::Triple>(&batches)
                .min(self.memory.share(768) / size_of::<sort::Triple>())
        } else {
            self.sort_quads_for::<Key>(&batches)
                .min(self.memory.share(768) / size_of::<Key>())
        };
        let mut built = if total_in <= in_mem_limit as u64 {
            let built = if narrow {
                self.build_in_memory::<sort::Compact>(
                    &batches,
                    maps,
                    hot,
                    &plan,
                    rdf_type,
                    &mut resident,
                )?
            } else if triple {
                self.build_in_memory::<sort::Triple>(
                    &batches,
                    maps,
                    hot,
                    &plan,
                    rdf_type,
                    &mut resident,
                )?
            } else {
                self.build_in_memory::<Key>(&batches, maps, hot, &plan, rdf_type, &mut resident)?
            };
            self.phase_done("sort and permutations");
            built
        } else {
            let runs = self.workers.get()?.install(|| {
                if narrow {
                    self.sorted_runs::<sort::Compact>(&batches, maps, &hot, &plan)
                } else if triple {
                    self.sorted_runs::<sort::Triple>(&batches, maps, &hot, &plan)
                } else {
                    self.sorted_runs::<Key>(&batches, maps, &hot, &plan)
                }
            })?;
            drop(hot);
            self.phase_done("chunk sorts");
            let built = if narrow {
                self.merge_runs::<sort::Compact>(runs, &plan, rdf_type)?
            } else if triple {
                self.merge_runs::<sort::Triple>(runs, &plan, rdf_type)?
            } else {
                self.merge_runs::<Key>(runs, &plan, rdf_type)?
            };
            self.phase_done("permutations");
            built
        };
        self.begin(LoadPhase::Writing);
        // statistics in Perm::ALL order: POS adds to the predicates PSO found
        built.sort_by_key(|(p, _, _, _)| p.index());
        let mut node_sets_seen = self.opts.node_sets_seen;
        let subject_items = built
            .iter()
            .find_map(|(_, col, _, _)| col.as_ref()?.subject_item_bound())
            .expect("POS statistics");
        let mut stats = Stats::default();
        let mut patterns = None;
        let mut stats_credit = Vec::new();
        for (perm, col, n, ranges) in built {
            if let Some(full) = &mut self.full {
                let (_, output) = full
                    .permutations
                    .outputs()
                    .find(|(p, _)| *p == perm)
                    .unwrap();
                *output = ranges;
            }
            if let Some(col) = col {
                node_sets_seen = col.node_set_limit(node_sets_seen);
                let (scratch, retained) = col.finalization_bytes(subject_items);
                let _scratch = self
                    .collector_pool
                    .reserve(scratch)
                    .map_err(memory::refused)?;
                stats_credit.push(
                    self.collector_pool
                        .reserve(retained)
                        .map_err(memory::refused)?,
                );
                let (collector, credit) = col.finish(&mut stats);
                stats_credit.push(credit);
                if let Some(p) = collector {
                    patterns = Some(p);
                }
            }
            stats.record_permutation(perm, n)?;
        }
        let rows = stats.quads;
        if virtual_gspo {
            stats.record_permutation(Perm::Gspo, rows)?;
            if rows != 0 {
                stats.graphs.push((crate::id::Id::DEFAULT_GRAPH.0, rows));
            }
        }
        stats.predicates.sort_by_key(|p| p.p);
        // the patterns are written before meta.json, which publishes the generation
        let patterns = match patterns {
            Some(p) => {
                self.interrupted()?;
                self.report("writing predicate patterns");
                let info = p.finish(&self.dir)?;
                if let Some(reason) = &info.skipped {
                    self.report(&format!("skipped predicate patterns: {reason}"));
                }
                self.phase_done("predicate patterns");
                self.step(LoadPhase::Writing, 0.3);
                info
            }
            None => crate::patterns::PatternInfo::skipped(crate::patterns::DISABLED_FOR_BUILD),
        };
        let available = self
            .memory
            .bytes
            .saturating_sub(stats.heap_bytes() as usize);
        if let Some(c) = stats.correlations.get_mut() {
            self.interrupted()?;
            self.report("counting node sets");
            let (sets, rest, links) = correlations::node_sets_budgeted(
                &self.dir,
                rdf_type,
                self.opts.threads,
                node_sets_seen,
                available,
                &stats.predicates,
                resident.take(),
                self.full.as_ref(),
                &|| self.interrupted(),
            )?;
            c.node_sets = sets.into();
            c.node_rest = rest;
            c.links = Some(links);
            self.phase_done("node sets");
            self.step(LoadPhase::Writing, 0.6);
        }
        let reifiers = if rdf_reifies.is_some() {
            self.interrupted()?;
            self.report("writing reifier index");
            let (vocab, pos) = match &self.full {
                Some(full) => (full.vocab()?, full.index(Perm::Pos, available / 10)?),
                None => (
                    Vocab::open_codec(&self.dir, fsst)?,
                    crate::index::PermIndex::open(&self.dir, Perm::Pos)?,
                ),
            };
            let info = crate::reifiers::build(&self.dir, &vocab, &pos, rdf_reifies, &|| {
                self.interrupted()
            })?;
            self.phase_done("reifier index");
            self.step(LoadPhase::Writing, 0.7);
            info
        } else {
            crate::reifiers::ReifierInfo::empty()
        };

        let codec = self.opts.vocab_codec.unwrap_or_default();
        let mut meta = IndexMeta::generation(
            rows,
            terms,
            self.next_bnode.load(Ordering::Relaxed),
            BTreeMap::new(),
            codec.features(),
            patterns,
            reifiers,
        );
        stats.write_files(&self.dir)?;
        // Only the directory outlives the phases.
        drop((stats_credit, resident, batches));
        let mut held = memory::pool(self.memory.bytes)
            .reserve(self.full.as_ref().map_or(0, Full::directory_bytes))
            .map_err(memory::refused)?;
        if let Some(full) = self.full.take() {
            full.finish(&mut meta, codec, &|| self.interrupted())?;
        }
        let sourced = std::mem::take(&mut *self.prefixes.lock());
        meta.prefixes = match prefixes_of {
            Some(store) => {
                debug_assert!(sourced.is_empty(), "the build has prefixes of its own");
                store.prefixes_admitted(|bytes| held.try_grow(bytes).map_err(memory::refused))?
            }
            None => sourced,
        };
        std::fs::remove_dir_all(self.tmp.path())?;
        self.tmp.disable_cleanup(true);
        meta.sync_streamed(&self.dir)?;
        drop(held);
        {
            let mut phases = self.phases.lock();
            phases.0.end("statistics", &self.tmp_bytes);
            phases.1.end("total", &self.tmp_bytes);
        }
        let index_bytes: u64 = std::fs::read_dir(&self.dir)?
            .filter_map(|e| e.ok()?.metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum();
        tracing::info!(
            target: "sparkles::builder",
            "index files: {:.1} MB",
            index_bytes as f64 / 1e6
        );
        self.report(&format!("index complete: {rows} quads, {terms} terms"));
        Ok(meta)
    }

    /// Maximum rows of `R` that fit inside the build's sort-chunk byte allowance.
    /// Packed 16-byte rows (`Compact`, `Triple`) hold 2x as many rows within the exact
    /// same byte budget, halving external sort chunks and k-way merge fan-in.
    fn row_budget<R: sort::Row>(&self) -> usize {
        #[cfg(test)]
        if self.opts.sort_mem_quads.is_some() {
            return self.memory.sort_mem_quads.max(1);
        }
        self.memory
            .sort_mem_quads
            .saturating_mul(size_of::<Key>() / size_of::<R>())
            .max(1)
    }

    /// Read the batches of `chunk` into `buf`, remapped to global ids by `maps` and by
    /// `hot` (the global id of each hot id), and delete them. `loaded` counts the quads of
    /// all chunks, for the progress.
    fn load_chunk<R: sort::Row>(
        &self,
        chunk: &[BatchInfo],
        maps: &vocabmerge::Maps,
        hot: &[u64],
        buf: &mut Vec<R>,
        loaded: &AtomicU64,
    ) -> Result<()> {
        let start = debug_start();
        let n: usize = chunk.iter().map(|b| b.quads as usize).sum();
        let limit = self.row_budget::<R>();
        if n > limit {
            return Err(memory::exceeded(
                limit.saturating_mul(size_of::<R>()),
                n.saturating_mul(size_of::<R>()),
            ));
        }
        if chunk.first().is_some_and(|b| b.pos == 0) {
            self.report(&format!("sorting with {}-byte keys", size_of::<R>()));
        }
        // Every row is overwritten below. Fill in parallel only what no earlier chunk did.
        if buf.is_empty() {
            rayon::iter::repeat_n(R::default(), n).collect_into_vec(buf);
        } else {
            buf.resize(n, R::default());
        }
        let mut parts = Vec::with_capacity(chunk.len());
        let mut rest = buf.as_mut_slice();
        for b in chunk {
            let (part, r) = rest.split_at_mut(b.quads as usize);
            parts.push((b.quads, (b, part)));
            rest = r;
        }
        remap_groups(parts, self.memory.remappers)
            .into_par_iter()
            .try_for_each(|(_, group)| -> Result<()> {
                let mut block = Vec::new();
                let mut decoder = codec::BlockDecoder::new()?;
                let mut since_check = 0;
                for (b, out) in group {
                    let qp = self.tmp.path().join(format!("b{}.q", b.id));
                    let bad = || Error::Corrupt(format!("batch file {}", qp.display()));
                    let (mut map, _lease) =
                        maps.read_with_room(b.pos, b.keys, b.hot, &|| self.interrupted())?;
                    if b.hot > 0 {
                        let hp = self.tmp.path().join(format!("b{}.h", b.id));
                        for h in hotkeys::read_list(&hp, b.hot)? {
                            map.push(*hot.get(h as usize).ok_or_else(bad)?);
                        }
                        std::fs::remove_file(&hp)?;
                    }
                    let mut r = runs::RunReader::open(&qp)?;
                    let mut at = 0;
                    while r.next_block_into_with_decoder(&mut block, &mut decoder)? {
                        let dst = out.get_mut(at..at + block.len()).ok_or_else(bad)?;
                        for (q, k) in dst.iter_mut().zip(&block) {
                            since_check += 1;
                            if since_check == INTERRUPT_EVERY {
                                self.interrupted()?;
                                since_check = 0;
                            }
                            let mut row = [0; 4];
                            for (v, &x) in row.iter_mut().zip(k) {
                                *v = if Id(x).tag() == Tag::Local {
                                    let g = map.get(Id(x).payload() as usize).ok_or_else(bad)?;
                                    if let Some(full) = &self.full {
                                        let label = (*g as u128 + 1) << full.shift;
                                        if label >= 1 << 60 {
                                            return Err(bad());
                                        }
                                        // Grid labels preserve rank order but can use all 60
                                        // payload bits. Only compact sort rows defer the shift.
                                        Id::new(
                                            Tag::Vocab,
                                            if R::COMPACT { *g } else { label as u64 },
                                        )
                                        .0
                                    } else {
                                        crate::vocab::VocabRank(*g).format5_id().ok_or_else(bad)?.0
                                    }
                                } else {
                                    x
                                };
                            }
                            *q = R::pack(row)?;
                        }
                        at += block.len();
                    }
                    if at != out.len() {
                        return Err(bad());
                    }
                    std::fs::remove_file(&qp)?;
                    let n = loaded.fetch_add(b.quads, Ordering::Relaxed) + b.quads;
                    self.step(
                        LoadPhase::Sorting,
                        n as f64 / self.input_quads().max(1) as f64,
                    );
                }
                Ok(())
            })?;
        if let Some(start) = start {
            tracing::debug!(target: "sparkles::builder", rows = n, batches = chunk.len(),
                elapsed_us = start.elapsed().as_micros(), "bulk remap");
        }
        Ok(())
    }

    /// Phase 3 for input larger than the sort budget: per chunk of batches, one sorted
    /// run per order of the plan. Returns the run files of each order.
    fn sorted_runs<R: sort::Row>(
        &self,
        batches: &[BatchInfo],
        maps: vocabmerge::Maps,
        hot: &[u64],
        plan: &Plan,
    ) -> Result<Vec<Vec<tempfile::TempPath>>> {
        let sizes: Vec<u64> = batches.iter().map(|b| b.quads).collect();
        let chunks: Vec<&[BatchInfo]> = pack(&sizes, self.sort_quads_for::<R>(batches) as u64)
            .into_iter()
            .map(|range| &batches[range])
            .collect();
        let mut runs: Vec<Vec<tempfile::TempPath>> =
            (0..plan.orders.len()).map(|_| Vec::new()).collect();
        // Reserve once. A slightly larger second chunk must not double the array.
        let largest = chunks
            .iter()
            .map(|c| c.iter().map(|b| b.quads as usize).sum())
            .max()
            .unwrap_or(0);
        let mut buf: Vec<R> = Vec::with_capacity(largest);
        let loaded = AtomicU64::new(0);
        let pso = plan
            .orders
            .iter()
            .position(|&(p, _)| p == Perm::Pso)
            .unwrap();
        #[cfg(test)]
        self.dispatch
            .sort_pool
            .store(rayon::current_num_threads(), Ordering::Relaxed);
        for (c, chunk) in chunks.iter().enumerate() {
            self.interrupted()?;
            self.report(&format!(
                "sorting chunk {} of {} ({} quads)",
                c + 1,
                chunks.len(),
                chunk.iter().map(|b| b.quads).sum::<u64>()
            ));
            self.load_chunk(chunk, &maps, hot, &mut buf, &loaded)?;
            let mut cur = Perm::Spo;
            let shift = self.full.as_ref().map(|f| f.shift);
            let group = self.memory.remappers * 2;
            let mut derived_pso = false;
            for (o, (first, _)) in plan.orders.iter().enumerate() {
                if *first == Perm::Pso && derived_pso {
                    continue;
                }
                self.interrupted()?;
                let start = debug_start();
                #[cfg(test)]
                self.dispatch.sorts.fetch_add(1, Ordering::Relaxed);
                R::sort_as(&mut buf, cur, *first);
                cur = *first;
                if o == 0 {
                    buf.dedup();
                }
                let timing = start.map(|start| (start, Instant::now()));
                let p = self.tmp.path().join(format!("run-{}-{c}", first.name()));
                let p = tempfile::TempPath::try_from_path(p)?;
                let n = R::write(&p, &buf, group, shift, *first)?;
                if let Some((start, sorted)) = timing {
                    tracing::debug!(target: "sparkles::builder", order = first.name(), rows = buf.len(),
                        sort_dedup_us = sorted.duration_since(start).as_micros(),
                        write_us = sorted.elapsed().as_micros(), "bulk sorted run");
                }
                self.tmp_bytes.add(iostat::Tmp::Runs, n);
                runs[o].push(p);
                if *first != Perm::Spo {
                    continue;
                }
                #[cfg(test)]
                self.dispatch.scatters.fetch_add(1, Ordering::Relaxed);
                // An interrupt ends the build here. Only a chunk that does not
                // suit the distribution goes on to the ordinary PSO sort.
                if let Some(dist) =
                    predicate::Distribution::scatter(&mut buf, self.memory.share(192), &|| {
                        self.interrupted()
                    })?
                {
                    let p = tempfile::TempPath::try_from_path(
                        self.tmp.path().join(format!("run-pso-{c}")),
                    )?;
                    let n = runs::try_write_run_from(
                        &p,
                        buf.len(),
                        group,
                        &Default::default(),
                        |range, out| {
                            self.interrupted()?;
                            dist.fill(&buf, range, shift, out);
                            Ok(())
                        },
                    )?;
                    self.tmp_bytes.add(iostat::Tmp::Runs, n);
                    runs[pso].push(p);
                    derived_pso = true;
                    #[cfg(test)]
                    self.dispatch.derived.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        maps.remove()?;
        Ok(runs)
    }

    /// Phase 4 for input larger than the sort budget: the runs of each order are merged
    /// in a thread of their own.
    fn merge_runs<R: sort::Row>(
        &self,
        mut runs: Vec<Vec<tempfile::TempPath>>,
        plan: &Plan,
        rdf_type: Option<u64>,
    ) -> Result<Vec<Built>> {
        self.interrupted()?;
        self.report(&format!("building permutations {}", plan.names()));
        self.begin_index(plan);
        let mut out = Vec::new();
        let patterns = if self.opts.patterns {
            self.opts.pattern_bytes
        } else {
            0
        };
        let concurrent = self.memory.orders.min(plan.orders.len());
        let shift = self.full.as_ref().map(|f| f.shift);
        for (orders, paths) in plan
            .orders
            .chunks(self.memory.orders)
            .zip(runs.chunks_mut(self.memory.orders))
        {
            let results: Vec<Result<Vec<Built>>> = std::thread::scope(|s| {
                let handles: Vec<_> = orders
                    .iter()
                    .zip(paths)
                    .map(|((first, derived), files)| {
                        s.spawn(move || {
                            let bytes =
                                runs::compact(files, self.memory.fan_in, self.interrupt.as_ref())?;
                            self.tmp_bytes.add(iostat::Tmp::Runs, bytes);
                            let parallel = self.input_quads() >= runs::PAR_SORT_MIN as u64
                                && self.memory.range_merge(files.len(), concurrent, patterns);
                            let start = debug_start();
                            let built = self.build_perms(*first, derived, rdf_type, |emit| {
                                if parallel {
                                    let pool = self.workers.get()?;
                                    let splits =
                                        ranges::merge::<R>(pool, files, *first, shift, emit)?;
                                    tracing::debug!(target: "sparkles::builder", order = first.name(),
                                        runs = files.len(), splits, "bulk range merge");
                                    #[cfg(test)]
                                    {
                                        let d = &self.dispatch;
                                        d.range_merges.fetch_add(1, Ordering::Relaxed);
                                        d.range_splits.fetch_add(splits, Ordering::Relaxed);
                                        d.merge_pool
                                            .store(pool.current_num_threads(), Ordering::Relaxed);
                                    }
                                    Ok(())
                                } else {
                                    std::thread::scope(|rs| {
                                        let mut cursors =
                                            runs::cursors(rs, files, self.memory.orders > 1)?;
                                        runs::merge(&mut cursors, emit)
                                    })
                                }
                            });
                            if let Some(start) = start {
                                tracing::debug!(target: "sparkles::builder", order = first.name(),
                                    parallel, write_us = start.elapsed().as_micros(), "bulk merged permutations");
                            }
                            files.clear();
                            built
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|_| Err(panicked())))
                    .collect()
            });
            for r in results {
                out.extend(r?);
            }
        }
        Ok(out)
    }

    /// Phases 3 and 4 for input that fits into the sort budget: one chunk, sorted in
    /// memory per order.
    fn build_in_memory<R: sort::Row>(
        &self,
        batches: &[BatchInfo],
        maps: vocabmerge::Maps,
        hot: Vec<u64>,
        plan: &Plan,
        rdf_type: Option<u64>,
        resident: &mut Option<correlations::SortedSpo>,
    ) -> Result<Vec<Built>> {
        let mut buf: Vec<R> = Vec::new();
        let loaded = AtomicU64::new(0);
        let pool = self.workers.get()?;
        pool.install(|| self.load_chunk(batches, &maps, &hot, &mut buf, &loaded))?;
        drop(hot);
        maps.remove()?;
        self.begin_index(plan);
        let sort = |rows: &mut Vec<R>, from: Perm, to: Perm, dedup: bool| {
            let start = debug_start();
            pool.install(|| R::sort_as(rows, from, to));
            if dedup {
                rows.dedup();
            }
            start.map(|t| t.elapsed())
        };
        let write = |rows: &[R],
                     (first, derived): &(Perm, Vec<Perm>),
                     sort_time: Option<std::time::Duration>| {
            let start = debug_start();
            let built = self.build_perms(*first, derived, rdf_type, |emit| {
                let shift = self.full.as_ref().map(|f| f.shift);
                rows.iter().try_for_each(|&k| emit(k.expand(shift, *first)))
            })?;
            if let (Some(sort_time), Some(start)) = (sort_time, start) {
                tracing::debug!(target: "sparkles::builder", order = first.name(), rows = rows.len(),
                    sort_dedup_us = sort_time.as_micros(),
                    write_us = start.elapsed().as_micros(), "bulk permutations");
            }
            Ok::<_, Error>(built)
        };

        // Deduplicate once before any copy. Keep the original allocation
        // for SPO so the node and sampled-link passes can consume it.
        let [spo, osp, remaining @ ..] = plan.orders.as_slice() else {
            unreachable!("every plan has SPO and OSP")
        };
        self.interrupted()?;
        self.report(&format!("building permutations {}", plan.names()));
        let osp_time = sort(&mut buf, Perm::Spo, osp.0, true);
        let patterns = if self.opts.patterns {
            self.opts.pattern_bytes
        } else {
            0
        };
        let metadata = self.metadata.lock().lease.bytes() as usize;
        let fits = |orders| {
            let room = self.memory.parallel_sort_bytes(orders, patterns, metadata);
            buf.capacity()
                .saturating_add(buf.len().saturating_mul(orders - 1))
                <= room / size_of::<R>()
        };
        let mut other = Vec::new();
        let out = if let [pso] = remaining
            && buf.len() >= 1 << 16
            && fits(2)
            && other.try_reserve_exact(buf.len()).is_ok()
        {
            // Two packed copies cost at most one full-width copy. Keep
            // feeders outside the compute pool so regrouping can use it.
            let mut objects = Vec::new();
            let split = R::COMPACT && fits(3) && objects.try_reserve_exact(buf.len()).is_ok();
            let copies = 1 + usize::from(split);
            tracing::debug!(target: "sparkles::builder", rows = buf.len(), orders = copies + 1,
                copy_bytes = copies * buf.len() * size_of::<R>(), "bulk parallel orders");
            self.interrupted()?;
            other.extend_from_slice(&buf);
            std::thread::scope(|scope| -> Result<Vec<Built>> {
                let predicate = scope.spawn(move || {
                    let elapsed = sort(&mut other, osp.0, pso.0, false);
                    write(&other, pso, elapsed)
                });
                let object = if split {
                    objects.extend_from_slice(&buf);
                    Some(scope.spawn(move || write(&objects, osp, osp_time)))
                } else {
                    None
                };
                let main = if split {
                    Ok(Vec::new())
                } else {
                    write(&buf, osp, osp_time)
                };
                let main = main.and_then(|mut out| {
                    self.interrupted()?;
                    let elapsed = sort(&mut buf, osp.0, spo.0, false);
                    out.extend(write(&buf, spo, elapsed)?);
                    Ok(out)
                });
                let predicate = predicate.join();
                let object = object.map(|handle| handle.join());
                let mut out = main?;
                if let Some(result) = object {
                    out.extend(result.map_err(|_| panicked())??);
                }
                out.extend(predicate.map_err(|_| panicked())??);
                Ok(out)
            })?
        } else {
            let mut out = write(&buf, osp, osp_time)?;
            let mut cur = osp.0;
            for order in remaining.iter().chain([spo]) {
                self.interrupted()?;
                let elapsed = sort(&mut buf, cur, order.0, false);
                out.extend(write(&buf, order, elapsed)?);
                cur = order.0;
            }
            out
        };
        *resident = Some(correlations::SortedSpo::retain(
            buf,
            self.full.as_ref().map(|f| f.shift),
            &self.metadata,
            &|| self.interrupted(),
        )?);
        Ok(out)
    }

    /// Every sort order of `plan` feeds the input rows to its permutations once.
    fn begin_index(&self, plan: &Plan) {
        if let Some(load) = &self.load {
            load.begin_index(self.input_quads().saturating_mul(plan.orders.len() as u64));
        }
    }

    /// Sort the keys of `rx` within each leading column into permutation `perm`, which
    /// `put` receives in order, with `overlap` from another thread while more keys arrive.
    fn regroup(
        &self,
        first: Perm,
        perm: Perm,
        overlap: bool,
        rx: Receiver<KeyBatch>,
        put: impl FnMut(Key) -> Result<()> + Send,
    ) -> Result<()> {
        let bytes = self.memory.share(if perm == Perm::Pos { 384 } else { 192 });
        let named = self.named_graphs.load(Ordering::Relaxed);
        let row_bytes = if named {
            3 * size_of::<u64>()
        } else {
            2 * size_of::<u64>()
        };
        #[cfg(test)]
        let plan_rows = if self.opts.sort_mem_quads.is_some() {
            (self.memory.sort_mem_quads / 4).min(bytes / size_of::<Key>())
        } else {
            (self.memory.sort_mem_quads / 4 * size_of::<Key>() / row_bytes).min(bytes / row_bytes)
        };
        #[cfg(not(test))]
        let plan_rows =
            (self.memory.sort_mem_quads / 4 * size_of::<Key>() / row_bytes).min(bytes / row_bytes);
        let rows = self.regroup_quads(plan_rows);
        if named {
            self.regroup_rows::<3>(rows, first, perm, overlap, rx, put)
        } else {
            self.regroup_rows::<2>(rows, first, perm, overlap, rx, put)
        }
    }

    fn regroup_rows<const N: usize>(
        &self,
        rows: usize,
        first: Perm,
        perm: Perm,
        overlap: bool,
        rx: Receiver<KeyBatch>,
        mut put: impl FnMut(Key) -> Result<()> + Send,
    ) -> Result<()> {
        let mut rg = runs::Regroup::<N>::new(
            self.workers.get()?,
            self.tmp.path(),
            perm.name(),
            rows,
            self.memory.fan_in,
            self.interrupt.clone(),
        );
        if overlap {
            rg.overlapped(|add| drain(first, perm, rx, add), put)?;
        } else {
            drain(first, perm, rx, &mut |k| rg.push(k, &mut put))?;
            rg.finish(&mut put)?;
        }
        self.tmp_bytes.add(iostat::Tmp::Spills, rg.spilled_bytes);
        Ok(())
    }

    /// The statistics of permutation `perm`, when it has any.
    fn perm_stats(
        &self,
        perm: Perm,
        rdf_type: Option<u64>,
    ) -> Option<StatsCollector<sparkles_budget::MemoryLease>> {
        has_stats(perm).then(|| {
            let mut c = StatsCollector::new(
                perm,
                rdf_type,
                self.collector_pool
                    .reserve(0)
                    .expect("zero-byte reservation"),
            );
            c.limit_charsets(self.memory);
            if perm == Perm::Spo && self.opts.patterns {
                c.patterns = Some(crate::patterns::PatternCollector::new(
                    self.tmp.path(),
                    self.opts.pattern_bytes.min(self.memory.share(1024)),
                ));
            }
            c
        })
    }

    /// Run `feed` into the files of `perm`, its statistics, or both.
    fn consume_perm(
        &self,
        perm: Perm,
        write: bool,
        mut stats: Option<StatsCollector<sparkles_budget::MemoryLease>>,
        feed: impl FnOnce(&mut (dyn FnMut(Key) -> Result<()> + Send)) -> Result<()>,
    ) -> Result<Part> {
        let start = debug_start();
        let interrupt = || self.interrupted();
        let mut writer = match (&self.full, write) {
            (_, false) => None,
            (Some(full), true) => Some(EitherWriter::Ranges(Output::new(full, perm, &interrupt))),
            (None, true) => Some(EitherWriter::Flat(PermWriter::create(&self.dir, perm)?)),
        };
        feed(&mut |k| {
            if let Some(c) = &mut stats {
                c.push(&k)?;
            }
            match &mut writer {
                Some(EitherWriter::Ranges(w)) => w.push(k),
                Some(EitherWriter::Flat(w)) => w.push(k),
                None => Ok(()),
            }
        })?;
        if let Some(c) = &mut stats {
            c.flush()?;
        }
        let written = match writer {
            Some(EitherWriter::Flat(w)) => Some((w.finish(&self.dir, perm)?, Vec::new())),
            Some(EitherWriter::Ranges(w)) => {
                let ranges = w.finish()?;
                Some((ranges.iter().map(|r| r.rows).sum(), ranges))
            }
            None => None,
        };
        if let Some(start) = start {
            tracing::debug!(target: "sparkles::builder", permutation = perm.name(),
                stats = stats.is_some(), rows = written.as_ref().map(|w| w.0),
                elapsed_us = start.elapsed().as_micros(), "bulk permutation writer");
        }
        Ok(Part {
            perm,
            stats,
            written,
        })
    }

    /// Stream the sorted keys that `feed` produces in `first` order into the permutation
    /// `first` and those `derived` from it. Repeated keys are dropped before every
    /// consumer, so statistics match the index.
    ///
    /// Each permutation is written by a thread of its own. A plan with memory for several
    /// orders also collects statistics and regroups in threads of their own, so that the
    /// slowest of these stages bounds the order and not their sum.
    fn build_perms(
        &self,
        first: Perm,
        derived: &[Perm],
        rdf_type: Option<u64>,
        feed: impl FnOnce(&mut dyn FnMut(Key) -> Result<()>) -> Result<()>,
    ) -> Result<Vec<Built>> {
        let split = self.memory.orders > 1;
        std::thread::scope(|s| {
            let mut senders = Vec::new();
            let mut handles = Vec::new();
            for &perm in std::iter::once(&first).chain(derived) {
                let regroup = perm != first && perm.order()[0] == first.order()[0];
                let mut stats = self.perm_stats(perm, rdf_type);
                if !split {
                    let (tx, rx) = sync_channel::<KeyBatch>(KEY_QUEUE);
                    senders.push(tx);
                    handles.push(s.spawn(move || {
                        self.consume_perm(perm, true, stats, |put| {
                            if regroup {
                                self.regroup(first, perm, false, rx, put)
                            } else {
                                drain(first, perm, rx, put)
                            }
                        })
                        .map(Some)
                    }));
                    continue;
                }
                // The order of the keys that this permutation's consumers receive.
                let from = if regroup { perm } else { first };
                let mut sinks = Vec::new();
                for write in [true, false] {
                    let stats = if write { None } else { stats.take() };
                    if !write && stats.is_none() {
                        continue;
                    }
                    let (tx, rx) = sync_channel::<KeyBatch>(KEY_QUEUE);
                    sinks.push(tx);
                    handles.push(s.spawn(move || {
                        self.consume_perm(perm, write, stats, |put| drain(from, perm, rx, put))
                            .map(Some)
                    }));
                }
                if regroup {
                    let (tx, rx) = sync_channel::<KeyBatch>(KEY_QUEUE);
                    senders.push(tx);
                    handles.push(s.spawn(move || {
                        let mut out = Fanout::new(sinks);
                        // Predicates have groups of many rows, which would hold up the
                        // merge of the runs while they are written.
                        let overlap = perm == Perm::Pos;
                        self.regroup(first, perm, overlap, rx, |k| out.push(k))?;
                        out.flush()?;
                        Ok(None)
                    }));
                } else {
                    senders.append(&mut sinks);
                }
            }
            let mut out = Fanout::new(senders);
            let mut last: Option<Key> = None;
            let mut sent = 0u64;
            let mut send = |out: &mut Fanout| -> Result<()> {
                self.interrupted()?;
                if let Some(load) = &self.load {
                    sent += out.batch.len() as u64;
                    load.indexed(out.batch.len() as u64);
                }
                out.flush()
            };
            let mut since_check = 0;
            let fed = feed(&mut |k| {
                // Count inputs, including duplicates that never fill a batch.
                since_check += 1;
                if since_check == INTERRUPT_EVERY {
                    self.interrupted()?;
                    since_check = 0;
                }
                if last == Some(k) {
                    return Ok(());
                }
                last = Some(k);
                out.batch.push(k);
                if out.batch.len() == KEY_BATCH {
                    send(&mut out)?;
                }
                Ok(())
            })
            .and_then(|()| {
                if out.batch.is_empty() {
                    Ok(())
                } else {
                    send(&mut out)
                }
            });
            drop(out);
            let mut parts = Vec::new();
            let mut err = None;
            for h in handles {
                match h.join().unwrap_or_else(|_| Err(panicked())) {
                    Ok(part) => parts.extend(part),
                    // A stage whose consumer stopped reports only that it was cut off.
                    Err(e) if matches!(err, None | Some(Error::Cancelled)) => err = Some(e),
                    Err(_) => {}
                }
            }
            if let Some(load) = &self.load {
                // Duplicates were dropped from the input rows before they were sent.
                load.indexed(self.input_quads().saturating_sub(sent));
            }
            match (err, fed) {
                (Some(e), _) | (None, Err(e)) => Err(e),
                (None, Ok(())) => Ok(Part::join(parts)),
            }
        })
    }
}

/// Keys per batch between the threads that build one sort order.
const KEY_BATCH: usize = 1 << 16;
/// Batches waiting in front of each of these threads.
const KEY_QUEUE: usize = 2;

type KeyBatch = Arc<Vec<Key>>;

/// Batches keys and sends every batch to each of several threads.
struct Fanout {
    batch: Vec<Key>,
    senders: Vec<SyncSender<KeyBatch>>,
}

impl Fanout {
    fn new(senders: Vec<SyncSender<KeyBatch>>) -> Self {
        Fanout {
            batch: Vec::with_capacity(KEY_BATCH),
            senders,
        }
    }

    #[inline]
    fn push(&mut self, k: Key) -> Result<()> {
        self.batch.push(k);
        if self.batch.len() == KEY_BATCH {
            self.flush()?;
        }
        Ok(())
    }

    /// Send the pending keys. [`Error::Cancelled`] means that a receiver has stopped, and
    /// the thread that held it returns the reason.
    fn flush(&mut self) -> Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let full = std::mem::replace(&mut self.batch, Vec::with_capacity(KEY_BATCH));
        let full = Arc::new(full);
        for tx in &self.senders {
            tx.send(full.clone()).map_err(|_| Error::Cancelled)?;
        }
        Ok(())
    }
}

/// Pass the keys of `rx`, which are in the order of `from`, to `put` as keys of `perm`.
fn drain(
    from: Perm,
    perm: Perm,
    rx: Receiver<KeyBatch>,
    put: &mut dyn FnMut(Key) -> Result<()>,
) -> Result<()> {
    for batch in rx {
        for k in batch.iter() {
            put(if from == perm {
                *k
            } else {
                reorder(from, perm, k)
            })?;
        }
    }
    Ok(())
}

/// What one thread of [`Builder::build_perms`] produced for a permutation.
struct Part {
    perm: Perm,
    stats: Option<StatsCollector<sparkles_budget::MemoryLease>>,
    /// The row count and any completed `partitioned` ranges.
    written: Option<(u64, Vec<crate::format6::Range>)>,
}

impl Part {
    /// Put the parts of each permutation together, in the order of the permutations.
    fn join(parts: Vec<Part>) -> Vec<Built> {
        let mut built: Vec<Built> = Vec::new();
        for part in parts {
            if built.last().is_none_or(|b| b.0 != part.perm) {
                built.push((part.perm, None, 0, Vec::new()));
            }
            let b = built.last_mut().unwrap();
            if part.stats.is_some() {
                b.1 = part.stats;
            }
            if let Some((rows, ranges)) = part.written {
                b.2 = rows;
                b.3 = ranges;
            }
        }
        built
    }
}

enum EitherWriter<'a> {
    Flat(PermWriter),
    Ranges(Output<'a>),
}

/// Statistics, row count and any completed `partitioned` ranges.
type Built = (
    Perm,
    Option<StatsCollector<sparkles_budget::MemoryLease>>,
    u64,
    Vec<crate::format6::Range>,
);

/// Adjacent batches often end at the same document boundary, leaving
/// groups of full batches alongside groups of tiny tails. Assign larger
/// batches first to the lightest remapper. Each still owns one decoder
/// and one rank map at a time, and its output slices stay in input order.
fn remap_groups<T>(mut batches: Vec<(u64, T)>, workers: usize) -> Vec<(u64, Vec<T>)> {
    let mut groups: Vec<_> = (0..workers.min(batches.len()))
        .map(|_| (0u64, Vec::new()))
        .collect();
    batches.sort_unstable_by_key(|(rows, _)| Reverse(*rows));
    for (rows, batch) in batches {
        let (load, group) = groups.iter_mut().min_by_key(|(n, _)| *n).unwrap();
        *load += rows;
        group.push(batch);
    }
    groups
}

fn debug_start() -> Option<Instant> {
    tracing::enabled!(target: "sparkles::builder", tracing::Level::DEBUG).then(Instant::now)
}

fn panicked() -> Error {
    Error::Corrupt("a thread of the index build panicked".into())
}

/// Key `k` of permutation `from` as a key of `to`.
#[inline]
fn reorder(from: Perm, to: Perm, k: &Key) -> Key {
    to.to_key(&from.to_quad(k))
}

/// Whether the statistics read anything from permutation `perm`.
pub(crate) fn has_stats(perm: Perm) -> bool {
    matches!(
        perm,
        Perm::Spo | Perm::Osp | Perm::Pso | Perm::Pos | Perm::Gspo
    )
}

/// The orders the build sorts, each with the permutations produced from its stream.
struct Plan {
    orders: Vec<(Perm, Vec<Perm>)>,
}

impl Plan {
    fn new(named_graphs: bool, virtual_gspo: bool) -> Plan {
        let mut orders = vec![
            (Perm::Spo, vec![Perm::Sop]),
            (Perm::Osp, vec![Perm::Ops]),
            (Perm::Pso, vec![Perm::Pos]),
        ];
        if named_graphs {
            orders.push((Perm::Gspo, Vec::new()));
        } else if !virtual_gspo {
            orders[0].1.push(Perm::Gspo);
        }
        Plan { orders }
    }

    fn names(&self) -> String {
        let names: Vec<&str> = self
            .orders
            .iter()
            .flat_map(|(f, d)| std::iter::once(f).chain(d))
            .map(|p| p.name())
            .collect();
        names.join(", ")
    }
}

/// The quads of a batch while it is parsed, in half the memory of `[u64; 4]`.
///
/// A value is a `u32`. A batch-local id below [`QuadBuf::WIDE`] is stored as itself and
/// the default graph as [`QuadBuf::DEFAULT_GRAPH`]. Any other value (an inline literal, a
/// blank node, a large local id) goes to `wide`, and the slot holds its index there with
/// the [`QuadBuf::WIDE`] bit set. Most values of a batch are local ids, so a batch takes
/// about 16 bytes per quad instead of 32. The parser threads hold one batch each, and
/// this is most of the memory of the parse.
#[derive(Default)]
struct QuadBuf {
    slots: Vec<[u32; 4]>,
    wide: Vec<u64>,
}

impl QuadBuf {
    const WIDE: u32 = 1 << 31;
    const DEFAULT_GRAPH: u32 = u32::MAX;

    /// Empty the buffer for the next batch, keeping its memory.
    fn clear(&mut self) {
        self.slots.clear();
        self.wide.clear();
    }

    fn len(&self) -> usize {
        self.slots.len()
    }

    fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    // The high bit selects the wide table, and its last index is the
    // default graph sentinel. Check the entire row before changing either arena.
    fn check_width(keys: usize, wide: usize) -> Result<()> {
        if keys > Self::WIDE as usize || wide >= Self::WIDE as usize {
            return Err(Error::invalid("bulk packed slot overflow"));
        }
        Ok(())
    }

    #[inline]
    fn push(&mut self, q: [u64; 4]) {
        let slot = |v: u64, wide: &mut Vec<u64>| -> u32 {
            let id = Id(v);
            if id.tag() == Tag::Local && id.payload() < Self::WIDE as u64 {
                id.payload() as u32
            } else if v == Id::DEFAULT_GRAPH.0 {
                Self::DEFAULT_GRAPH
            } else {
                wide.push(v);
                // Encoder::prepare reserves four representable slots per row.
                Self::WIDE | (wide.len() - 1) as u32
            }
        };
        let w = &mut self.wide;
        self.slots
            .push([slot(q[0], w), slot(q[1], w), slot(q[2], w), slot(q[3], w)]);
    }

    /// The quads of rows `r`, with each local id replaced by `Id::local(rank[id])`.
    fn expand(&self, r: std::ops::Range<usize>, rank: &[u32], out: &mut Vec<Key>) {
        out.extend(self.slots[r].iter().map(|q| {
            q.map(|v| {
                if v == Self::DEFAULT_GRAPH {
                    Id::DEFAULT_GRAPH.0
                } else if v & Self::WIDE != 0 {
                    let w = self.wide[(v & !Self::WIDE) as usize];
                    // a large local id is ranked like the others
                    if Id(w).tag() == Tag::Local {
                        Id::local(rank[Id(w).payload() as usize] as u64).0
                    } else {
                        w
                    }
                } else {
                    Id::local(rank[v as usize] as u64).0
                }
            })
        }));
    }

    // Each subject and predicate must be a batch-local rank or a
    // stored blank node whose payload fits beside a single tag bit.
    fn triple_resources(&self) -> bool {
        let fits = |v: u32| {
            if v & Self::WIDE == 0 {
                return true;
            }
            if v == Self::DEFAULT_GRAPH {
                return false;
            }
            let id = Id(self.wide[(v & !Self::WIDE) as usize]);
            id.tag() == Tag::BNode && id.payload() < 1 << 31
        };
        self.slots.iter().all(|q| fits(q[0]) && fits(q[1]))
    }

    /// Whether a quad is in a graph other than the default graph.
    fn named_graphs(&self) -> bool {
        self.slots.iter().any(|q| q[3] != Self::DEFAULT_GRAPH)
    }
}

/// The distinct vocabulary keys of a batch and their batch-local ids, which number the
/// keys in the order they were first seen.
///
/// The keys are stored one after another in one buffer, and a hash table maps a key to
/// its id. An encoder keeps the buffers and the table from one batch to the next. A key
/// boxed on its own would cost an allocation, about 30 more bytes, and a free when the
/// batch is written. Because a parser's next block may run on another thread of the
/// pool, the allocator also keeps much of the memory a written batch frees.
#[derive(Default)]
struct KeySet {
    bytes: Vec<u8>,
    /// the start of each key in `bytes`, by id
    starts: Vec<usize>,
    table: hashbrown::HashTable<u32>,
}

impl KeySet {
    fn len(&self) -> usize {
        self.starts.len()
    }

    /// The total length of the keys.
    fn bytes(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    fn key(&self, id: u32) -> &[u8] {
        key_at(&self.bytes, &self.starts, id)
    }

    #[inline]
    fn hash(key: &[u8]) -> u64 {
        match key.split_first() {
            Some((&first, rest)) => Self::hash_prefixed(first, rest),
            None => 0,
        }
    }

    #[inline]
    fn hash_prefixed(first: u8, rest: &[u8]) -> u64 {
        use std::hash::Hasher;
        let mut h = rustc_hash::FxHasher::default();
        h.write_u8(first);
        h.write(rest);
        h.finish()
    }

    #[inline]
    fn eq_prefixed(&self, id: u32, prefix: u8, rest: &[u8]) -> bool {
        let k = self.key(id);
        k.len() == rest.len() + 1 && k[0] == prefix && &k[1..] == rest
    }

    /// The id of `[prefix, rest...]`, adding it directly to `bytes` if absent without
    /// copying into a scratch buffer.
    #[inline]
    fn id_prefixed_hashed(&mut self, hash: u64, prefix: u8, rest: &[u8]) -> u32 {
        let Self {
            bytes,
            starts,
            table,
        } = self;
        let entry = table.entry(
            hash,
            |&i| {
                let k = key_at(bytes, starts, i);
                k.len() == rest.len() + 1 && k[0] == prefix && &k[1..] == rest
            },
            |&i| Self::hash(key_at(bytes, starts, i)),
        );
        match entry {
            hashbrown::hash_table::Entry::Occupied(e) => *e.get(),
            hashbrown::hash_table::Entry::Vacant(e) => {
                let id = starts.len() as u32;
                let add = rest.len() + 1;
                starts.push(bytes.len());
                if bytes.len() + add > bytes.capacity() {
                    let cap = (bytes.len() + add).next_power_of_two();
                    bytes.reserve_exact(cap - bytes.len());
                }
                bytes.push(prefix);
                bytes.extend_from_slice(rest);
                e.insert(id);
                id
            }
        }
    }

    /// The id of `key`, whose hash is `hash`, if the set holds it.
    #[inline]
    fn find(&self, hash: u64, key: &[u8]) -> Option<u32> {
        self.table
            .find(hash, |&i| key_at(&self.bytes, &self.starts, i) == key)
            .copied()
    }

    /// Bytes to reserve and then release when inserting one new key
    /// and its parallel id. Count concurrent old and new capacities.
    fn growth<T>(&self, ids: &Vec<T>, len: usize) -> (usize, usize) {
        use sparkles_budget::sizes::{table_bytes_for, table_grown, vec_grown};
        let mut new = 0;
        let mut old = 0;
        let mut grow = |from: usize, to: usize, size: usize| {
            if from != to {
                new += to * size;
                old += from * size;
            }
        };
        let table = self.table.capacity();
        let n = self.len();
        grow(
            table_bytes_for::<u32>(table),
            table_bytes_for::<u32>(table_grown(table, n, 1)),
            1,
        );
        for (cap, used, add, size) in [
            (self.bytes.capacity(), self.bytes.len(), len, 1),
            (self.starts.capacity(), n, 1, size_of::<usize>()),
            (ids.capacity(), n, 1, size_of::<T>()),
        ] {
            grow(cap, vec_grown(cap, used, add, size), size);
        }
        (new, old)
    }

    /// Add `key`, whose hash is `hash` and which the set does not hold. Returns its id.
    fn insert(&mut self, hash: u64, key: &[u8]) -> u32 {
        let Self {
            bytes,
            starts,
            table,
        } = self;
        let id = starts.len() as u32;
        table.insert_unique(hash, id, |&i| Self::hash(key_at(bytes, starts, i)));
        starts.push(bytes.len());
        bytes.extend_from_slice(key);
        id
    }

    /// The id of `key`, which is added if it is new.
    #[inline]
    fn id(&mut self, key: &[u8]) -> u32 {
        let Self {
            bytes,
            starts,
            table,
        } = self;
        let entry = table.entry(
            Self::hash(key),
            |&i| key_at(bytes, starts, i) == key,
            |&i| Self::hash(key_at(bytes, starts, i)),
        );
        match entry {
            hashbrown::hash_table::Entry::Occupied(e) => *e.get(),
            hashbrown::hash_table::Entry::Vacant(e) => {
                let id = starts.len() as u32;
                starts.push(bytes.len());
                // Large first keys can leave a non-power-of-two capacity.
                // Round growth explicitly so it never doubles past the slot.
                if bytes.len() + key.len() > bytes.capacity() {
                    let cap = (bytes.len() + key.len()).next_power_of_two();
                    bytes.reserve_exact(cap - bytes.len());
                }
                bytes.extend_from_slice(key);
                e.insert(id);
                id
            }
        }
    }

    /// Empty the set for the next batch, keeping its memory.
    fn clear(&mut self) {
        self.bytes.clear();
        self.starts.clear();
        self.table.clear();
    }
}

#[inline]
fn key_at<'k>(bytes: &'k [u8], starts: &[usize], id: u32) -> &'k [u8] {
    let i = id as usize;
    let end = starts.get(i + 1).copied().unwrap_or(bytes.len());
    &bytes[starts[i]..end]
}

const IRI_CACHE: usize = 512;

#[derive(Clone, Copy)]
struct IriProbe {
    hash: u64,
    candidate: Option<u32>,
}

/// Per-chunk encoder: terms → ids, vocabulary terms → batch-local ids.
pub struct Encoder<'b> {
    b: &'b Builder,
    scope: Arc<LabelScope>,
    keys: KeySet,
    quads: QuadBuf,
    /// buffers of [`Builder::write_batch`]
    order: Vec<u32>,
    rank: Vec<u32>,
    keybuf: Vec<u8>,
    /// quads taken, for the [`InterruptFn`] calls
    taken: u64,
    /// the position of the document among the sources of a tracked load
    file: Option<usize>,
    /// the first quad of the batch that is of that document
    file_start: usize,
    /// the documents before it in the batch, with their numbers of quads
    files: Vec<(Option<usize>, u64)>,
    flush_on_drop: bool,
    /// batch-local ids of the last subject and predicate IRIs (u32::MAX when unset)
    last_s: u32,
    last_p: u32,
    /// L1-resident direct-mapped cache `(hash, local_id)` for hot IRIs in this batch
    iri_cache: Box<[(u64, u32); IRI_CACHE]>,
    /// the keys of the quads taken since the last flush, for the builder's tap
    tapped: Vec<QuadKey>,
    /// the keys of the batch-local ids seen since the last flush, shared by those quads
    tap_keys: FxHashMap<u64, Arc<[u8]>>,
}

/// What the documents read at the same time by [`Builder::add_lanes`] share.
struct SharedParsers<'b> {
    readers: usize,
    workers: sparkles_io::io::LineWorkers,
    /// The encoders that no chunk uses, at most one per worker, with unfinished batches.
    idle: Mutex<Vec<Encoder<'b>>>,
    /// The scope of an idle encoder. It has no labels, and it lets the scope of a finished
    /// document free its memory and its spill file.
    no_scope: Arc<LabelScope>,
}

/// The encoder of one sink. A sink takes it from the idle encoders of the shared parsers,
/// if there are any, and finishing the sink returns it there with its batch.
struct Lent<'a, 'b> {
    encoder: Encoder<'b>,
    shared: Option<&'a SharedParsers<'b>>,
}

impl QuadSink for Lent<'_, '_> {
    fn quad(&mut self, q: Quad) -> Result<()> {
        self.encoder.quad(q)
    }
    fn finish(mut self) -> Result<()> {
        match self.shared {
            Some(shared) => {
                self.encoder.scope = shared.no_scope.clone();
                shared.idle.lock().push(self.encoder);
                Ok(())
            }
            None => self.encoder.finish(),
        }
    }
    fn poll(&mut self) -> Result<()> {
        self.encoder.poll()
    }
}

/// Classify a borrowed RDF object before allocating a key or copying a term.
/// Blank labels need a document or patch scope, even inside triples and CDT.
pub(crate) enum ObjectClass<'a> {
    Blank(&'a str),
    Nested(&'a Term),
    Iri(&'a str),
    Inline(Id),
    Literal(&'a oxrdf::Literal),
}

pub(crate) fn object_class(t: &Term) -> ObjectClass<'_> {
    match t {
        Term::BlankNode(b) => ObjectClass::Blank(b.as_str()),
        Term::Triple(_) => ObjectClass::Nested(t),
        Term::NamedNode(n) => ObjectClass::Iri(n.as_str()),
        Term::Literal(l) if cdt::may_name_bnodes(l) => ObjectClass::Nested(t),
        Term::Literal(l) => match id::inline_id(t) {
            Some(id) => ObjectClass::Inline(id),
            None => ObjectClass::Literal(l),
        },
    }
}

/// Apply a storage policy in RDF slot order. Classification stays lazy so
/// subject allocation and errors precede object traversal and graph checks.
/// The bulk builder instead prepares all four slots before assigning local IDs.
pub(crate) fn encode_quad_slots(
    q: &Quad,
    mut encode: impl FnMut(usize, ObjectClass<'_>) -> Result<Id>,
) -> Result<[Id; 4]> {
    let subject = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => ObjectClass::Iri(n.as_str()),
        NamedOrBlankNode::BlankNode(b) => ObjectClass::Blank(b.as_str()),
    };
    let s = encode(0, subject)?;
    let p = encode(1, ObjectClass::Iri(q.predicate.as_str()))?;
    let o = encode(2, object_class(&q.object))?;
    let g = match &q.graph_name {
        GraphName::DefaultGraph => Id::DEFAULT_GRAPH,
        GraphName::NamedNode(n) => encode(3, ObjectClass::Iri(n.as_str()))?,
        GraphName::BlankNode(b) => encode(3, ObjectClass::Blank(b.as_str()))?,
    };
    Ok([s, p, o, g])
}

pub(crate) fn literal_key(l: &oxrdf::Literal) -> Vec<u8> {
    let mut key = Vec::new();
    id::write_literal_key(l, &mut key);
    key
}

/// Bulk and staged loads resolve CDT labels before triple components. Both
/// serializers take infallible callbacks, so never intern a key after a failed
/// resolution. The caller checks the rewritten size or nesting before encoding.
pub(crate) fn write_scoped_key(
    t: &Term,
    key: &mut Vec<u8>,
    mut resolve: impl FnMut(&str) -> Result<u64>,
    prepare: impl FnOnce(Option<&Term>, &mut Vec<u8>) -> Result<()>,
) -> Result<()> {
    let mut error = None;
    let mut lookup = |label: &str| {
        if error.is_some() {
            return 0;
        }
        resolve(label).unwrap_or_else(|e| {
            error = Some(e);
            0
        })
    };
    let relabeled = cdt::relabel_term(t, &mut |b| id::bnode_label(lookup(b)));
    prepare(relabeled.as_ref(), key)?;
    id::write_term_key_with(relabeled.as_ref().unwrap_or(t), key, &mut |b| {
        lookup(b.as_str())
    });
    error.map_or(Ok(()), Err)
}

impl Encoder<'_> {
    /// Take the next quads from another document, whose blank nodes are of `scope`. The
    /// batch goes on, since its quads hold no labels.
    fn start_document(&mut self, scope: Arc<LabelScope>, file: Option<usize>) {
        self.scope = scope;
        if self.file != file {
            self.end_file();
            self.file = file;
        }
    }

    /// Count the quads of the batch since `file_start` for the document `file`.
    fn end_file(&mut self) {
        let quads = (self.quads.len() - self.file_start) as u64;
        self.file_start = self.quads.len();
        if quads > 0 {
            match self.files.iter_mut().find(|(file, _)| *file == self.file) {
                Some((_, n)) => *n += quads,
                None => self.files.push((self.file, quads)),
            }
        }
    }

    fn local(&mut self, key: &[u8]) -> u64 {
        Id::local(self.keys.id(key) as u64).0
    }

    // Prepare the entire object before assigning any local ids. Composite
    // term serializers use infallible callbacks, so surface a failed lookup
    // before interning the result.
    fn object(&mut self, t: &Term, other_bytes: usize) -> Result<Option<u64>> {
        self.keybuf.clear();
        let (scope, next) = (&self.scope, &self.b.next_bnode);
        let limit = self.b.memory.key_bytes.min(32 << 20);
        let checked_len = |term: &Term| {
            let len = id::term_key_len(term.as_ref())
                .ok_or_else(|| memory::exceeded(limit, usize::MAX))?;
            let total = other_bytes.saturating_add(len);
            if total > limit {
                return Err(memory::exceeded(limit, total));
            }
            Ok(len)
        };
        match object_class(t) {
            ObjectClass::Blank(label) => return Ok(Some(Id::bnode(scope.get(label, next)?).0)),
            ObjectClass::Iri(iri) => {
                self.keybuf.reserve_exact(checked_len(t)?);
                self.keybuf.push(b'<');
                self.keybuf.extend_from_slice(iri.as_bytes());
            }
            ObjectClass::Inline(id) => return Ok(Some(id.0)),
            ObjectClass::Literal(l) => {
                self.keybuf.reserve_exact(checked_len(t)?);
                id::write_literal_key(l, &mut self.keybuf);
            }
            ObjectClass::Nested(t) => {
                let len = checked_len(t)?;
                write_scoped_key(
                    t,
                    &mut self.keybuf,
                    |label| scope.get(label, next),
                    |rewritten, key| {
                        key.reserve_exact(rewritten.map(checked_len).transpose()?.unwrap_or(len));
                        Ok(())
                    },
                )?;
            }
        }
        Ok(None)
    }

    #[inline]
    fn probe_iri(&self, iri: &str) -> IriProbe {
        #[cfg(test)]
        self.b.window_iri_probes.fetch_add(1, Ordering::Relaxed);
        let hash = KeySet::hash_prefixed(b'<', iri.as_bytes());
        let (cached, id) = self.iri_cache[hash as usize & (IRI_CACHE - 1)];
        let candidate = if cached == hash && id != u32::MAX {
            Some(id)
        } else {
            self.keys.table.iter_hash(hash).next().copied()
        };
        IriProbe { hash, candidate }
    }

    #[inline]
    fn iri_local(&mut self, iri: &str) -> u32 {
        let hash = KeySet::hash_prefixed(b'<', iri.as_bytes());
        self.intern_iri(
            iri,
            IriProbe {
                hash,
                candidate: None,
            },
        )
    }

    #[inline]
    fn intern_iri(&mut self, iri: &str, IriProbe { hash, candidate }: IriProbe) -> u32 {
        let rest = iri.as_bytes();
        let idx = (hash as usize) & (IRI_CACHE - 1);
        let (cached_hash, cached_id) = self.iri_cache[idx];
        if cached_id != u32::MAX
            && cached_hash == hash
            && self.keys.eq_prefixed(cached_id, b'<', rest)
        {
            return cached_id;
        }
        // A probe can collide, or an earlier row (or prepare) can flush
        // and reuse its local id. Only exact matches in this batch count.
        let id = if let Some(id) = candidate
            && (id as usize) < self.keys.len()
            && self.keys.eq_prefixed(id, b'<', rest)
        {
            id
        } else {
            self.keys.id_prefixed_hashed(hash, b'<', rest)
        };
        self.iri_cache[idx] = (hash, id);
        id
    }

    #[inline]
    fn iri(&mut self, iri: &str) -> u64 {
        Id::local(self.iri_local(iri) as u64).0
    }

    /// Snapshot reconstruction shares the encoder's per-row allowance.
    /// Check it before growing any input buffer as well as before interning.
    pub(crate) fn check_row_bytes(&self, bytes: usize) -> Result<()> {
        let limit = self.b.memory.key_bytes.min(32 << 20);
        if bytes > limit {
            return Err(memory::exceeded(limit, bytes));
        }
        Ok(())
    }

    // Four slots are an upper bound on both new keys and wide values.
    // Flush before resolving the first local id, never half-way through a row.
    fn prepare(&mut self, bytes: usize) -> Result<()> {
        let plan = self.b.memory;
        self.check_row_bytes(bytes)?;
        if self.keys.bytes() + bytes > plan.key_bytes {
            self.flush_for("key bytes")?;
        } else if self.keys.len() + 4 > plan.entries {
            self.flush_for("key count")?;
        } else if self.quads.wide.len() + 4 > plan.entries {
            self.flush_for("wide values")?;
        }
        QuadBuf::check_width(
            self.keys.len().saturating_add(4),
            self.quads.wide.len().saturating_add(4),
        )
    }

    /// [`Self::iri`] for the subject (`slot` 0) or predicate (1), checking the last local id
    /// directly without hashing or copying when consecutive triples repeat it.
    #[inline]
    fn iri_cached(&mut self, iri: &str, slot: usize) -> u64 {
        let last = if slot == 0 { self.last_s } else { self.last_p };
        if last != u32::MAX && self.keys.eq_prefixed(last, b'<', iri.as_bytes()) {
            return Id::local(last as u64).0;
        }
        let id = self.iri_local(iri);
        if slot == 0 {
            self.last_s = id;
        } else {
            self.last_p = id;
        }
        Id::local(id as u64).0
    }

    #[inline]
    fn resolve_bnode(&self, label: &str, stored: Option<crate::io::StoredNodes>) -> Result<u64> {
        if let Some(resolve) = stored
            && let Some(id) = resolve(&oxrdf::BlankNode::new_unchecked(label))
        {
            let synthetic = format!("\0stored:{}", id.0);
            return Ok(Id::bnode(self.scope.get(&synthetic, &self.b.next_bnode)?).0);
        }
        Ok(Id::bnode(self.scope.get(label, &self.b.next_bnode)?).0)
    }

    pub fn push_quad(&mut self, q: &Quad) -> Result<()> {
        self.encode_quad(q)
            .inspect_err(|e| self.b.record_failure(e))
    }

    /// Refuse a quad of the built-in or managed graph `g`.
    fn check_graph(&self, g: &str) -> Result<()> {
        if crate::managed::builtin(g) {
            return Err(crate::managed::protected(g));
        }
        match self.b.fence.as_ref().and_then(|f| f.get(g)) {
            Some(owner) => Err(crate::managed::protected_by(*owner, g)),
            None => Ok(()),
        }
    }

    fn encode_record(
        &mut self,
        row: lines::Record<'_>,
        graph: lines::Graph<'_>,
        stored: Option<crate::io::StoredNodes>,
        probe: Option<IriProbe>,
    ) -> Result<()> {
        if let lines::Graph::Iri(g) = graph {
            self.check_graph(g)?;
        }
        let s_bytes = match row.subject {
            lines::Subject::Iri(iri) => iri.len() + 1,
            lines::Subject::Blank(_) => 0,
        };
        let g_bytes = match graph {
            lines::Graph::Iri(g) => g.len() + 1,
            lines::Graph::Default | lines::Graph::Blank(_) => 0,
        };
        let bytes = s_bytes + row.predicate.len() + 1 + g_bytes;
        let (size, inline) = match &row.object {
            lines::Object::Iri(iri) => (iri.len() + 1, None),
            lines::Object::Blank(_) => (0, None),
            lines::Object::Literal(l) => match id::inline_literal(l.value(), l.datatype().as_str())
            {
                Some(id) => (0, Some(id)),
                None => (id::literal_key_len(*l), None),
            },
        };
        self.prepare(bytes + size)?;
        let s = match row.subject {
            lines::Subject::Iri(iri) => self.iri_cached(iri, 0),
            lines::Subject::Blank(label) => self.resolve_bnode(label, stored)?,
        };
        let p = self.iri_cached(row.predicate, 1);
        let o = match (row.object, inline) {
            (_, Some(id)) => id.0,
            (lines::Object::Iri(iri), _) => match probe {
                Some(probe) => Id::local(self.intern_iri(iri, probe) as u64).0,
                None => self.iri(iri),
            },
            (lines::Object::Blank(label), _) => self.resolve_bnode(label, stored)?,
            (lines::Object::Literal(l), _) => {
                self.keybuf.clear();
                self.keybuf.reserve_exact(size);
                id::write_literal_ref_key(l, &mut self.keybuf);
                let id = Id::local(self.keys.id(&self.keybuf) as u64).0;
                if self.keybuf.capacity() > 1 << 20 {
                    self.keybuf = Vec::new();
                }
                id
            }
        };
        let g = match graph {
            lines::Graph::Default => Id::DEFAULT_GRAPH.0,
            lines::Graph::Iri(g) => self.iri(g),
            lines::Graph::Blank(label) => Id::bnode(self.scope.get(label, &self.b.next_bnode)?).0,
        };
        self.quads.push([s, p, o, g]);
        if self.b.tap.is_some() {
            self.tap_quad([g, s, p, o]);
        }
        self.maybe_flush()
    }

    fn encode_quad(&mut self, q: &Quad) -> Result<()> {
        let mut bytes = q.predicate.as_str().len() + 1;
        enum Resource<'a> {
            Iri(&'a str),
            Encoded(u64),
        }
        let subject = match &q.subject {
            NamedOrBlankNode::NamedNode(n) => {
                bytes += n.as_str().len() + 1;
                Resource::Iri(n.as_str())
            }
            NamedOrBlankNode::BlankNode(b) => {
                Resource::Encoded(Id::bnode(self.scope.get(b.as_str(), &self.b.next_bnode)?).0)
            }
            #[allow(unreachable_patterns)]
            _ => {
                return Err(Error::unsupported(
                    "RDF 1.2 triple terms in subject position",
                ));
            }
        };
        // Count the graph now, preserving subject/object/graph blank node order.
        if let GraphName::NamedNode(n) = &q.graph_name {
            bytes += n.as_str().len() + 1;
        }
        let object = self.object(&q.object, bytes)?;
        let graph = match &q.graph_name {
            GraphName::DefaultGraph => Resource::Encoded(Id::DEFAULT_GRAPH.0),
            GraphName::NamedNode(n) => {
                self.check_graph(n.as_str())?;
                Resource::Iri(n.as_str())
            }
            GraphName::BlankNode(b) => {
                Resource::Encoded(Id::bnode(self.scope.get(b.as_str(), &self.b.next_bnode)?).0)
            }
        };
        self.prepare(bytes + self.keybuf.len())?;
        let s = match subject {
            Resource::Iri(iri) => self.iri_cached(iri, 0),
            Resource::Encoded(id) => id,
        };
        let p = self.iri_cached(q.predicate.as_str(), 1);
        let o = object.unwrap_or_else(|| Id::local(self.keys.id(&self.keybuf) as u64).0);
        let g = match graph {
            Resource::Iri(iri) => self.iri(iri),
            Resource::Encoded(id) => id,
        };
        if self.keybuf.capacity() > 1 << 20 {
            self.keybuf = Vec::new();
        }
        self.quads.push([s, p, o, g]);
        if self.b.tap.is_some() {
            self.tap_quad([g, s, p, o]);
        }
        self.maybe_flush()
    }

    /// Charge each distinct key before copying its bytes into the tap.
    fn tap_key(&mut self, tap: &ChangeTap, id: u64) -> Option<Arc<[u8]>> {
        if let Some(k) = self.tap_keys.get(&id) {
            return Some(k.clone());
        }
        let i = Id(id);
        let mut scratch = Vec::new();
        let key = match i.tag() {
            Tag::Local => self.keys.key(i.payload() as u32),
            Tag::BNode => {
                scratch.push(b'_');
                scratch.extend_from_slice(&i.payload().to_be_bytes());
                &scratch
            }
            _ if i == Id::DEFAULT_GRAPH => &[][..],
            _ => {
                if let Some(l) = id::inline_to_literal(i) {
                    id::write_literal_key(&l, &mut scratch);
                }
                &scratch
            }
        };
        // Include the Arc header, alignment and spare hash table buckets.
        if !tap.charge(key.len() + 128) {
            return None;
        }
        let key: Arc<[u8]> = key.into();
        self.tap_keys.insert(id, key.clone());
        Some(key)
    }

    /// Note the quad `[g, s, p, o]` just pushed for the builder's tap.
    fn tap_quad(&mut self, q: [u64; 4]) {
        let Some(t) = &self.b.tap else { return };
        if t.overflow.load(Ordering::Relaxed) {
            if !self.tapped.is_empty() {
                self.tapped = Vec::new();
                self.tap_keys = FxHashMap::default();
            }
            return;
        }
        // Allow for spare capacity and the merged output. Charge the run
        // descriptor, heap slot and minimum allocation once per batch.
        if t.count
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < t.cap).then(|| n + 1)
            })
            .is_ok()
            && (!self.tapped.is_empty() || t.charge(256))
            && t.charge(4 * size_of::<QuadKey>())
            && let Some(k) = self.tap_keys_for_quad(t, q)
        {
            self.tapped.push(k);
            if self.tapped.len() == CAPTURE_BATCH {
                self.flush_capture();
            }
            return;
        }
        t.overflow.store(true, Ordering::Relaxed);
        *t.runs.lock() = Vec::new();
        self.tapped = Vec::new();
        self.tap_keys = FxHashMap::default();
    }

    fn tap_keys_for_quad(&mut self, t: &ChangeTap, q: [u64; 4]) -> Option<QuadKey> {
        Some([
            self.tap_key(t, q[0])?,
            self.tap_key(t, q[1])?,
            self.tap_key(t, q[2])?,
            self.tap_key(t, q[3])?,
        ])
    }

    /// Push a pre-encoded quad (compaction path): ids are kept, keys go to the vocabulary.
    pub fn push_slots(&mut self, slots: [Slot<'_>; 4]) -> Result<()> {
        self.encode_slots(slots)
            .inspect_err(|e| self.b.record_failure(e))
    }

    fn encode_slots(&mut self, slots: [Slot<'_>; 4]) -> Result<()> {
        let mut bytes = 0usize;
        for slot in &slots {
            match slot {
                Slot::Key(k) => {
                    bytes = bytes
                        .checked_add(k.len())
                        .ok_or_else(|| Error::invalid("bulk slot byte count overflow"))?
                }
                Slot::Id(id) if id.tag() == Tag::Local => {
                    return Err(Error::invalid("batch-local id supplied without a key"));
                }
                Slot::Id(id)
                    if id.tag() == Tag::Undef
                        || (id.tag() == Tag::BNode && id.payload() >= Id::LOCAL_BNODE_BIT) =>
                {
                    return Err(Error::invalid("invalid stored bulk id"));
                }
                Slot::Id(_) => {}
            }
        }
        self.prepare(bytes)?;
        let mut q = [0u64; 4];
        for (i, s) in slots.into_iter().enumerate() {
            q[i] = match s {
                Slot::Id(id) => id.0,
                Slot::Key(k) => self.local(k),
            };
        }
        self.quads.push(q);
        self.maybe_flush()
    }

    fn maybe_flush(&mut self) -> Result<()> {
        self.taken = self
            .taken
            .checked_add(1)
            .ok_or_else(|| Error::invalid("encoder row count overflow"))?;
        if self.taken.is_multiple_of(INTERRUPT_EVERY) {
            self.b.interrupted()?;
        }
        if self.quads.len() >= self.b.memory.batch_quads {
            self.flush_for("quad count")?;
        } else if self.keys.bytes() >= self.b.memory.batch_key_bytes {
            self.flush_for("key bytes")?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.flush_for("explicit")
    }

    fn flush_for(&mut self, trigger: &'static str) -> Result<()> {
        self.flush_batch(trigger)
            .inspect_err(|e| self.b.record_failure(e))
    }

    fn flush_capture(&mut self) {
        if !self.tapped.is_empty()
            && let Some(t) = &self.b.tap
        {
            let mut batch = std::mem::take(&mut self.tapped);
            batch.sort_unstable();
            let mut runs = t.runs.lock();
            if !t.overflow.load(Ordering::Relaxed) {
                runs.push(batch);
            }
        }
    }

    fn flush_batch(&mut self, trigger: &'static str) -> Result<()> {
        self.flush_capture();
        self.tap_keys.clear();
        self.end_file();
        let written = self.b.workers.get().and_then(|pool| {
            pool.install(|| {
                self.b.write_batch(
                    &self.keys,
                    &self.quads,
                    &mut self.order,
                    &mut self.rank,
                    &self.files,
                    trigger,
                )
            })
        });
        // the next batch reuses the memory of this one, and its local ids start over
        self.keys.clear();
        self.quads.clear();
        self.file_start = 0;
        self.files.clear();
        self.last_s = u32::MAX;
        self.last_p = u32::MAX;
        self.iri_cache.fill((0, u32::MAX));
        written
    }
}

impl QuadSink for Encoder<'_> {
    fn quad(&mut self, q: Quad) -> Result<()> {
        self.push_quad(&q)
    }
    fn finish(mut self) -> Result<()> {
        self.flush_for("finish")
    }
    fn poll(&mut self) -> Result<()> {
        self.b.interrupted()
    }
}

impl Drop for Encoder<'_> {
    fn drop(&mut self) {
        if self.flush_on_drop
            && !self.quads.is_empty()
            && let Err(error) = self.flush_batch("drop")
        {
            self.b.flush_error.lock().get_or_insert(error);
        }
    }
}

pub fn now_rfc3339() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs() as i64;
    // civil-from-days (Howard Hinnant)
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dd = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{dd:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{BlockCache, PermIndex};
    use crate::io::{RdfFormat, Source};

    #[test]
    fn document_tails_are_balanced_across_bounded_remappers() {
        let parts = vec![
            (10, 'a'),
            (11, 'b'),
            (12, 'c'),
            (1, 'd'),
            (2, 'e'),
            (3, 'f'),
        ];
        let groups = remap_groups(parts, 3);
        assert_eq!(groups.len(), 3);
        assert!(groups.iter().all(|(n, _)| *n == 13));
        let mut ids = groups.into_iter().flat_map(|(_, g)| g).collect::<Vec<_>>();
        ids.sort_unstable();
        assert_eq!(ids, ['a', 'b', 'c', 'd', 'e', 'f']);
        assert!(remap_groups::<()>(vec![], 3).is_empty());
        assert_eq!(remap_groups(vec![(1, ())], 3).len(), 1);
    }

    #[test]
    fn metadata_is_admitted_at_its_exact_encoded_length() {
        let meta = IndexMeta {
            // control characters and quotes take more bytes in JSON than in memory
            prefixes: (0..1000)
                .map(|i| (format!("p{i}"), "\u{1}\"\\é".repeat(20)))
                .collect(),
            ..Default::default()
        };
        let mut asked = 0;
        let bytes = meta
            .encoded_admitted(|n| {
                asked = n;
                Ok(())
            })
            .unwrap();
        assert_eq!(asked, bytes.len() as u64);
        assert_eq!(bytes, serde_json::to_vec_pretty(&meta).unwrap());
        assert_eq!(bytes, meta.encoded().unwrap());
        let dir = tempfile::tempdir().unwrap();
        meta.sync_streamed(dir.path()).unwrap();
        assert_eq!(bytes, std::fs::read(dir.path().join("meta.json")).unwrap());
        let refused = meta.encoded_admitted(|_| Err(Error::invalid("refused")));
        assert!(refused.is_err());
    }

    // The only global worker is occupied by finish. Waiting for work
    // submitted back to that worker would otherwise hang the test binary.
    fn finish_from_global(spill: bool) {
        const ROOT: &str = "SPARKLES_REGROUP_TEST_ROOT";
        let Some(root) = std::env::var_os(ROOT) else {
            let dir = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(ROOT, dir.path())
                .env("RAYON_NUM_THREADS", "1")
                .status()
                .unwrap();
            assert!(status.success(), "regroup child failed: {status}");
            return;
        };
        assert_eq!(rayon::current_num_threads(), 1);
        let rows = 131_071u64;
        let mut opts = BuildOptions::new().with_memory_budget(512 << 20);
        opts.first_bnode = rows;
        // The POS regroup allowance is one quarter of the sort limit.
        opts.sort_mem_quads = Some(4 * if spill { 65_536 } else { 131_072 });
        let builder = Builder::new(Path::new(&root), opts).unwrap();
        assert_eq!(builder.memory.workers, 1);
        assert_eq!(builder.memory.sort_mem_quads / 4 < rows as usize, spill);
        let mut encoder = builder.encoder(builder.new_scope());
        for i in 0..rows {
            encoder
                .push_slots([
                    Slot::Id(Id::bnode(i)),
                    Slot::Key(b"<urn:p"),
                    Slot::Id(Id::from_i64(((i * 48271) % rows) as i64).unwrap()),
                    Slot::Id(Id::DEFAULT_GRAPH),
                ])
                .unwrap();
        }
        encoder.finish().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        rayon::spawn(move || {
            let _ = send.send(builder.finish());
        });
        let meta = recv
            .recv_timeout(std::time::Duration::from_secs(15))
            .expect("regrouping blocked the sole global worker")
            .unwrap();
        assert_eq!(meta.quads, rows);
        assert_eq!(
            PermIndex::open(Path::new(&root), Perm::Pos).unwrap().rows,
            rows
        );
    }

    #[test]
    fn regroup_in_memory_from_single_global_worker() {
        finish_from_global(false);
    }

    #[test]
    fn regroup_spill_from_single_global_worker() {
        finish_from_global(true);
    }

    // Two global Rayon workers saturate a 2-thread global pool while each loads
    // separate >2 MiB compressed files via `parallel_compressed_run` and builds a
    // 32,768-row medium POS regroup group (`16_384..65_536` rows with multiple
    // nontrivial 8-bit buckets). Neither phase may submit work back to the global pool.
    #[test]
    fn parallel_compressed_and_medium_regroup_do_not_deadlock_saturated_global_pool() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;
        const ROOT: &str = "SPARKLES_SATURATED_GLOBAL_TEST_ROOT";
        let Some(root) = std::env::var_os(ROOT) else {
            let dir = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(ROOT, dir.path())
                .env("RAYON_NUM_THREADS", "2")
                .status()
                .unwrap();
            assert!(
                status.success(),
                "saturated global pool child failed: {status}"
            );
            return;
        };
        assert_eq!(rayon::current_num_threads(), 2);
        let root = PathBuf::from(root);

        // Prepare two independent sets of two compressed files each. Each file
        // decompresses past 2 MiB (`STREAM_CHUNK_BYTES`) and contributes 16,384
        // triples on a shared predicate (`32,768` total rows in one POS regroup
        // group across >16 distinct high-byte buckets).
        let make_set = |set_id: usize| -> Vec<Source> {
            let set_dir = root.join(format!("set-{set_id}"));
            std::fs::create_dir_all(&set_dir).unwrap();
            (0..2usize)
                .map(|part| {
                    let path = set_dir.join(format!("part-{part}.nt.gz"));
                    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
                    for j in 0..16_384u64 {
                        let id = (part as u64) * 16_384 + j;
                        let obj = (id * 2654435761) & 0x0FFF_FFFF;
                        writeln!(
                            gz,
                            "<http://example.org/dataset/{set_id}/subject/{id:08}> <http://example.org/p> \"{:064}\"^^<http://example.org/t/{}> .",
                            obj,
                            obj & 0xFF
                        )
                        .unwrap();
                    }
                    let compressed = gz.finish().unwrap();
                    std::fs::write(&path, compressed).unwrap();
                    let mut src = Source::from_path(&path, None).unwrap();
                    src.lenient = set_id == 0;
                    src
                })
                .collect()
        };
        let sets = [make_set(0), make_set(1)];
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let (tx, rx) = std::sync::mpsc::channel();
        for (set_id, sources) in sets.into_iter().enumerate() {
            let barrier = barrier.clone();
            let tx = tx.clone();
            let out_dir = root.join(format!("out-{set_id}"));
            std::fs::create_dir_all(&out_dir).unwrap();
            rayon::spawn(move || {
                // Ensure both global Rayon threads are simultaneously occupied.
                barrier.wait();
                let res = (|| -> Result<u64> {
                    let opts = BuildOptions::new()
                        .with_threads(2)
                        .with_memory_budget(2048 << 20);
                    let builder = Builder::new(&out_dir, opts)?;
                    assert_eq!(
                        lines::document_window(&sources, builder.memory),
                        2,
                        "expected multi-file document_window to activate"
                    );
                    builder
                        .add_sources_classified(&sources)
                        .map_err(|(_, e)| e.into_inner())?;
                    let meta = builder.finish()?;
                    assert_eq!(PermIndex::open(&out_dir, Perm::Pos)?.rows, 32_768);
                    Ok(meta.quads)
                })();
                let _ = tx.send((set_id, res));
            });
        }
        drop(tx);
        for _ in 0..2 {
            let (set_id, res) = rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("saturated 2-worker global Rayon pool deadlocked");
            assert_eq!(res.unwrap(), 32_768, "set {set_id} row count mismatch");
        }
    }

    #[test]
    fn concurrent_bulk_grants_cover_unknown_gzip_width_and_release_on_failure() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;
        let pool = crate::sparql::pool::QueryPool::new(256 << 20);
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str| {
            Builder::admitted(
                &dir.path().join(name),
                BuildOptions {
                    batch_key_bytes: Some(4096),
                    pattern_bytes: 1,
                    ..Default::default()
                },
                Some(&pool),
            )
        };
        let first = open("first").unwrap();
        let second = open("second").unwrap();
        assert_eq!(pool.granted(), pool.capacity());
        assert!(matches!(open("third"), Err(Error::BudgetExceeded(_))));
        assert!(!dir.path().join("third").exists());
        let mut compressed = GzEncoder::new(Vec::new(), Compression::fast());
        for i in 0..12 {
            writeln!(
                compressed,
                r#"<urn:s{i}> <urn:p> "{}-{i}" ."#,
                "x".repeat(4096)
            )
            .unwrap();
        }
        let data = compressed.finish().unwrap();
        let build = |builder: Builder| {
            let src = Source::from_reader(
                std::io::Cursor::new(data.clone()),
                RdfFormat::NTriples,
                None,
            );
            builder.add_source(&src).unwrap();
            assert!(builder.batches.lock().len() > 1);
            let meta = builder.finish().unwrap();
            assert_eq!(meta.quads, 12);
            assert!(meta.patterns.unwrap().skipped.is_some());
        };
        std::thread::scope(|scope| {
            scope.spawn(|| build(first));
            build(second);
        });
        assert_eq!(pool.granted(), 0);
        let failed = open("failed").unwrap();
        assert!(
            failed
                .add_source(&Source::from_bytes(
                    b"invalid".to_vec(),
                    RdfFormat::NTriples,
                    None
                ))
                .is_err()
        );
        drop(failed);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn packed_slot_limits_and_rejected_ids_cannot_publish() {
        let limit = QuadBuf::WIDE as usize;
        QuadBuf::check_width(limit, limit - 1).unwrap();
        assert!(QuadBuf::check_width(limit + 1, 0).is_err());
        assert!(QuadBuf::check_width(0, limit).is_err());
        for id in [
            Id::local(u64::MAX),
            Id::UNDEF,
            Id::bnode(Id::LOCAL_BNODE_BIT),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let b = Builder::new(dir.path(), BuildOptions::default()).unwrap();
            let mut sink = b.encoder(b.new_scope());
            assert!(
                sink.push_slots([
                    Slot::Key(b"<urn:s"),
                    Slot::Key(b"<urn:p"),
                    Slot::Id(id),
                    Slot::Id(Id::DEFAULT_GRAPH),
                ])
                .is_err()
            );
            assert!(sink.quads.is_empty());
            drop(sink);
            assert!(b.finish().is_err());
            assert!(!dir.path().join("meta.json").exists());
        }
    }

    #[test]
    fn bulk_history_never_accepts_a_partial_source_tap() {
        let dir = tempfile::tempdir().unwrap();
        let b = Builder::new(
            dir.path(),
            BuildOptions {
                batch_quads: Some(1),
                ..Default::default()
            },
        )
        .unwrap()
        .with_change_tap(10, 1 << 20);
        let source = Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> .\n<urn:s> <urn:p> <urn:o> .\n<urn:s> <urn:p> <urn:last> .\n"
                .to_vec(),
            RdfFormat::NTriples,
            None,
        );
        b.add_source(&source).unwrap();
        assert_eq!(b.input_quads(), 3);
        let tap = b.tap.as_ref().unwrap();
        assert_eq!(tap.runs.lock().len(), 3);
        tap.runs.lock().pop();
        assert!(b.take_tapped(b.input_quads()).is_none());
        assert_eq!(b.finish().unwrap().quads, 2);
    }

    #[test]
    fn failed_explicit_flush_and_overflow_never_publish_an_empty_build() {
        for failure in ["write", "batch", "input"] {
            let dir = tempfile::tempdir().unwrap();
            let b = Builder::new(dir.path(), BuildOptions::default()).unwrap();
            let mut sink = b.encoder(b.new_scope());
            sink.push_slots([
                Slot::Key(b"<urn:s"),
                Slot::Key(b"<urn:p"),
                Slot::Id(Id::bnode(1)),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
            .unwrap();
            match failure {
                "write" => std::fs::create_dir(b.tmp.path().join("b0.q")).unwrap(),
                "batch" => b.next_batch.store(usize::MAX, Ordering::Relaxed),
                _ => b.input_quads.store(u64::MAX, Ordering::Relaxed),
            }
            assert!(sink.flush().is_err());
            assert!(b.flush_error.lock().is_some());
            drop(sink);
            assert!(b.finish().is_err());
            assert!(!dir.path().join("meta.json").exists());
        }
    }

    #[test]
    fn drop_flush_failure_prevents_publishing_earlier_batches() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = Builder::new(dir.path(), BuildOptions::default()).unwrap();
        let append = |b: &Builder, n| {
            let mut sink = b.encoder(b.new_scope());
            sink.push_slots([
                Slot::Key(b"<urn:s"),
                Slot::Key(b"<urn:p"),
                Slot::Id(Id::bnode(n)),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
            .unwrap();
        };
        append(&b, 1);
        assert_eq!(b.input_quads(), 1);
        // Allow the batch descriptor, then refuse the first vocabulary sample.
        b.metadata = Mutex::new(vocabmerge::Metadata::new(
            memory::pool(512).reserve(0).unwrap(),
        ));
        append(&b, 2);
        append(&b, 3);
        assert!(
            matches!(b.finish(), Err(Error::BudgetExceeded(e)) if e.limit == 512 && e.requested == 512 + 128 + 6)
        );
        assert!(!dir.path().join("meta.json").exists());
        assert!(!dir.path().join("tmp").exists());
    }

    #[test]
    fn bulk_append_overflows_change_tap_on_literal_bytes_before_quad_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = BuildOptions {
            threads: 1,
            batch_quads: Some(2),
            ..Default::default()
        };
        let plan = BuildPlan::for_capacity(&mut opts, Some(256 << 20)).unwrap();
        let b = Builder::with_plan(dir.path(), opts, plan)
            .unwrap()
            .with_change_tap(1000, plan.change_tap_bytes());
        // A bulk append first copies the snapshot without tapping its rows.
        b.encoder(b.new_scope())
            .push_slots([
                Slot::Key(b"<urn:s"),
                Slot::Key(b"<urn:p"),
                Slot::Key(b"<urn:old"),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
            .unwrap();
        let source = |i| {
            let literal = "x".repeat(512 << 10);
            Source::from_bytes(
                format!(
                    "<urn:s> <urn:p> \"{i}a{literal}\" .\n<urn:s> <urn:p> \"{i}b{literal}\" .\n"
                )
                .into_bytes(),
                RdfFormat::NTriples,
                None,
            )
        };
        b.add_source(&source(0)).unwrap();
        assert_eq!(b.tap.as_ref().unwrap().runs.lock()[0].len(), 2);
        for i in 1..8 {
            b.add_source(&source(i)).unwrap();
        }
        assert!(b.take_tapped(b.input_quads() - 1).is_none());
        assert_eq!(b.tap.as_ref().unwrap().runs.lock().capacity(), 0);
        assert_eq!(b.finish().unwrap().quads, 17);
    }

    #[test]
    fn cancelled_build_releases_only_its_scratch_directory() {
        let dir = tempfile::tempdir().unwrap();
        let b = Builder::new(dir.path(), BuildOptions::default())
            .unwrap()
            .with_interrupt(Arc::new(|| Err(Error::Cancelled)));
        b.add_source(&Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> .".to_vec(),
            RdfFormat::NTriples,
            None,
        ))
        .unwrap();
        assert!(dir.path().join("tmp/b0.q").exists());
        assert!(matches!(b.finish(), Err(Error::Cancelled)));
        assert!(dir.path().read_dir().unwrap().next().is_none());

        std::fs::create_dir(dir.path().join("tmp")).unwrap();
        assert!(Builder::new(dir.path(), BuildOptions::default()).is_err());
        assert!(dir.path().join("tmp").exists());
    }

    /// Every kind of value comes back from the compact batch, with local ids ranked.
    #[test]
    fn quad_buf_keeps_every_value() {
        let rank: Vec<u32> = (0..10).map(|i| 9 - i).collect();
        let graph = Id::local(4).0;
        let quads = [
            [
                Id::local(0).0,
                Id::local(1).0,
                Id::local(2).0,
                Id::DEFAULT_GRAPH.0,
            ],
            [
                Id::bnode(5).0,
                Id::local(1).0,
                Id::from_i64(-42).unwrap().0,
                graph,
            ],
            [
                Id::local(3).0,
                Id::local(9).0,
                Id::bnode(1 << 40).0,
                Id::DEFAULT_GRAPH.0,
            ],
        ];
        let mut buf = QuadBuf::default();
        assert!(buf.is_empty());
        for q in quads {
            buf.push(q);
        }
        assert_eq!(buf.len(), 3);
        // the blank nodes and the integer
        assert_eq!(buf.wide.len(), 3);
        assert!(buf.named_graphs());
        let mut out = Vec::new();
        buf.expand(1..3, &rank, &mut out);
        buf.expand(0..1, &rank, &mut out);
        let ranked = |v: u64| match Id(v).tag() {
            Tag::Local => Id::local(rank[Id(v).payload() as usize] as u64).0,
            _ => v,
        };
        let want: Vec<Key> = [quads[1], quads[2], quads[0]]
            .iter()
            .map(|q| q.map(ranked))
            .collect();
        assert_eq!(out, want);
        let mut default_only = QuadBuf::default();
        default_only.push(quads[0]);
        assert!(!default_only.named_graphs());
    }

    #[test]
    fn bulk_limits_reject_object_before_growing_encoder_scratch() {
        for turtle in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut opts = BuildOptions::default();
            let mut plan = BuildPlan::for_capacity(&mut opts, None).unwrap();
            plan.key_bytes = 256;
            let b = Builder::with_plan(dir.path(), opts, plan).unwrap();
            let value = "x".repeat(4096);
            if turtle {
                let src = Source::from_bytes(
                    format!("<urn:s> <urn:p> \"{value}\" .").into_bytes(),
                    RdfFormat::Turtle,
                    None,
                );
                assert!(matches!(b.add_source(&src), Err(Error::BudgetExceeded(_))));
            } else {
                let q = Quad::new(
                    oxrdf::NamedNode::new("urn:s").unwrap(),
                    oxrdf::NamedNode::new("urn:p").unwrap(),
                    oxrdf::Literal::new_simple_literal(value),
                    GraphName::DefaultGraph,
                );
                let mut enc = b.encoder(b.new_scope());
                let before = enc.keybuf.capacity();
                assert!(matches!(enc.push_quad(&q), Err(Error::BudgetExceeded(_))));
                assert_eq!(enc.keybuf.capacity(), before);
                assert_eq!(enc.keys.len(), 0);
            }
            assert!(b.finish().is_err());
            assert!(!dir.path().join("meta.json").exists());
        }
    }

    #[test]
    fn bulk_limits_encoder_polls_within_32_rows() {
        let dir = tempfile::tempdir().unwrap();
        let b = Builder::new(dir.path(), BuildOptions::default())
            .unwrap()
            .with_interrupt(Arc::new(|| Err(Error::Cancelled)));
        let mut enc = b.encoder(b.new_scope());
        let result = (0..32).try_for_each(|_| {
            enc.push_slots([
                Slot::Key(b"<urn:s"),
                Slot::Key(b"<urn:p"),
                Slot::Key(b"<urn:o"),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
        });
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[test]
    fn bulk_limits_remap_polls_before_unlinking_a_batch() {
        let dir = tempfile::tempdir().unwrap();
        let b = Builder::new(dir.path(), BuildOptions::default()).unwrap();
        let batch = b.tmp.path().join("b0.q");
        let merged = Arc::new(AtomicBool::new(false));
        let ready = merged.clone();
        let b = b
            .with_progress(Arc::new(move |phase| {
                if phase.starts_with("vocabulary:") {
                    ready.store(true, Ordering::Relaxed);
                }
            }))
            .with_interrupt(Arc::new(move || {
                if merged.load(Ordering::Relaxed) && batch.exists() {
                    return Err(Error::Cancelled);
                }
                Ok(())
            }));
        let mut enc = b.encoder(b.new_scope());
        for i in 0..32 {
            enc.push_slots([
                Slot::Key(b"<urn:s"),
                Slot::Key(b"<urn:p"),
                Slot::Id(Id::bnode(i)),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
            .unwrap();
        }
        enc.flush().unwrap();
        drop(enc);
        assert!(matches!(b.finish(), Err(Error::Cancelled)));
        assert!(!dir.path().join("meta.json").exists());
    }

    #[test]
    fn an_interrupt_stops_the_build() {
        let mut nt = String::new();
        for i in 0..INTERRUPT_EVERY + 10 {
            nt.push_str(&format!(
                "<http://ex.org/s{i}> <http://ex.org/p> \"{i}\" .\n"
            ));
        }
        let src = Source::from_bytes(nt.into_bytes(), RdfFormat::NTriples, None);
        let calls = Arc::new(AtomicU64::new(0));
        let build = |stop_at: u64| {
            let dir = tempfile::tempdir().unwrap();
            let calls = calls.clone();
            let opts = BuildOptions {
                threads: 1,
                ..Default::default()
            };
            let b = Builder::new(dir.path(), opts)
                .unwrap()
                .with_interrupt(Arc::new(move || {
                    if calls.fetch_add(1, Ordering::Relaxed) + 1 >= stop_at {
                        return Err(Error::Cancelled);
                    }
                    Ok(())
                }));
            b.add_source(&src)?;
            b.finish()
        };
        // while encoding
        let r = build(1);
        assert!(
            matches!(r, Err(Error::Cancelled)),
            "{:?}",
            r.map(|m| m.quads)
        );
        assert_eq!(calls.swap(0, Ordering::Relaxed), 1);
        // between the phases of the build
        assert!(matches!(build(3), Err(Error::Cancelled)));
        calls.store(0, Ordering::Relaxed);
        assert_eq!(build(u64::MAX).unwrap().quads, INTERRUPT_EVERY + 10);
    }

    /// Tiny batch / sort budgets force many partial vocabularies and the external
    /// sorted-runs + k-way-merge path; the result must equal the in-memory build. Hot
    /// keys, a budget that runs out and no hot keys at all give the same index.
    #[test]
    fn external_sort_matches_in_memory() {
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..500 {
            ttl.push_str(&format!(
                "ex:s{} ex:p{} ex:o{} , \"lit {}\" , {} .\n",
                i % 37,
                i % 5,
                i % 91,
                i % 13,
                i % 17
            ));
        }
        let build = |opts: BuildOptions| {
            let dir = tempfile::tempdir().unwrap();
            let b = Builder::new(dir.path(), opts).unwrap();
            b.add_source(&Source::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            ))
            .unwrap();
            let meta = b.finish().unwrap();
            let v = Vocab::open(dir.path()).unwrap();
            let cache = BlockCache::new(1 << 20);
            let mut perms = Vec::new();
            for p in Perm::ALL {
                let idx = PermIndex::open(dir.path(), p).unwrap();
                let mut keys = Vec::new();
                idx.for_each_range(&cache, &[], |b, s, e| {
                    for i in s..e {
                        let k = b.key(i);
                        // compare by term keys (ids may differ only if vocab differs)
                        keys.push(k.map(|x| match Id(x).tag() {
                            Tag::Vocab => v.get(v.rank(Id(x)).unwrap()).unwrap(),
                            _ => x.to_le_bytes().to_vec(),
                        }));
                    }
                    Ok(())
                })
                .unwrap();
                perms.push(keys);
            }
            (meta.quads, meta.terms, perms)
        };
        let small = build(BuildOptions {
            batch_quads: Some(7),
            batch_key_bytes: Some(usize::MAX),
            sort_mem_quads: Some(50),
            threads: 3,
            hot_key_bytes: Some(1 << 20),
            ..Default::default()
        });
        let no_hot = build(BuildOptions {
            batch_quads: Some(7),
            sort_mem_quads: Some(50),
            threads: 3,
            hot_key_bytes: Some(0),
            ..Default::default()
        });
        let hot_spent = build(BuildOptions {
            batch_quads: Some(7),
            sort_mem_quads: Some(50),
            threads: 3,
            hot_key_bytes: Some(400),
            ..Default::default()
        });
        // batches that end at a few keys' bytes rather than at a quad count
        let short = build(BuildOptions {
            batch_key_bytes: Some(100),
            sort_mem_quads: Some(50),
            threads: 3,
            ..Default::default()
        });
        let big = build(BuildOptions::default());
        assert!(small.0 > 1000);
        assert_eq!(small.0, big.0);
        assert_eq!(small.1, big.1);
        assert_eq!(small.2, big.2);
        assert_eq!(short, big);
        assert_eq!(no_hot, big);
        assert_eq!(hot_spent, big);
    }

    /// The target follows the runs that whole batches pack into, not the number of rows.
    #[test]
    fn sort_targets_pack_whole_batches_into_one_merge() {
        const M: u64 = 1 << 20;
        let plan = 1 << 30;
        // Two batches in a sort give 17 runs, so a sort takes three.
        let sizes = [4 * M; 33];
        assert_eq!(pack(&sizes, 8 * M).len(), 17);
        let quads = one_pass_quads(&sizes, 8 << 20, plan, 16);
        assert_eq!(quads, 12 << 20);
        assert_eq!(pack(&sizes, quads as u64).len(), 11);
        // A target that fits already stays.
        assert_eq!(one_pass_quads(&sizes[..32], 8 << 20, plan, 16), 8 << 20);
        assert_eq!(one_pass_quads(&sizes, 8 << 20, plan, 2), 68 << 20);
        // The plan stays the limit, and uneven batches keep their order.
        assert_eq!(one_pass_quads(&sizes, 8 << 20, 10 << 20, 16), 10 << 20);
        assert_eq!(one_pass_quads(&sizes, 8 << 20, 4 << 20, 16), 4 << 20);
        assert_eq!(pack(&[5, 1, 9, 2, 2], 6), [0..2, 2..3, 3..5]);
        assert_eq!(one_pass_quads(&[5, 1, 9, 2, 2], 1, 100, 2), 13);
        assert!(pack(&[], 1).is_empty());
        assert_eq!(one_pass_quads(&[], 0, 100, 2), 1);
    }

    /// Smaller sorts write more runs and spill the regrouped rows, and the index has the
    /// same files.
    #[test]
    fn bounded_runs_build_the_same_index() {
        const ROWS: usize = 3_000;
        // Budgets of their own keep the fan-in apart from the memory of the host.
        let build = |budget_mib: u64, fan_in: usize, batch: usize, run_quads: Option<usize>| {
            let dir = tempfile::tempdir().unwrap();
            let mut opts = BuildOptions::new()
                .with_threads(1)
                .with_memory_budget(budget_mib << 20);
            opts.batch_quads = Some(batch);
            let messages = Arc::new(Mutex::new(Vec::new()));
            let log = messages.clone();
            let mut b = Builder::new(dir.path(), opts)
                .unwrap()
                .with_progress(Arc::new(move |s| log.lock().push(s.to_owned())));
            assert_eq!(b.memory.fan_in, fan_in);
            if let Some(n) = run_quads {
                b = b.with_run_quads(n);
            }
            let mut data = String::new();
            for i in 0..ROWS {
                let (s, o) = (i % 700, i * 7 % 1_000);
                data += &format!(
                    "<urn:s{s}> <urn:p{}> <urn:o{o}> <urn:g{}> .\n",
                    i % 3,
                    i % 2
                );
            }
            b.add_source(&Source::from_bytes(
                data.into_bytes(),
                RdfFormat::NQuads,
                None,
            ))
            .unwrap();
            let meta = b.finish_partitioned(uuid::Uuid::new_v4(), 1, true).unwrap();
            // "sorting chunk 1 of 6 (500 quads)"
            let chunks: Vec<usize> = messages
                .lock()
                .iter()
                .filter(|s| s.starts_with("sorting chunk"))
                .map(|s| {
                    let (_, rows) = s.split_once('(').unwrap();
                    rows.strip_suffix(" quads)").unwrap().parse().unwrap()
                })
                .collect();
            let d = meta.directory.unwrap();
            d.verify(dir.path(), true, || Ok(())).unwrap();
            let files: Vec<_> = d.files().into_iter().map(|(_, f)| f.clone()).collect();
            (chunks, files)
        };
        let (chunks, whole) = build(2816, 16, 100, None);
        assert!(chunks.is_empty(), "the plan keeps the rows in memory");
        assert_eq!(
            build(2816, 16, 100, Some(1 << 20)),
            (Vec::new(), whole.clone())
        );
        // The second build would write batches of six times its bound.
        for batch in [100, ROWS] {
            let (chunks, files) = build(2816, 16, batch, Some(500));
            assert_eq!(chunks, [500; 6], "batches of {batch}");
            assert_eq!(files, whole, "batches of {batch}");
        }
        // Thirty runs exceed one merge, so the sorts take two batches each.
        let (chunks, files) = build(2816, 16, 100, Some(100));
        assert_eq!(chunks, [200; 15]);
        assert_eq!(files, whole);
        // The smallest fan-in needs two runs of half the rows.
        let (chunks, whole) = build(312, 2, 100, None);
        assert!(chunks.is_empty(), "the smaller plan keeps them too");
        let (chunks, files) = build(312, 2, 100, Some(500));
        assert_eq!(chunks, [1_500; 2]);
        assert_eq!(files, whole);
    }

    /// One predicate with every row spills no more runs than one merge reads.
    #[test]
    fn regrouped_rows_spill_into_one_merge() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = BuildOptions::new()
            .with_threads(1)
            .with_memory_budget(2816 << 20);
        opts.batch_quads = Some(100);
        let b = Builder::new(dir.path(), opts).unwrap().with_run_quads(200);
        let mut e = b.encoder(b.new_scope());
        for i in 0..3_200 {
            e.push_slots([
                Slot::Id(Id::from_i64(i).unwrap()),
                Slot::Key(b"<urn:p"),
                Slot::Id(Id::from_i64(i).unwrap()),
                Slot::Id(Id::DEFAULT_GRAPH),
            ])
            .unwrap();
        }
        e.finish().unwrap();
        assert_eq!(b.input_quads(), 3_200);
        // Half of a sort is 100 rows, which would spill 32 runs.
        assert_eq!(b.regroup_quads(1 << 20), 200);
        assert_eq!(b.regroup_quads(150), 150, "the plan stays the limit");
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn parallel_default_graph_orders_match_serial_members_and_statistics() {
        let build = |workers, wide, spill| {
            let dir = tempfile::tempdir().unwrap();
            let mut opts = BuildOptions::new()
                .with_threads(workers)
                .with_memory_budget(7 << 30);
            opts.batch_quads = Some(1 << 15);
            opts.hot_key_bytes = Some(0);
            if spill {
                opts.sort_mem_quads = Some(1 << 15);
            }
            let b = Builder::new(dir.path(), opts).unwrap();
            let mut enc = b.encoder(b.new_scope());
            // One full writer batch plus duplicates. All objects of a
            // predicate land in the same POS regrouping sort.
            for i in (0..65536u64).rev().chain(0..128) {
                let subject = format!("<urn:s{}", i % 4096);
                let object = format!("<urn:o{}", i / 4096);
                enc.push_slots([
                    Slot::Key(subject.as_bytes()),
                    Slot::Key(b"<urn:p"),
                    Slot::Key(object.as_bytes()),
                    Slot::Id(Id::DEFAULT_GRAPH),
                ])
                .unwrap();
            }
            enc.finish().unwrap();
            if wide {
                let mut batches = b.batches.lock();
                batches[0].narrow = false;
                batches[0].triple = false;
            }
            let meta = b.finish_partitioned(uuid::Uuid::new_v4(), 1, true).unwrap();
            assert_eq!(meta.quads, 65536);
            let d = meta.directory.unwrap();
            d.verify(dir.path(), true, || Ok(())).unwrap();
            d.files()
                .into_iter()
                .map(|(_, f)| f.clone())
                .collect::<Vec<_>>()
        };
        // The external build samples from the written SPO blocks. The
        // in-memory builds must select identical rows and expand grid ids.
        let serial = build(1, false, false);
        assert_eq!(build(6, false, false), serial);
        assert_eq!(build(9, false, false), serial);
        assert_eq!(build(6, true, false), serial);
        assert_eq!(build(1, false, true), serial);
    }

    #[test]
    fn format6_sort_width_and_order_parity() {
        let data = r#"<urn:z> <urn:p> <urn:a> .
<urn:a> <urn:q> _:b .
_:b <urn:p> "268435455"^^<http://www.w3.org/2001/XMLSchema#integer> .
<urn:z> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:C> .
<urn:z> <urn:p> <urn:a> .
"#;
        let build =
            |extra: &str, spill: bool, prefer_virtual: bool, force_wide: bool, width: usize| {
                let dir = tempfile::tempdir().unwrap();
                let mut opts = BuildOptions::new().with_threads(1);
                opts.batch_quads = Some(1);
                opts.sort_mem_quads = Some(if spill { 2 } else { 10 });
                let messages = Arc::new(Mutex::new(Vec::new()));
                let log = messages.clone();
                let b = Builder::new(dir.path(), opts)
                    .unwrap()
                    .with_progress(Arc::new(move |s| log.lock().push(s.to_owned())));
                b.add_source(&Source::from_bytes(
                    format!("{data}{extra}").into_bytes(),
                    RdfFormat::NQuads,
                    None,
                ))
                .unwrap();
                if force_wide {
                    // Keep the input identical while selecting the old full-build path.
                    let mut batches = b.batches.lock();
                    batches[0].narrow = false;
                    batches[0].triple = false;
                }
                let meta = b
                    .finish_partitioned(uuid::Uuid::new_v4(), 1, prefer_virtual)
                    .unwrap();
                let messages = messages.lock();
                assert!(
                    messages.contains(&format!("sorting with {width}-byte keys")),
                    "{messages:?}"
                );
                assert_eq!(
                    messages.iter().any(|s| s.starts_with("sorting chunk")),
                    spill
                );
                let virtual_gspo =
                    prefer_virtual && !extra.contains("<urn:g>") && !extra.ends_with("_:b .");
                assert_eq!(meta.format_version, 6);
                assert_eq!(meta.virtual_gspo(), virtual_gspo);
                let floor = if virtual_gspo {
                    19
                } else if meta.has_feature(FEATURE_BP128) {
                    18
                } else {
                    17
                };
                assert_eq!(meta.required_reader(true), floor);
                let d = meta.directory.unwrap();
                assert_eq!(d.permutations.gspo.is_empty(), virtual_gspo);
                d.verify(dir.path(), true, || Ok(())).unwrap();
                let cache = BlockCache::new(1 << 20);
                let read = |perm| {
                    let idx = PermIndex::open(dir.path(), perm).unwrap();
                    let mut keys = Vec::new();
                    idx.for_each_range(&cache, &[], |b, start, end| {
                        keys.extend((start..end).map(|i| b.key(i)));
                        Ok(())
                    })
                    .unwrap();
                    keys
                };
                let spo = read(Perm::Spo);
                assert_eq!(spo.len(), 4 + usize::from(!extra.is_empty()));
                for p in Perm::ALL {
                    let mut want: Vec<_> = spo
                        .iter()
                        .map(|k| p.to_key(&Perm::Spo.to_quad(k)))
                        .collect();
                    want.sort_unstable();
                    assert_eq!(read(p), want, "{p:?}");
                }
                // The random build UUID changes filenames, but every member's
                // byte count and digest must match, including statistics.
                let files = d
                    .files()
                    .into_iter()
                    .map(|(_, f)| f.clone())
                    .collect::<Vec<_>>();
                (spo, files)
            };
        for prefer_virtual in [false, true] {
            let wide = build("", false, prefer_virtual, true, 32);
            for spill in [false, true] {
                assert_eq!(build("", spill, prefer_virtual, false, 16), wide);
            }
        }
        // The graph column takes the grid labels of its ranks like the other columns, also
        // when the same triple is in two graphs and when a blank node names a graph. A wide
        // object in the default graph stays in a 16-byte triple. A final batch with both a
        // named graph and a wide object widens every earlier chunk.
        for (extra, width) in [
            ("<urn:z> <urn:p> <urn:a> <urn:g> .", 16),
            ("<urn:z> <urn:p> <urn:a> _:b .", 16),
            (
                r#"<urn:z> <urn:p> "268435456"^^<http://www.w3.org/2001/XMLSchema#integer> ."#,
                16,
            ),
            (
                r#"<urn:z> <urn:p> "-1"^^<http://www.w3.org/2001/XMLSchema#integer> ."#,
                16,
            ),
            (
                r#"<urn:z> <urn:p> "268435456"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g> ."#,
                32,
            ),
        ] {
            let wide = build(extra, false, true, true, 32);
            for spill in [false, true] {
                assert_eq!(build(extra, spill, true, false, width), wide, "{extra}");
            }
        }
    }

    /// Every permutation holds each distinct quad once, in its own order, whether it is
    /// sorted from runs or produced from its partner's stream (with spilled first-column
    /// runs), with and without named graphs.
    #[test]
    fn permutations_hold_every_quad_in_order() {
        let mut nq = String::new();
        for rep in 0..2 {
            for i in 0..300 {
                let g = match (i % 4, rep) {
                    (0, _) => String::new(),
                    (k, _) => format!("<http://ex.org/g{k}>"),
                };
                nq.push_str(&format!(
                    "<http://ex.org/s{}> <http://ex.org/p{}> \"o{}\" {g} .\n",
                    i % 23,
                    i % 3,
                    i % 41
                ));
            }
        }
        let default_only: String = nq
            .lines()
            .filter(|l| !l.contains("/g"))
            .map(|l| format!("{l}\n"))
            .collect();
        for data in [&nq, &default_only] {
            for opts in [
                BuildOptions {
                    batch_quads: Some(13),
                    sort_mem_quads: Some(40),
                    threads: 2,
                    ..Default::default()
                },
                BuildOptions::default(),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let b = Builder::new(dir.path(), opts).unwrap();
                b.add_source(&Source::from_bytes(
                    data.as_bytes().to_vec(),
                    RdfFormat::NQuads,
                    None,
                ))
                .unwrap();
                b.finish().unwrap();
                let cache = BlockCache::new(1 << 20);
                let read = |p: Perm| {
                    let idx = PermIndex::open(dir.path(), p).unwrap();
                    let mut keys = Vec::new();
                    idx.for_each_range(&cache, &[], |b, s, e| {
                        keys.extend((s..e).map(|i| b.key(i)));
                        Ok(())
                    })
                    .unwrap();
                    keys
                };
                let quads: Vec<[Id; 4]> = read(Perm::Spo)
                    .iter()
                    .map(|k| Perm::Spo.to_quad(k))
                    .collect();
                let distinct: std::collections::HashSet<_> = data.lines().collect();
                assert_eq!(quads.len(), distinct.len());
                assert!(std::fs::read_dir(dir.path().join("tmp")).is_err());
                for p in Perm::ALL {
                    let mut want: Vec<Key> = quads.iter().map(|q| p.to_key(q)).collect();
                    want.sort_unstable();
                    assert_eq!(read(p), want, "{}", p.name());
                }
            }
        }
    }

    #[test]
    fn external_sort_statistics_skip_duplicate_quads() {
        // every quad appears three times, in different batches
        let mut nt = String::new();
        for _ in 0..3 {
            for i in 0..40 {
                nt.push_str(&format!(
                    "<http://ex.org/s{i}> <http://ex.org/p{}> <http://ex.org/o{}> .\n\
                     <http://ex.org/s{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/C{}> .\n",
                    i % 3,
                    i % 7,
                    i % 2
                ));
            }
        }
        let stats = |opts: BuildOptions| {
            let dir = tempfile::tempdir().unwrap();
            let b = Builder::new(dir.path(), opts).unwrap();
            b.add_source(&Source::from_bytes(
                nt.as_bytes().to_vec(),
                RdfFormat::NTriples,
                None,
            ))
            .unwrap();
            let meta = b.finish().unwrap();
            let stats: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.path().join("stats.json")).unwrap())
                    .unwrap();
            (meta.quads, stats)
        };
        let (quads, external) = stats(BuildOptions {
            batch_quads: Some(5),
            sort_mem_quads: Some(20),
            threads: 2,
            ..Default::default()
        });
        let (_, in_memory) = stats(BuildOptions::default());
        assert_eq!(quads, 80);
        assert_eq!(external, in_memory);
        let counted: u64 = external["predicates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["count"].as_u64().unwrap())
            .sum();
        assert_eq!(counted, 80);
    }

    #[test]
    fn build_small() {
        let dir = tempfile::tempdir().unwrap();
        let ttl = r#"
@prefix ex: <http://ex.org/> .
ex:a a ex:C ; ex:p 1, 2, "x" ; ex:q _:b1 .
ex:b a ex:C ; ex:p 2 .
_:b1 ex:p ex:a .
"#;
        let b = Builder::new(dir.path(), BuildOptions::default()).unwrap();
        b.add_source(&Source::from_bytes(
            ttl.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        ))
        .unwrap();
        let meta = b.finish().unwrap();
        assert_eq!(meta.quads, 8);
        assert!(meta.prefixes.contains_key("ex"));
        let v = Vocab::open(dir.path()).unwrap();
        // ex:a ex:b ex:C ex:p ex:q "x" rdf:type
        assert_eq!(v.len(), 7);
        let cache = BlockCache::new(1 << 20);
        for p in Perm::ALL {
            let idx = PermIndex::open(dir.path(), p).unwrap();
            assert_eq!(idx.count(&cache, &[]).unwrap(), 8);
        }
        let stats: Stats =
            serde_json::from_slice(&std::fs::read(dir.path().join("stats.json")).unwrap()).unwrap();
        assert_eq!(stats.classes.len(), 1);
        assert_eq!(stats.classes[0].1, 2);
        assert_eq!(stats.distinct_predicates, 3);
        let pstat = stats
            .predicate(v.find_id(&id::iri_key("http://ex.org/p")).unwrap().0)
            .unwrap();
        assert_eq!(pstat.count, 5);
        assert_eq!(pstat.distinct_subjects, 3);
        assert_eq!(pstat.distinct_objects, 4);
    }

    #[test]
    fn lookup_windows_preserve_batch_bytes_and_blank_node_order() {
        use crate::io::ParseMode;
        let mut data = String::new();
        for i in 0..43 {
            data += &format!("<urn:s{i}> <urn:p> <urn:o{}> .\n", i % 4);
            if i % 5 == 0 {
                data += &format!("_:s{i} <urn:q> _:o{i} _:g{i} .\n");
            }
        }
        let build = |mode| {
            let dir = tempfile::tempdir().unwrap();
            let mut opts = BuildOptions::new().with_threads(1);
            opts.batch_quads = Some(7);
            opts.hot_key_bytes = Some(0);
            let b = Builder::new(dir.path(), opts).unwrap();
            let mut src = Source::from_bytes(lines::gzip(data.as_bytes()), RdfFormat::NQuads, None);
            src.lenient = true;
            src.parse_mode = mode;
            b.add_source(&src).unwrap();
            assert_eq!(
                b.window_iri_probes.load(Ordering::Relaxed),
                if mode == ParseMode::Auto { 43 } else { 0 }
            );
            assert_eq!(
                b.next_bnode.load(Ordering::Relaxed),
                b.opts.first_bnode + 27
            );
            let batches = b.batches.lock();
            assert_eq!(
                batches.iter().map(|x| x.quads).collect::<Vec<_>>(),
                [7, 7, 7, 7, 7, 7, 7, 3]
            );
            batches
                .iter()
                .map(|x| {
                    let read =
                        |ext| std::fs::read(b.tmp.path().join(format!("b{}.{ext}", x.id))).unwrap();
                    (read("voc"), read("q"))
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(build(ParseMode::Auto), build(ParseMode::Buffered));
    }

    #[test]
    fn lookup_window_reports_sink_failure_before_malformed_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = Builder::new(dir.path(), BuildOptions::new().with_threads(1)).unwrap();
        b.cap_preview(1);
        let mut src = Source::from_bytes(
            lines::gzip(
                b"_:a <urn:p> <urn:o> .\n_:b <urn:p> <urn:o> .\n_:c <urn:p> <urn:o> .\nbroken\n",
            ),
            RdfFormat::NTriples,
            None,
        );
        src.lenient = true;
        let error = b.add_source(&src).unwrap_err().to_string();
        // The three probes precede encoding, but the second row fails before
        // allocating its blank node or parsing the malformed suffix.
        assert_eq!(b.window_iri_probes.load(Ordering::Relaxed), 3);
        assert!(error.contains("bulk preview exceeds 1 quads"), "{error}");
        assert_eq!(b.next_bnode.load(Ordering::Relaxed), b.opts.first_bnode + 1);
    }

    #[test]
    fn lenient_external_load_matches_buffered_index_and_statistics() {
        use crate::io::ParseMode;
        let mut data = String::new();
        for i in 0..12_345 {
            let s = i % 1901;
            let o = (i * 7) % 2053;
            data += &format!("<urn:s{s}> <urn:p{}> <urn:o{o}> <urn:g> .\n", i % 5);
            if i % 31 == 0 {
                data += &format!("<urn:s{s}> <urn:p\\u0030> \"雪\\n{i}\"@en .\n");
            }
        }
        let build = |mode, hot| {
            let dir = tempfile::tempdir().unwrap();
            let mut opts = BuildOptions::new().with_threads(1);
            opts.batch_quads = Some(1536);
            opts.sort_mem_quads = Some(3072);
            opts.hot_key_bytes = Some(hot);
            let b = Builder::new(dir.path(), opts).unwrap();
            let mut src = Source::from_bytes(lines::gzip(data.as_bytes()), RdfFormat::NQuads, None);
            src.lenient = true;
            src.parse_mode = mode;
            b.add_source(&src).unwrap();
            assert_eq!(
                b.window_iri_probes.load(Ordering::Relaxed),
                if mode == ParseMode::Auto { 12_345 } else { 0 }
            );
            assert!(b.batches.lock().len() > 1);
            let meta = b.finish_partitioned(uuid::Uuid::new_v4(), 1, true).unwrap();
            let d = meta.directory.unwrap();
            d.verify(dir.path(), true, || Ok(())).unwrap();
            d.files()
                .into_iter()
                .map(|(_, f)| f.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            build(ParseMode::Auto, 1 << 20),
            build(ParseMode::Buffered, 0)
        );
    }

    #[test]
    fn partitioned_streaming_digests_verify_for_front_and_fsst_external_builds() {
        use std::io::Write;
        for codec in [VocabCodec::Front, VocabCodec::Fsst] {
            let dir = tempfile::tempdir().unwrap();
            let b = Builder::new(
                dir.path(),
                BuildOptions {
                    batch_quads: Some(128),
                    sort_mem_quads: Some(256),
                    threads: 2,
                    vocab_codec: Some(codec),
                    ..Default::default()
                },
            )
            .unwrap();
            // Exercise HashingWriter directly against File::read too.
            let probe = dir.path().join("probe.bin");
            {
                let mut hw =
                    crate::format6::HashingWriter::new(std::fs::File::create(&probe).unwrap());
                hw.write_all(b"hello world ").unwrap();
                hw.write_all(&[0xAB; 4096]).unwrap();
                hw.flush().unwrap();
                let (_, digest) = hw.finish();
                assert_eq!(
                    digest,
                    crate::format6::File::read(&probe, || Ok(())).unwrap()
                );
            }
            let _ = std::fs::remove_file(&probe);

            let mut nt = String::from("# header\n");
            for i in 0..800u64 {
                nt.push_str(&format!(
                    "<http://dbpedia.org/resource/Entity_{}> <http://dbpedia.org/ontology/wikiPageWikiLink> <http://dbpedia.org/resource/Target_{}> .\n",
                    i % 120,
                    (i * 7) % 180
                ));
                if i % 4 == 0 {
                    nt.push_str(&format!(
                        "<http://dbpedia.org/resource/Entity_{}> <http://dbpedia.org/ontology/abstract> \"Abstract text \\\"#{i}\\\" with repeated vocabulary phrases.\"@en .\n",
                        i % 120
                    ));
                }
            }
            let src_path = dir.path().join("input.nt");
            std::fs::write(&src_path, nt).unwrap();
            let mut src = Source::from_path(&src_path, None).unwrap();
            src.lenient = true;
            b.add_source(&src).unwrap();
            let meta = b.finish_partitioned(uuid::Uuid::new_v4(), 1, true).unwrap();
            assert_eq!(meta.quads, 560);
            let d = meta.directory.expect("partitioned directory");
            d.verify(dir.path(), true, || Ok(())).unwrap();
        }
    }
}
