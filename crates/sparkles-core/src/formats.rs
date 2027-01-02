//! The registry of on-disk formats: every kind of file Sparkles keeps, the version this
//! build writes, and the versions it reads.
//!
//! This table is the one place a format version is declared. The store, `sparkles check`,
//! backup restore, `sparkles migrate`, `GET /$/server` (its `formats` member) and the
//! fixture test (`tests/formats.rs`) read it. The constants of the modules that own a
//! file (for example [`crate::builder::FORMAT_VERSION`]) either come from here or are
//! checked against it by this module's tests, so the two cannot drift apart.
//!
//! # Changing a format
//!
//! Each change is one of four kinds, tried in this order (X12 §4.3):
//!
//! 1. **Additive.** A new member with a default, a flag bit that old readers ignore, a new
//!    optional file. No version changes, and nothing here changes.
//! 2. **Lazy in place.** The reader accepts the old and the new form and writes the new
//!    one the next time it writes the file. Raise the kind's `writes`, add the new
//!    version to `reads`, and raise the dataset's `minimumReader` (see
//!    [`DATASET_READER`](crate::commit::DATASET_READER) and [`crate::commit::require_reader`])
//!    before the first file in the new form is written, so that an older release refuses
//!    the dataset instead of misreading it.
//! 3. **At compaction.** For the generation index: add the new format to
//!    [`READABLE_INDEX_FORMATS`] and raise [`crate::builder::FORMAT_VERSION`]. The next
//!    compaction writes the new format, and older generations stay readable until they
//!    expire.
//! 4. **Explicit migration.** When the old form cannot practically be read, register a
//!    step in [`crate::migrate`] from the old version to the new one, and leave the old
//!    version out of `reads`. The store then refuses the old form with a message that
//!    names `sparkles migrate`.
//!
//! A derived kind ([`Class::Derived`]) never needs a migration: a version this build
//! does not read can be rebuilt from the primary files. A required reference
//! such as [`CHARACTERISTIC_SETS`] can still prevent opening the generation.
//!
//! A settings file ([`SETTINGS`]) changes additively, or by raising its `writes` with an
//! upgrade in its reader, which then rewrites the file at the next settings write. Its
//! `format` member is absent in files written before markers existed, which reads as 1.
//! [`settings_to_vec`] and [`settings_from_slice`] add and check the member.
//!
//! A store refuses a dataset whose settings file is newer than this build writes. It does
//! so at open, after it has the database's lock and before it writes any file, with the
//! checks that `sparkles migrate --check` applies to primary settings. A refused open
//! leaves every file as it was. The live text settings are checked when opening that
//! index, so unsupported versions leave just the index unavailable. The informational
//! files in [`INFORMATIONAL_SETTINGS`] never refuse a dataset.
//!
//! Settings files that a release rewrites through a typed struct drop the members that
//! struct does not know. An additive member of such a file must therefore be safe to lose
//! when an older release rewrites the file, or it needs a `format` bump. `dataset.json`
//! keeps unknown members on a rewrite, and so do the files that the server writes as raw
//! JSON values, such as the assistant settings and the runtime layers.
//!
//! Every version that changes is listed under the **Format** heading of the release's
//! CHANGELOG entry.

use crate::error::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// The version of Sparkles this build is, as recorded in `writtenBy` of `dataset.json`
/// and in backup manifests.
pub const SPARKLES_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What a file holds, which decides how a format change is handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    /// Data that cannot be recomputed. Readers keep older versions inside the window.
    Primary,
    /// An index rebuilt from primary files when its version is not read here.
    Derived,
    /// A small JSON settings or state file.
    Config,
    /// A file of a backup repository, kept possibly for years.
    Archive,
}

/// One kind of file, with its versions.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileKind {
    /// A short stable name (`wal`, `index`, ...), used in messages and in `--check` output.
    pub id: &'static str,
    /// The files of this kind.
    pub files: &'static str,
    /// Where the version is recorded.
    pub marker: &'static str,
    pub class: Class,
    /// The version this build writes.
    pub writes: u32,
    /// The versions this build reads, ascending. A version 0 means files without a
    /// marker, written before the marker existed.
    pub reads: &'static [u32],
}

impl FileKind {
    /// Whether this build reads version `v`.
    pub fn reads(&self, v: u32) -> bool {
        self.reads.contains(&v)
    }

    /// The versions this build reads, for messages: `2`, `1 and 2`, `0, 1 and 2`.
    pub fn readable(&self) -> String {
        list(self.reads)
    }

    /// Refuse a file of version `found` that this build does not read. `what` names the
    /// file, `written_by` is the release that wrote it if known. A newer version asks for
    /// a newer release. An older one names `sparkles migrate` when a step upgrades it,
    /// and dump and reload otherwise.
    pub fn refuse(&self, what: &str, found: u32, written_by: Option<&str>) -> Error {
        let by = written_by
            .map(|v| format!(", written by Sparkles {v}"))
            .unwrap_or_default();
        let reads = self.readable();
        let s = if self.reads.len() == 1 { "" } else { "s" };
        let head = format!(
            "{what} has {} version {found}{by}; Sparkles {SPARKLES_VERSION} reads version{s} {reads}",
            self.id
        );
        if self.reads.iter().all(|&r| found > r) {
            return Error::Unsupported(format!(
                "{head}. It was written by a newer release: open it with that release or a later one"
            ));
        }
        if crate::migrate::upgrades(self.id, found) {
            return Error::Unsupported(format!(
                "{head}. Upgrade it with `sparkles migrate`, which keeps its history"
            ));
        }
        Error::Unsupported(format!("{head}. {}", dump_and_reload(written_by)))
    }

    /// `Ok` when this build reads version `found`, else [`refuse`](Self::refuse).
    pub fn check(&self, what: &str, found: u32, written_by: Option<&str>) -> Result<()> {
        if self.reads(found) {
            Ok(())
        } else {
            Err(self.refuse(what, found, written_by))
        }
    }
}

/// The sentence that tells how to carry a file this build no longer reads forward: dump
/// it with the release that wrote it, `written_by` when known, and load the dump.
pub(crate) fn dump_and_reload(written_by: Option<&str>) -> String {
    let dump = written_by
        .map(|v| format!("Sparkles {v}"))
        .unwrap_or_else(|| "the release that wrote it".into());
    format!(
        "It is older than this release reads: dump it with `sparkles dump` from {dump} and load the dump with `sparkles load`"
    )
}

fn list(v: &[u32]) -> String {
    match v {
        [] => "none".into(),
        [a] => a.to_string(),
        [rest @ .., last] => {
            let rest: Vec<String> = rest.iter().map(u32::to_string).collect();
            format!("{} and {last}", rest.join(", "))
        }
    }
}

/// The generation index formats this build reads (`format_version` of `meta.json`).
/// [`crate::builder::FORMAT_VERSION`] is the flat one, and a new persistent dataset builds
/// [`crate::builder::IndexFormat::default`]. A change that is read and
/// rewritten at compaction adds the new format here and keeps the previous one. The
/// first release reads one format, since the cutoff of spec X16 Phase 1 refuses the
/// pre-release formats 2 to 4.
pub const READABLE_INDEX_FORMATS: &[u32] =
    &[5, crate::format6::VERSION, crate::format6::runs::VERSION];

/// The write-ahead log version this build writes for an activated store: a header
/// record with the magic and this version starts every new `wal.log` (see
/// [`crate::store::wal`]). A plain store writes version 1.
pub const WAL_VERSION: u32 = 2;

/// `dataset.json`: the dataset id and the reader capabilities a database needs. Its
/// `format` is [`crate::commit::DATASET_FORMAT`], which marks the first-release cutoff,
/// and `reads` lists the readers of that format. A `format` 1 file, or one that
/// requires a reader below [`crate::commit::OLDEST_DATASET_READER`], is a pre-release
/// form that [`crate::commit::check_dataset_compatibility`] refuses with the
/// dump-and-reload message.
pub const DATASET: FileKind = FileKind {
    id: "dataset",
    files: "dataset.json",
    marker: "`format` 2, `minimumReader`, `writtenBy`, and `configurationRequirement` from reader 12",
    class: Class::Primary,
    writes: crate::commit::DATASET_READER,
    reads: &[
        5,
        6,
        7,
        8,
        9,
        10,
        11,
        crate::jobs::DELIVERY_READER,
        crate::jobs::ANALYSIS_READER,
        crate::store::source_manifests::READER,
        crate::format6::READER,
        crate::store::tier::READER,
        crate::builder::binary::READER,
        crate::format6::BP128_READER,
        crate::format6::DEFAULT_GSPO_READER,
        crate::format6::runs::READER,
        crate::view_contract::graphs::READER,
    ],
};

/// Physical proof of an immutable object version for one `partitioned` range.
pub const TIER_RECEIPT: FileKind = FileKind {
    id: "tier-receipt",
    files: "gen-*/*.tier",
    marker: "`format`",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

/// The private cache must never be cleaned by a reader of an older layout.
pub const SEGMENT_CACHE: FileKind = FileKind {
    id: "segment-cache",
    files: "cache.json",
    marker: "`format`",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// A generation's index: `gen-*/meta.json` and the permutation and vocabulary files.
/// `flat` is the segmented layout of spec X07 §6.5 with the `features` list of spec
/// X11 §7.1 always present in meta.json, empty for a generation without one, and the
/// sparse vocabulary index `vocab.idx` required. `writes` is that layout, which holds
/// every empty first generation. `partitioned` (6) and `lsm` (7) are written
/// as well, for the datasets that [`crate::builder::IndexFormat`] selects.
pub const INDEX: FileKind = FileKind {
    id: "index",
    files: "gen-*/meta.json and the index files",
    marker: "`format_version` of meta.json and its `features`, including bp128-columns, default-gspo-v1 and delta-runs-v1",
    class: Class::Primary,
    writes: crate::builder::FORMAT_VERSION,
    reads: READABLE_INDEX_FORMATS,
};

/// A zero codec word means legacy LZ4. BP01 requires the bp128-columns feature.
pub const SEGMENT_CODEC: FileKind = FileKind {
    id: "segment-codec",
    files: "gen-*/*.seg and corresponding .dat frames",
    marker: "SPKSEG01 bytes 12..16, zero for LZ4 or BP01 for packed columns",
    class: Class::Primary,
    writes: 1,
    reads: &[0, 1],
};

/// The sparse vocabulary index of a generation, which index format 5 requires: a
/// generation without one, or whose index does not describe its vocabulary, is corrupt.
pub const VOCAB_INDEX: FileKind = FileKind {
    id: "vocab-index",
    files: "gen-*/vocab.idx",
    marker: "magic `SPKVIDX1` or `SPKVIDX2`",
    class: Class::Primary,
    writes: 2,
    reads: &[1, 2],
};

/// The optional off-grid labels of a `partitioned` vocabulary partition.
pub const VOCAB_IDS: FileKind = FileKind {
    id: "vocab-ids",
    files: "gen-*/v-*.ids",
    marker: "SPKVIDS followed by NUL and a little-endian version",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

/// The FSST symbol tables of a generation's vocabulary (spec X11 Phase 2a), present
/// when meta.json lists the `fsst-vocab` feature.
pub const VOCAB_FSST: FileKind = FileKind {
    id: "vocab-fsst",
    files: "gen-*/vocab.fsst",
    marker: "the u32 after the `SPKFSST\\0` magic",
    class: Class::Primary,
    writes: crate::vocab::fsst::VERSION,
    reads: &[1],
};

/// The numeric column of a generation's vocabulary. Derived from the vocabulary keys: a
/// version this build does not read is ignored so queries decode from the vocabulary, and
/// compaction or `vocab-index` rebuilds the current version.
pub const NUMERIC_COLUMN: FileKind = FileKind {
    id: "numeric-column",
    files: "gen-*/vocab.num",
    marker: "magic `SPKVNUM4`; another version is not used, queries decode from the vocabulary, and compaction or `vocab-index` rebuilds it",
    class: Class::Derived,
    writes: 4,
    reads: &[4],
};

/// A generation's predicate patterns (X11 Phase 1). Derived from the generation's SPO
/// permutation: a version this build does not read is left unused, queries read the
/// permutations instead, and the next full compaction writes the current version.
pub const PATTERNS: FileKind = FileKind {
    id: "patterns",
    files: "gen-*/patterns.bin",
    marker: "the u32 after the `SPKPATT\\0` magic; another version is not used and is rebuilt at the next full compaction",
    class: Class::Derived,
    writes: crate::patterns::VERSION,
    reads: &[1],
};

/// A generation's reifier proposition-term index (roadmap item 766). Derived from the
/// generation's POS permutation and vocabulary: a version this build does not read is
/// left unused, claim lookups fall back to scanning, and the next compaction writes the
/// current version.
pub const REIFIERS: FileKind = FileKind {
    id: "reifiers",
    files: "gen-*/reifiers.bin",
    marker: "the u32 after the `SPKREIF\\0` magic; another version is not used and is rebuilt at the next compaction",
    class: Class::Derived,
    writes: crate::reifiers::VERSION,
    reads: &[1],
};

/// The planner's correlation statistics of a generation: the remainders of its subject
/// sets and its node sets (see [`crate::builder::correlations`]). They are the member
/// `correlations` of `stats.json`, whose version is read before the rest of it. A version
/// this build does not read is not used, the planner estimates as without them, and the
/// next full compaction writes the current version. Releases before them ignore the member.
pub const PLANNER_STATISTICS: FileKind = FileKind {
    id: "planner-statistics",
    files: "gen-*/stats.json, its member correlations",
    marker: "`version` of the member `correlations`; another version is not used and is rebuilt at the next full compaction",
    class: Class::Derived,
    writes: crate::builder::correlations::VERSION,
    reads: &[1, 2],
};

/// Subject and node sets referenced by the planner summary. Although derived,
/// a file named by the summary is required. An unknown version refuses open
/// because older readers cannot safely copy or interpret that generation.
pub const CHARACTERISTIC_SETS: FileKind = FileKind {
    id: "characteristic-sets",
    files: "gen-*/stats.bin",
    marker: "little-endian u32 following SPKSETS\\0",
    class: Class::Derived,
    writes: crate::builder::binary::VERSION,
    reads: &[1],
};

/// The terms added since a generation was built. Version 1, the pre-release file of the
/// entries alone without a header, is refused with the dump-and-reload message.
pub const DELTA_VOCAB: FileKind = FileKind {
    id: "delta-vocab",
    files: "gen-*/delta.vocab",
    marker: "framed header `\\x89SDV` with its version",
    class: Class::Primary,
    writes: crate::vocab::delta::VERSION,
    reads: &[2],
};

/// A generation's write-ahead log. Version 1 is the log of a plain store and version 2,
/// which seals a final configuration-reference record with commit flag 4, the log of an
/// activated store, so both are current. Version 0, a log without the header record, is
/// the pre-release form that the cutoff of spec X16 Phase 1 refuses.
pub const WAL: FileKind = FileKind {
    id: "wal",
    files: "gen-*/wal.log",
    marker: "a 33-byte header record (magic `\\x89SPKWAL\\n` and the version). Version 2 seals a final configuration-reference record with commit flag 4, and version 3 also carries control records with commit flag 8",
    class: Class::Primary,
    writes: WAL_CONTROL_VERSION,
    reads: &[1, 2, 3],
};

/// The write-ahead log version a store with a control keyspace writes, activated or
/// not: version 2 with `WAL_CONTROL` records (spec C26 §7).
pub const WAL_CONTROL_VERSION: u32 = 3;

/// The write-ahead log version of a member of an ordered family: version 3 with the
/// position and hash of [`crate::store::family_log::stamp`] in every transaction (spec F10
/// §13.3). This build defines its transactions and refuses a log that has it.
pub const WAL_FAMILY_VERSION: u32 = 4;

/// The dataset reader that an ordered family will require. This build does not read it, so
/// it refuses such a dataset before it opens a file for writing.
pub const FAMILY_READER: u32 = crate::commit::DATASET_READER + 1;

/// The control log at the dataset root (spec C26 §7, [`crate::control`]).
pub const CONTROL_LOG: FileKind = FileKind {
    id: "control-log",
    files: "control.log",
    marker: "a 16-byte header (magic `\\x89SPKCTL\\n` and the version), then frames with their length and CRC-32",
    class: Class::Primary,
    writes: crate::control::LOG_VERSION,
    reads: &[1],
};

/// The control checkpoint at the dataset root (spec C26 §7, [`crate::control`]).
pub const CONTROL_CHECKPOINT: FileKind = FileKind {
    id: "control-checkpoint",
    files: "control.bin",
    marker: "magic `\\x89SPKCKP\\n` and the version, the entries in key order and a SHA-256 trailer",
    class: Class::Primary,
    writes: crate::control::CHECKPOINT_VERSION,
    reads: &[1],
};

/// Primary configuration binding of a generation's base data revision.
pub const GENERATION_COMMIT: FileKind = FileKind {
    id: "generation-commit",
    files: "gen-*/commit.json",
    marker: "format; version 2 requires an explicit configurationBinding",
    class: Class::Primary,
    writes: 2,
    reads: &[1, 2],
};

pub const CONFIGURATION_GENERATION: FileKind = FileKind {
    id: "configuration-generation",
    files: "evidence-history/LINEAGE/generations/SHA256.json",
    marker: "format and the digest of the unique canonical document. Format 2 records projectionOnly graphs",
    class: Class::Primary,
    writes: crate::store::managed_history::GENERATION_FORMAT,
    reads: &[1, 2],
};

pub const CONFIGURATION_COVERAGE: FileKind = FileKind {
    id: "configuration-coverage",
    files: "evidence-history/LINEAGE/coverage.json",
    marker: "format 1 and its digest anchored in managed.json",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

pub const CONFIGURATION_ORIGIN: FileKind = FileKind {
    id: "configuration-origin",
    files: "evidence-history/origin.json",
    marker: "format 1 (metadata-only) or 2 (destination publication and imported source prefix/identity closure)",
    class: Class::Primary,
    writes: 2,
    reads: &[1, 2],
};

/// The commit catalog.
pub const COMMITS: FileKind = FileKind {
    id: "commits",
    files: "commits.bin",
    marker: "magic `SPKCMTS\\0` and version 1 in its header; flag bits added compatibly",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

/// The change log.
pub const CHANGE_LOG: FileKind = FileKind {
    id: "changelog",
    files: "changelog segments and index",
    marker: "magics `SPKCHGL\\0` and `SPKCHGI\\0` with `FORMAT` in their headers",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

/// Commit messages and digests.
pub const ANNOTATIONS: FileKind = FileKind {
    id: "annotations",
    files: "annotations.bin",
    marker: "magic `SPKANNO\\0` with `FORMAT` in its header",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

/// The quality record of write-time validation, and its backfilled entries.
pub const VALIDATION_RECORD: FileKind = FileKind {
    id: "validation-record",
    files: "validation-log-shacl.jsonl, validation-log-shex.jsonl, validation-backfill-shacl.jsonl and validation-backfill-shex.jsonl",
    marker: "`format` in the header line",
    class: Class::Primary,
    writes: crate::guard::quality::FORMAT,
    reads: &[crate::guard::quality::FORMAT],
};

/// Digest bindings at the source retention boundary.
pub const CURRENT_SOURCES: FileKind = FileKind {
    id: "source-current",
    files: "source-current.json",
    marker: "`format` of the provenance checkpoint",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

/// A source load's provenance beside its annotated data commit.
pub const SOURCE_MANIFEST: FileKind = FileKind {
    id: "source-manifest",
    files: "source-manifests/COMMIT.json",
    marker: "`format` of the load-manifest document",
    class: Class::Primary,
    writes: 1,
    reads: &[1],
};

/// A branch generation's link to the logs it inherits, with its base overlay.
pub const LINK: FileKind = FileKind {
    id: "link",
    files: "gen-*/link.json and gen-*/base.delta",
    marker: "`format` of link.json: 1, or 2 with a base overlay",
    class: Class::Primary,
    writes: 2,
    reads: &[1, 2],
};

/// The server catalog: the datasets a data directory serves.
pub const CATALOG: FileKind = FileKind {
    id: "catalog",
    files: "config.json of the data directory",
    marker: "`format`, absent meaning 1. Format 2 records persistent dataset UUIDs; format 3 adds swap revisions",
    class: Class::Primary,
    writes: 3,
    reads: &[1, 2, 3],
};

/// The full-text index.
pub const TEXT: FileKind = FileKind {
    id: "text",
    files: "text/ (Tantivy), text.json and text.pending.json",
    marker: "`FORMAT` of the index metadata; another format is rebuilt on open",
    class: Class::Derived,
    writes: 2,
    reads: &[2],
};

/// The vector index.
pub const VECTOR: FileKind = FileKind {
    id: "vector",
    files: "vector.json and the vector index files",
    marker: "`formatVersion` of vector.json and the `SPKVEC` file version",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// The kept projections of the vector indexes (spec U11). A version this build does not
/// read is left in place until the next projection of its index replaces it.
pub const VECTOR_PROJECTION: FileKind = FileKind {
    id: "vector-projection",
    files: "gen-NNNN/vectors/INDEX.METHOD.spkp",
    marker: "the u32 after the `SPKPROJ` magic; another version is ignored and the projection computed again",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// The spatial index.
pub const GEO: FileKind = FileKind {
    id: "geo",
    files: "geo.json and the spatial index files",
    marker: "`formatVersion` of geo.json, its literals version 2, and the `SPKGEO` file version",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// The typing of the head that a ShEx write guard keeps between runs.
pub const VALIDATION_TYPING: FileKind = FileKind {
    id: "validation-typing",
    files: "validation-typing.bin",
    marker: "the u32 after the `SPXTYP01` magic; another version is discarded and the typing rebuilt",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// The checkpoints of incremental views (spec F13 §8.4). Version 1 holds a circuit
/// without a fixed-point operator and version 2 one with the fixed-point state of spec
/// F13 §4.3, and a circuit writes the lowest version that holds its state. A version this
/// build does not read is left in place and the view is built again from the data.
pub const VIEW_STATE: FileKind = FileKind {
    id: "view-state",
    files: "views/NAME/BRANCH/state-COMMIT.bin",
    marker: "the u32 after the `SPKVIEW` magic; another version is ignored and the view rebuilt",
    class: Class::Derived,
    writes: 2,
    reads: &[1, 2],
};

/// The checkpoints of the internal circuits that server code attaches (spec F13 §3.6).
/// Version 1 holds a circuit without annotations and version 2 one that keeps the
/// provenance annotations of spec F13 §5. Versions 3 and 4 hold the same with the
/// fixed-point state of spec F13 §4.3. A circuit writes the lowest version that holds its
/// state. A version this build does not read is left in place and the circuit is built
/// again from the data.
pub const INTERNAL_CIRCUIT_STATE: FileKind = FileKind {
    id: "internal-circuit-state",
    files: "circuits/ID/BRANCH/state-COMMIT.bin",
    marker: "the u32 after the `SPKCIRC` magic; another version is ignored and the circuit rebuilt",
    class: Class::Derived,
    writes: 4,
    reads: &[1, 2, 3, 4],
};

/// The prewarm list of `serve --prewarm` (spec X07 §7): the block parts and file pages a
/// dataset used, which the next start reads again. A version this build does not read is
/// refused with a warning, and the start goes on without a prewarm until the next run
/// records a list of its own.
pub const PREWARM: FileKind = FileKind {
    id: "prewarm",
    files: "prewarm.json",
    marker: "`version` of prewarm.json; another version is refused and no prewarm runs",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// The disk tier of the cache of remote SERVICE results (spec G10, roadmap item 38):
/// one file per entry under a dataset's `service-cache/`, named by the SHA-256 of the
/// entry's key. A file of another version is not read and is evicted like any other, so
/// the entries of a newer release are a miss here.
pub const SERVICE_CACHE: FileKind = FileKind {
    id: "service-cache",
    files: "service-cache/*.svc",
    marker: "the u32 after the `SPKSVC` magic; another version is a cache miss",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// Disposable reasoning cache. A refused file leaves only assertions available.
pub const DERIVED_LAYER: FileKind = FileKind {
    id: "derived-layer",
    files: "derived-*.bin",
    marker: "the version digit in the SPKDRV1 magic",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// Optional grounded proofs for incremental materialization. A reader rebuilds
/// the witnesses from the closure when it cannot use this file.
pub const REASONING_WITNESSES: FileKind = FileKind {
    id: "reasoning-witnesses",
    files: "reasoning-witnesses.bin",
    marker: "the little-endian u32 after the SPKPROOF magic",
    class: Class::Derived,
    writes: 1,
    reads: &[1],
};

/// The persisted kept OWL classification of a dataset or branch (spec F24, roadmap item 1495):
/// one file per `(assertions, el_only)` slot under `kept-classification/` in the store's
/// directory, pinned to the dataset, branch, generation, commit and input scope. A file of
/// a version this build does not read is refused with [`Error::Unsupported`] and left
/// untouched.
pub const KEPT_CLASSIFICATION: FileKind = FileKind {
    id: "kept-classification",
    files: "kept-classification/*.bin",
    marker: "the u32 after the `SPKCLSF\\0` magic; another version is refused and left untouched",
    class: Class::Derived,
    writes: 2,
    reads: &[1, 2],
};

/// The spill files of cursor operators that outgrow their memory budget. Only the
/// process that wrote a file reads it, and a start removes what dead processes left.
pub const SPILL: FileKind = FileKind {
    id: "spill",
    files: "the spill files under `--spill-dir` and their SPARKLES-SPILL marker",
    marker: "the u16 after the `SPKSPL01` magic; another version is refused",
    class: Class::Derived,
    writes: 2,
    reads: &[2],
};

/// A repository holds versioned manifests and blobs. Standalone compressed
/// RDF archives have no repository marker.
pub const BACKUP_REPOSITORY_MARKER: &str = "sparkles-repo.json";

/// The layout marker of a backup repository.
pub const BACKUP_LAYOUT: FileKind = FileKind {
    id: "backup-layout",
    files: "sparkles-repo.json of a backup repository",
    marker: "`format`; default repositories still write 1",
    class: Class::Archive,
    writes: 2,
    reads: &[1, 2],
};

/// The blobs of a backup repository.
pub const BACKUP_BLOB: FileKind = FileKind {
    id: "backup-blob",
    files: "blobs of a backup repository",
    marker: "magic `SPKB` and a format byte",
    class: Class::Archive,
    writes: 1,
    reads: &[1],
};

/// The key slots of an encrypted backup repository. Format 2 binds the slot's metadata
/// into its wrap. Format 3 also names the repository's scheme and can wrap to a
/// recipient's public key. Format 4 is the form of every slot of a write-only repository,
/// and a recipient's slot then also holds the public key. Ordinary repositories still
/// write format 3. Format 1, which bound only the repository, epoch and slot id, is a
/// pre-release form that follows the same window as databases.
pub const BACKUP_SLOTS: FileKind = FileKind {
    id: "backup-slots",
    files: "key slots of an encrypted backup repository",
    marker: "`format` of each slot",
    class: Class::Archive,
    writes: 4,
    reads: &[2, 3, 4],
};

/// The wrapped data key in the header of a write-only repository's blobs.
pub const BACKUP_DATA_KEYS: FileKind = FileKind {
    id: "backup-data-keys",
    files: "blobs of a write-only backup repository",
    marker: "byte 7 of the blob",
    class: Class::Archive,
    writes: 1,
    reads: &[1],
};

/// The recipient and identity files of a recovery key pair for encrypted repositories.
/// Operators keep them outside every database and repository.
pub const BACKUP_RECIPIENTS: FileKind = FileKind {
    id: "backup-recipients",
    files: "recipient and identity files for encrypted backup repositories",
    marker: "first word, `sparkles-recipient/1` or `sparkles-identity/1`",
    class: Class::Archive,
    writes: 1,
    reads: &[1],
};

/// The catalog's source store, whose entries can all be fetched again. Its object
/// manifests and access records carry a `format` of their own.
pub const SOURCE_STORE: FileKind = FileKind {
    id: "source-store",
    files: ".source-store/ of the server data directory",
    marker: "`sparkles-source-store N` in .source-store/FORMAT; another version refuses source loads and is left untouched",
    class: Class::Derived,
    writes: 2,
    reads: &[2],
};

/// Outer framing for backup manifests whose JSON exceeds 16 MiB.
/// Requires an SPKM v1 reader in addition to the inner dataset or run
/// reader. At most 32 pages of 4 MiB are allowed, with a 192 MiB stored
/// limit including envelopes. Smaller manifests keep their legacy encoding.
pub const BACKUP_MANIFEST_PAGES: FileKind = FileKind {
    id: "backup-manifest-pages",
    files: "paged dataset and run manifests",
    marker: "magic `SPKM` and a format byte",
    class: Class::Archive,
    writes: 1,
    reads: &[1],
};

/// The manifest of a backup, which records the index format of the backed-up
/// generation (`indexFormat`, read with [`INDEX`]) and the release that wrote it.
pub const BACKUP_MANIFEST: FileKind = FileKind {
    id: "backup-manifest",
    files: "backup manifests",
    marker: "`format`, with `indexFormat`, `server.version` and the features in `requires`",
    class: Class::Archive,
    // format 2 is a branch backup of a hierarchical branch name, `git/<remote>/<ref>`,
    // which older releases refuse by its version before they read the name
    writes: 2,
    reads: &[1, 2],
};

/// A complete multi-dataset or whole-server run, with embedded dataset manifests.
pub const BACKUP_RUN: FileKind = FileKind {
    id: "sparkles-backup-run",
    files: "multi-dataset and server backup manifests",
    marker: "`kind`, `format` and required features of the run and each member",
    class: Class::Archive,
    writes: 3,
    reads: &[3],
};

/// Operator requirements stored beside a repository registration.
pub const BACKUP_STORAGE: FileKind = FileKind {
    id: "backup-storage",
    files: "*.storage.json",
    marker: "`format`",
    class: Class::Config,
    writes: 1,
    reads: &[1],
};

/// The nested definition entries of a backup manifest: a `files` entry whose path is
/// a managed definition, such as `views/NAME/view.json`, and whose `definition` member
/// names its kind and the version of the definition file. A manifest with such entries
/// lists `definitions` in its `requires`. Older readers refuse the entry's path, and this
/// build refuses an unknown required kind, an unknown feature and a newer file version.
pub const BACKUP_DEFINITION: FileKind = FileKind {
    id: "backup-definition",
    files: "definition entries of backup manifests (`views/NAME/view.json`)",
    marker: "`definition.format` of the entry, the version of the definition file",
    class: Class::Archive,
    writes: 3,
    reads: &[1, 3],
};

/// The features a backup manifest may require in `requires`, which this build reads.
/// A manifest that requires another feature is refused before anything is written.
pub const BACKUP_MANIFEST_FEATURES: &[&str] = &[
    "blob-generation/1",
    "dataset-config/1",
    "definitions",
    "evidence-configuration-history/1",
    "evidence-configuration-history/2",
    "control/1",
    "fastcdc-2016/1",
    "retained-history/1",
    "delta-runs/1",
    #[cfg(feature = "text")]
    "snapshot-text/1",
];

/// A kind of dataset-managed definition that backups and clones carry beside the data,
/// at `DIR/NAME/FILE` under the dataset root. The file is the registered settings file
/// `file`, whose version member is the definition's format.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionKind {
    /// The kind's name in a manifest's `definition.kind`.
    pub id: &'static str,
    /// The directory under the dataset root that holds one directory per definition.
    pub dir: &'static str,
    /// The definition file inside each definition's directory.
    pub file: &'static str,
    /// The newest version written for a definition that runs.
    pub writes: u32,
    /// The version of a paused definition: the file with a `paused` member, which
    /// releases that do not know pauses refuse.
    pub paused: u32,
}

impl DefinitionKind {
    /// Captures carry running definitions. The legacy pause version is never valid here.
    pub fn running_format(&self, format: u32) -> bool {
        format == self.writes
            || (self.id == "view" && format == crate::view_contract::views::FORMAT)
    }

    /// The relative path of definition `name`.
    pub fn path(&self, name: &str) -> String {
        format!("{}/{name}/{}", self.dir, self.file)
    }

    /// The definition's name when `path` is exactly `DIR/NAME/FILE` with a valid name
    /// (letters, digits, `_` and `-`, starting with a letter or digit, at most 64).
    pub fn name_of<'a>(&self, path: &'a str) -> Option<&'a str> {
        let rest = path.strip_prefix(self.dir)?.strip_prefix('/')?;
        let name = rest.strip_suffix(self.file)?.strip_suffix('/')?;
        crate::stored::valid_name(name).then_some(name)
    }

    /// The newest version this build reads, from the settings registry.
    pub fn format(&self) -> u32 {
        registered(self.file).writes
    }
}

/// The definition kinds this build captures and restores. Analysis definitions (F22)
/// and report configurations (C22b) are added here when they exist.
pub const DEFINITIONS: &[DefinitionKind] = &[
    DefinitionKind {
        id: "view",
        dir: "views",
        file: "view.json",
        writes: 3,
        paused: 2,
    },
    DefinitionKind {
        id: "merge-request",
        dir: "merge-requests",
        file: "merge-request.json",
        writes: 1,
        paused: 1,
    },
];

/// The largest definition file that is defined, captured and restored.
pub const MAX_DEFINITION_BYTES: u64 = 1 << 20;

/// The largest settings file, such as `dashboards.json`, that a clone copies. Whoever
/// writes such a file keeps it within this size, so that the dataset can be cloned.
pub const MAX_SETTINGS_BYTES: u64 = 64 << 20;

/// The definition kind named `id`.
pub fn definition_kind(id: &str) -> Option<&'static DefinitionKind> {
    DEFINITIONS.iter().find(|k| k.id == id)
}

/// Checked offline migration state, including the originating old sibling.
pub const MIGRATION_STATE: FileKind = FileKind {
    id: "migration-state",
    files: ".migrate-checked at the database or migration-copy root",
    marker: "JSON `format`, with `mode` and `oldDirectory`; bare legacy modes are refused",
    class: Class::Config,
    writes: 1,
    reads: &[1],
};

/// Staged in-place restore swap state stored inside the replaced predecessor directory.
pub const RESTORE_SWAP_MARKER: FileKind = FileKind {
    id: "restore-swap-marker",
    files: "databases/.replaced-NAME-TASK/.restore-swap.json",
    marker: "JSON `format`, naming the dataset, predecessor and restored identities and swap revisions",
    class: Class::Config,
    writes: 1,
    reads: &[1],
};

/// The family prefix of a sealed server runtime secret, including unknown versions.
pub const SEALED_SECRET_FAMILY: &str = "sparkles-sealed-secret/";
/// The exact existing v1 writer prefix, checked against [`RUNTIME_SECRETS`].
pub const SEALED_SECRET_PREFIX: &str = "sparkles-sealed-secret/1 ";

/// Server runtime-secret files. Version 0 means raw plaintext at the server wrapper,
/// never an authenticated `/0` envelope.
pub const RUNTIME_SECRETS: FileKind = FileKind {
    id: "runtime-secrets",
    files: "secrets/NAME in the server data directory",
    marker: "raw plaintext 0, or `sparkles-sealed-secret/1 ` for sealed values",
    class: Class::Primary,
    writes: 1,
    reads: &[0, 1],
};

/// The existing raw generated key, parsed and permission-checked by the server.
pub const SECRETS_KEY: FileKind = FileKind {
    id: "secrets-key",
    files: "secrets.key in the server data directory",
    marker: "unversioned opaque key material",
    class: Class::Primary,
    writes: 0,
    reads: &[0],
};

/// Check the envelope version without authenticating its body. Raw plaintext is 0
/// for the server wrapper; an encrypted `/0` envelope is never supported.
pub fn secret_version(stored: &[u8]) -> Result<u32> {
    let Some(body) = stored.strip_prefix(SEALED_SECRET_FAMILY.as_bytes()) else {
        return Ok(0);
    };
    let malformed = || Error::Corrupt("malformed runtime secret envelope version".into());
    let end = body.iter().position(|b| *b == b' ').ok_or_else(malformed)?;
    let field = &body[..end];
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return Err(malformed());
    }
    let version: u32 = std::str::from_utf8(field)
        .map_err(|_| malformed())?
        .parse()
        .map_err(|_| malformed())?;
    if version != RUNTIME_SECRETS.writes {
        return Err(Error::Unsupported(format!(
            "runtime secret envelope version {version} is not supported; this build reads sealed version {}",
            RUNTIME_SECRETS.writes
        )));
    }
    if !stored.starts_with(SEALED_SECRET_PREFIX.as_bytes()) {
        return Err(malformed());
    }
    Ok(version)
}

/// Every file kind except the settings files, which [`SETTINGS`] lists.
pub const KINDS: &[&FileKind] = &[
    &DATASET,
    &INDEX,
    &SEGMENT_CODEC,
    &VOCAB_INDEX,
    &VOCAB_IDS,
    &TIER_RECEIPT,
    &SEGMENT_CACHE,
    &VOCAB_FSST,
    &NUMERIC_COLUMN,
    &PATTERNS,
    &REIFIERS,
    &PLANNER_STATISTICS,
    &CHARACTERISTIC_SETS,
    &DELTA_VOCAB,
    &WAL,
    &CONTROL_LOG,
    &CONTROL_CHECKPOINT,
    &GENERATION_COMMIT,
    &CONFIGURATION_GENERATION,
    &CONFIGURATION_COVERAGE,
    &CONFIGURATION_ORIGIN,
    &COMMITS,
    &CHANGE_LOG,
    &ANNOTATIONS,
    &SOURCE_MANIFEST,
    &CURRENT_SOURCES,
    &SOURCE_STORE,
    &LINK,
    &CATALOG,
    &MIGRATION_STATE,
    &RESTORE_SWAP_MARKER,
    &RUNTIME_SECRETS,
    &SECRETS_KEY,
    &TEXT,
    &VECTOR,
    &VECTOR_PROJECTION,
    &GEO,
    &VALIDATION_TYPING,
    &VALIDATION_RECORD,
    &VIEW_STATE,
    &INTERNAL_CIRCUIT_STATE,
    &PREWARM,
    &SERVICE_CACHE,
    &DERIVED_LAYER,
    &KEPT_CLASSIFICATION,
    &REASONING_WITNESSES,
    &SPILL,
    &BACKUP_LAYOUT,
    &BACKUP_BLOB,
    &BACKUP_SLOTS,
    &BACKUP_DATA_KEYS,
    &BACKUP_RECIPIENTS,
    &BACKUP_MANIFEST,
    &BACKUP_MANIFEST_PAGES,
    &BACKUP_RUN,
    &BACKUP_STORAGE,
    &BACKUP_DEFINITION,
];

/// The kind named `id`.
pub fn kind(id: &str) -> Option<&'static FileKind> {
    KINDS.iter().copied().find(|k| k.id == id)
}

// ------------------------------------------------------------------- settings ------

/// Where a settings file lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// A dataset's directory.
    Dataset,
    /// The data directory, next to the catalog's config.json.
    Server,
}

/// A settings or state file, with the member that holds its version and the version
/// this build writes into it.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsFile {
    pub name: &'static str,
    pub scope: Scope,
    /// The member that holds the version. Most files use `format`. Some older files
    /// named theirs after the file, such as `reasoningFormat`.
    pub member: &'static str,
    /// The version this build writes. A file reads every version from 1 up to this one,
    /// and an absent member is 1.
    pub writes: u32,
}

const fn ds(name: &'static str, writes: u32) -> SettingsFile {
    SettingsFile {
        name,
        scope: Scope::Dataset,
        member: "format",
        writes,
    }
}

const fn server(name: &'static str, writes: u32) -> SettingsFile {
    SettingsFile {
        name,
        scope: Scope::Server,
        member: "format",
        writes,
    }
}

const fn named(f: SettingsFile, member: &'static str) -> SettingsFile {
    SettingsFile {
        name: f.name,
        scope: f.scope,
        member,
        writes: f.writes,
    }
}

/// Every settings and state file that carries a version member, by name. A new
/// settings file is registered here and read and written with [`settings_from_slice`]
/// and [`settings_to_vec`], or, when its type declares the member itself, checked with
/// [`check_settings`]. Files that cannot carry a member are in [`UNMARKED_SETTINGS`].
pub const SETTINGS: &[SettingsFile] = &[
    // a dataset's directory
    ds("describe.json", 2),
    ds("aggregate-errors.json", 1),
    ds("service-cache.json", 1),
    ds("compaction.json", 1),
    ds(crate::store::INDEX_SETTINGS_FILE, 1),
    ds("quota.json", 1),
    ds("changelog.json", 1),
    ds("history.json", 3),
    ds("branches.json", 9),
    ds("branch.json", 2),
    ds("queries.json", crate::stored::FORMAT),
    ds("mappings.json", 1),
    ds("algo.json", 2),
    ds("validation.json", 4),
    ds("validation-status.json", 1),
    ds("text.json", 1),
    ds("text.pending.json", 1),
    ds("text.snapshot.json", 1),
    ds("reasoning-imports.json", 2),
    named(ds("reasoning.json", 4), "reasoningFormat"),
    named(ds("query-reasoning.json", 2), "queryReasoningFormat"),
    named(ds("rdfs.json", 1), "rdfsFormat"),
    named(ds("origin.json", 1), "originFormat"),
    ds("graphql.json", 3),
    ds("cypher.json", 1),
    named(ds("restore.json", 1), "restoreFormat"),
    ds("assistant.json", 1),
    ds("memory.json", 5),
    ds("ingest.json", 1),
    // the first line, whose format is that of the lines after it
    ds("settings-log.jsonl", 1),
    ds("asks.json", 3),
    ds("query-suggestions.json", 1),
    ds("maintenance.json", 1),
    ds("review.json", 1),
    // format 2 holds named report configurations (spec C22b)
    ds("graphrag.json", 2),
    ds("temporal.json", 1),
    ds("paths.json", 1),
    ds("forms.json", 1),
    ds("gate.json", 1),
    // when a failing backup repository is reported for the dataset (spec C21)
    ds("backup.json", 1),
    // Git ref sync remotes and webhooks (`sparkles-runtime`'s `git_sync`, F25 Phase 3)
    named(ds("git-sync.json", 1), "formatVersion"),
    // the import map of the ontology editor (spec U12, import resolution)
    ds("ontology-imports.json", 1),
    // the automatic classification of the ontology (spec F24, item 589)
    ds("ontology-classify.json", 1),
    // the managed-graph registry and its owners' settings (see `crate::managed`)
    ds("managed.json", crate::managed::FORMAT),
    ds("evidence.json", 1),
    ds("jobs.json", crate::jobs::FORMAT),
    // the output graphs of `graph` views (see `crate::view_contract::graphs`)
    ds(
        crate::view_contract::graphs::FILE,
        crate::view_contract::graphs::FORMAT,
    ),
    // the mirrored catalog source (spec C30, phase 3B)
    ds(crate::mirror::FILE, crate::mirror::FORMAT),
    // durable source holds (see `crate::holds`): format 2 adds cross-dataset `forDatasetId`
    ds(crate::holds::FILE, crate::holds::FORMAT),
    // replication role, followers, holds and crash-safe promotion marker (spec F10):
    // format 2 adds settings-bearing `pendingBatch.settingsEntries`
    ds(
        crate::replication::REPLICATION_FILE,
        crate::replication::REPLICATION_FORMAT_MIXED_INTENT,
    ),
    // Format 2 pauses legacy views. Format 3 carries its own optional pause.
    ds("view.json", 3),
    ds("merge-request.json", 1),
    // version 4 names the report configuration it is of (spec C22b)
    named(ds("graphrag/state.json", 4), "version"),
    // version 2 divides the day by report configuration (spec C22b)
    named(ds("graphrag/ledger.json", 2), "version"),
    // the data directory
    server("config.json", 3),
    server("delete.json", 4),
    // format 2 adds `enabled`, which an older build would not enforce
    server("models.json", 2),
    // the outbound kill switch, and the source registries (`sparkles-runtime`'s `settings`)
    server("outbound.json", 1),
    server("registries.json", 1),
    server("notifications.json", 1),
    server("notifications-state.json", 1),
    // watches on entities and their matched commits (`sparkles-runtime`'s `watches`):
    // format 2 adds owners of kind `cert`, and format 3 the scope `inferred`, the mail
    // of the owner's own commits and matches made under triple protections
    server("watches.json", 3),
    // governed vocabularies and change requests (`sparkles-runtime`'s `governance`):
    // format 2 adds `pendingForgets` and slot-bound merge intents (`targetBound`)
    server("governance.json", 2),
    server("connections.json", 1),
    // tokens and sessions of client certificates are format 2. `sparkles-runtime`'s
    // `auth::store` reads and writes both files.
    server("tokens.json", 2),
    server("sessions.json", 2),
    server("device-grants.json", 1),
    named(server("repositories.json", 1), "version"),
    server("policies.json", 1),
    server("policy-state.json", 1),
    server("runs.json", 1),
    // the resource catalog (spec C30, format 2 adds versionIri and snapshot pins for C32)
    server("resources.json", 4),
    // who sees and changes the catalog (spec C30, phase 3B)
    server("source-grants.json", 1),
    // what upstream served last, and the check schedules (spec C30, phase 3B)
    server("source-state.json", 1),
    server(".key-epoch.json", 1),
];

/// Dataset settings files that are read when they are readable and ignored with a warning
/// otherwise. A newer version of one of them never refuses a dataset.
pub const INFORMATIONAL_SETTINGS: &[&str] = &["origin.json", "restore.json"];

/// Whether `name` is one of the [`INFORMATIONAL_SETTINGS`].
pub fn informational(name: &str) -> bool {
    INFORMATIONAL_SETTINGS.contains(&name)
}

/// Dataset settings files that a newer version does not refuse at open: the
/// managed-graph registry and its owners' settings. A registry this build cannot
/// enforce keeps the dataset readable and refuses every write instead (see
/// [`crate::managed`]).
pub const WRITE_FENCED_SETTINGS: &[&str] = &[
    "managed.json",
    "evidence.json",
    "jobs.json",
    crate::view_contract::graphs::FILE,
    crate::mirror::FILE,
];

/// Dataset settings files that refuse the open only when they are of a newer version.
/// Any other damage keeps the dataset open and makes the file's owner fail closed:
/// `holds.json` then keeps every past state (see [`crate::holds`]).
pub const RETENTION_FENCED_SETTINGS: &[&str] = &["holds.json"];

/// Unpublished branch scratch that existing startup recovery removes by name.
pub(crate) fn transient_branch_directory(name: &str) -> bool {
    name.starts_with(".create-") || name.ends_with(".deleting")
}

/// The name prefix of a staged load's build directory, in the dataset directory for the
/// main branch and in `branches/` for the others. The open that holds the dataset's lock
/// reclaims the ones a crash left (see `store::staged_load::reclaim_stages`).
pub(crate) const LOAD_STAGE_PREFIX: &str = ".load-stage-";

/// Whether `name` has the form of a staged load's build directory, which branch recovery
/// leaves to the staged load's own reclamation.
pub(crate) fn load_stage_directory(name: &str) -> bool {
    name.starts_with(LOAD_STAGE_PREFIX)
}

/// Whether `name` in `branches/` is unpublished scratch rather than a branch: a branch
/// creation or deletion in progress ([`transient_branch_directory`]) or a staged load's
/// build ([`load_stage_directory`]). The format walk, configuration validation and
/// configuration activation all skip these by this one test, and none of them removes
/// anything.
pub(crate) fn unpublished_branch_directory(name: &str) -> bool {
    transient_branch_directory(name) || load_stage_directory(name)
}

/// Physical branch directories, including retained branches, without unpublished
/// scratch. Startup and migration use the same enumeration and transient classification
/// as branch recovery. Directory and entry errors are never silently skipped.
#[doc(hidden)]
pub fn branch_directories(root: &std::path::Path) -> Result<Vec<std::path::PathBuf>> {
    let entries = match std::fs::read_dir(root.join("branches")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut branches = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() && !unpublished_branch_directory(&name) {
            branches.push(entry.path());
        }
    }
    branches.sort();
    Ok(branches)
}

/// Read-only compatibility preflight before a root open changes dataset metadata.
/// Branch dataset files may be absent, in which case they inherit the root's identity.
pub(crate) fn check_dataset_tree(root: &std::path::Path) -> Result<()> {
    crate::commit::check_dataset_compatibility(root)?;
    check_primary_settings(root)?;
    check_configuration_versions(root)?;
    for branch in branch_directories(root)? {
        crate::commit::check_dataset_compatibility(&branch).map_err(|e| match e {
            Error::Unsupported(message) => {
                Error::Unsupported(format!("{}: {message}", branch.display()))
            }
            e => e,
        })?;
        check_primary_settings(&branch)?;
        check_configuration_versions(&branch)?;
    }
    Ok(())
}

/// Every reason this build refuses the dataset directory `dir` because of a settings
/// file (the registered files of [`Scope::Dataset`] other than the informational ones).
/// A file that does not exist is skipped. History also uses its full typed reader so
/// that supported corruption refuses before startup writers. Other files that are not
/// JSON are left to their own readers. An unreadable version names the directory and
/// keeps its error variant.
pub fn dataset_dir_refusals(dir: &std::path::Path) -> Vec<Error> {
    settings_refusals(dir, true)
}

fn settings_refusals(dir: &std::path::Path, include_indexes: bool) -> Vec<Error> {
    let mut out = Vec::new();
    let mut history_refused = false;
    for s in SETTINGS.iter().filter(|s| {
        s.scope == Scope::Dataset
            && (include_indexes || !matches!(s.name, "text.json" | "text.pending.json"))
            && !informational(s.name)
            && !WRITE_FENCED_SETTINGS.contains(&s.name)
    }) {
        let limit = RETENTION_FENCED_SETTINGS
            .contains(&s.name)
            .then_some(crate::holds::MAX_FILE_BYTES)
            .or_else(|| {
                BOUNDED_SETTINGS
                    .iter()
                    .find(|(name, _)| *name == s.name)
                    .map(|(_, limit)| *limit)
            });
        let fenced = limit.is_some();
        // a bounded file's own reader limits its size and refuses a file that is not
        // regular, and so does this check
        let read = if let Some(limit) = limit {
            read_bounded(&dir.join(s.name), limit)
        } else {
            std::fs::read(dir.join(s.name)).map(Some)
        };
        let bytes = match read {
            Ok(Some(b)) => b,
            Ok(None) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) if fenced => continue,
            Err(e) => {
                out.push(Error::Io(e));
                continue;
            }
        };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let refused = out.len();
        let checked = check_settings(s.name, &v).and_then(|found| {
            let configuration_history = (s.name == "branch.json" && found >= 2)
                || (s.name == "history.json"
                    && (found == 2
                        || (found == 3
                            && v.get("snapshots")
                                .and_then(serde_json::Value::as_array)
                                .is_some_and(|pins| {
                                    pins.iter().any(|pin| {
                                        pin.get("configuration").is_some_and(|v| !v.is_null())
                                    })
                                }))));
            if configuration_history && let Some(reader) = recorded_configuration_reader(dir) {
                admit_configuration_version(reader, s.name, found)?;
            }
            Ok(found)
        });
        match checked {
            Ok(_) => {}
            Err(Error::Unsupported(m)) if fenced => {
                out.push(Error::Unsupported(format!("{}: {m}", dir.display())))
            }
            Err(_) if fenced => {}
            Err(Error::Unsupported(m)) => {
                out.push(Error::Unsupported(format!("{}: {m}", dir.display())))
            }
            Err(Error::Corrupt(m)) => out.push(Error::Corrupt(format!("{}: {m}", dir.display()))),
            Err(e) => out.push(e),
        }
        history_refused |= s.name == "history.json" && out.len() > refused;
    }
    // History also goes through its full pure typed reader, so that supported
    // corruption refuses before startup writers. The version and its admission
    // against the recorded reader are checked above first, and a refusal there
    // stands alone.
    if !history_refused && let Err(error) = crate::history::preflight_file(dir) {
        out.push(match error {
            Error::Unsupported(message) => {
                Error::Unsupported(format!("{}: {message}", dir.display()))
            }
            Error::Corrupt(message) => Error::Corrupt(format!("{}: {message}", dir.display())),
            error => error,
        });
    }
    if let Err(error) = crate::store::source_manifests::Current::open(dir, u64::MAX) {
        out.push(error);
    }
    // Check any staged prefix recovery sidecar in this root or branch directory before
    // any startup writer (WAL repair, catalog open, or scratch cleanup) runs.
    if let Err(error) = crate::store::preflight_staged_prefixes(dir) {
        out.push(match error {
            Error::Unsupported(message) => {
                Error::Unsupported(format!("{}: {message}", dir.display()))
            }
            Error::Corrupt(message) => Error::Corrupt(format!("{}: {message}", dir.display())),
            error => error,
        });
    }
    out
}

/// Settings files whose owner reads at most this many bytes. The preflight reads them
/// the same way, so a large or special file there cannot stall or exhaust it.
const BOUNDED_SETTINGS: &[(&str, u64)] = &[("git-sync.json", GIT_SYNC_MAX_BYTES as u64)];

/// The same ceiling applies to Git sync edits, store preflight and backups.
pub const GIT_SYNC_MAX_BYTES: usize = 1 << 20;

/// Git sync has no unversioned legacy representation. Check the envelope
/// before archiving it or returning it to the operator for review.
pub fn check_git_sync_backup(bytes: &[u8]) -> Result<()> {
    if bytes.len() > GIT_SYNC_MAX_BYTES {
        return Err(Error::Invalid(
            "git-sync.json exceeds the size limit".into(),
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| Error::Corrupt("invalid git-sync.json".into()))?;
    if !value["formatVersion"].is_u64() || value.get("remotes").is_some_and(|v| !v.is_object()) {
        return Err(Error::Corrupt(
            "git-sync.json requires an integer formatVersion and remotes must be a map".into(),
        ));
    }
    check_settings("git-sync.json", &value)?;
    Ok(())
}

/// At most `limit` bytes of the regular file at `path`, or `None` when it is larger. The
/// file is opened without blocking, so a FIFO or a device there is an error and not a
/// wait.
pub(crate) fn read_bounded(path: &std::path::Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let read_limit = limit.checked_add(1).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "file read limit overflow")
    })?;
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK);
    }
    let file = open.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let mut bytes = Vec::new();
    file.take(read_limit).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// `Ok` when no settings file of the dataset directory `dir` refuses it, else the first
/// of [`dataset_dir_refusals`], preferring one about a newer version.
pub fn check_dataset_dir(dir: &std::path::Path) -> Result<()> {
    check_refusals(dataset_dir_refusals(dir))
}

// Opening checks the two live full-text settings in their typed readers instead.
// A newer format disables that index, while migration and replication validation
// still report every incompatible setting.
pub(crate) fn check_primary_settings(dir: &std::path::Path) -> Result<()> {
    check_refusals(settings_refusals(dir, false))
}

fn check_refusals(mut all: Vec<Error>) -> Result<()> {
    match all.iter().position(|e| matches!(e, Error::Unsupported(_))) {
        Some(i) => Err(all.swap_remove(i)),
        None if all.is_empty() => Ok(()),
        None => Err(all.swap_remove(0)),
    }
}

/// Settings and state files without a version member, each with the reason. A breaking
/// change to one of them moves it to a new file name, which older releases do not read.
pub const UNMARKED_SETTINGS: &[(&str, &str)] = &[
    (
        "prefixes.json",
        "a map from prefix to IRI, in which any member name is a legal prefix",
    ),
    ("prefixes-removed.json", "an array of prefix names"),
    ("verify.json", "a map keyed by repository and backup name"),
    (
        "validation-schema.json",
        "a ShExJ document, whose format the ShEx specification defines",
    ),
    (
        "reasoning-generalized.json",
        "a cache that is rebuilt when it does not parse or does not match",
    ),
    (
        "rename.json",
        "a rename intent that the next start finishes, never kept across releases",
    ),
];

/// The registered settings file `name` (a path's file name).
pub fn settings_file(name: &str) -> Option<&'static SettingsFile> {
    SETTINGS.iter().find(|s| s.name == name)
}

fn registered(name: &str) -> &'static SettingsFile {
    match settings_file(name) {
        Some(s) => s,
        None => {
            debug_assert!(false, "{name} is not in formats::SETTINGS");
            const UNKNOWN: SettingsFile = server("unregistered", 1);
            &UNKNOWN
        }
    }
}

fn settings_max_format(s: &SettingsFile, v: &serde_json::Value) -> u32 {
    if s.name != "validation.json" {
        return s.writes;
    }
    if v.get("guards").is_some() {
        return 4;
    }
    if v.get("language").and_then(serde_json::Value::as_str) == Some("shex") {
        if let Some(schema) = v.get("schema")
            && schema
                .get("graphs")
                .is_some_and(serde_json::Value::is_array)
            && ["file", "inline"]
                .into_iter()
                .any(|key| schema.get(key).is_some_and(serde_json::Value::is_string))
        {
            return 4;
        }
        return 3;
    }
    2
}

/// The version a settings file's content is stamped with. It is the highest version
/// this build writes, except that a file whose content an older release reads keeps
/// that older version, so only a file that uses a newer feature is refused by older
/// releases. `memory.json` is format 2 when it holds `scratchBranches` with `ttl` only,
/// format 3 when `scratchBranches` holds `maxPerPrincipal` or `notifyBefore`, format 4
/// when it holds `redaction`, and format 5 when any agent policy sets `sparqlUpdates`.
/// `watches.json` is format 3 when a watch has the scope `inferred`, mails its owner's
/// own commits or holds a match made under triple protections, and otherwise format 2
/// when a client certificate owns one of them.
/// `queries.json` is format 4 when a kept version is a GraphQL definition, and otherwise
/// format 3. The GraphQL catalog chooses the format of `graphql.json` itself.
/// `graphrag.json` is format 2 when it holds named configurations, and `models.json` when
/// it holds `enabled`.
fn settings_stamp_format(s: &SettingsFile, v: &serde_json::Value) -> u32 {
    if s.name == "queries.json" {
        let graphql = |entries: &serde_json::Value| {
            entries.as_object().is_some_and(|entries| {
                entries.values().any(|entry| {
                    entry["versions"].as_array().is_some_and(|versions| {
                        versions
                            .iter()
                            .any(|version| version["definition"]["language"] == "graphql")
                    })
                })
            })
        };
        let private = v["private"]
            .as_object()
            .is_some_and(|owners| owners.values().any(graphql));
        return if graphql(&v["queries"]) || private {
            4
        } else {
            3
        };
    }
    if s.name == "reasoning.json" && v.get("storage").is_none() && v.get("equality").is_none() {
        return 3;
    }
    if s.name == "memory.json" {
        let has_sparql_updates = v
            .get("agents")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|agents| {
                agents.values().any(|policy| {
                    policy
                        .get("sparqlUpdates")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|mode| mode != "immediate")
                })
            });
        if has_sparql_updates {
            return 5;
        }
        if v.get("redaction").is_some() {
            return 4;
        }
        let Some(sb) = v.get("scratchBranches") else {
            return 1;
        };
        if sb.get("maxPerPrincipal").is_none() && sb.get("notifyBefore").is_none() {
            return 2;
        }
        return 3;
    }
    if s.name == "models.json" {
        return if v.get("enabled").is_some() { 2 } else { 1 };
    }
    if s.name == "graphrag.json" {
        let named = ["configurations", "defaultConfiguration"]
            .iter()
            .any(|m| v.get(m).is_some_and(|x| !x.is_null()));
        return if named { 2 } else { 1 };
    }
    if s.name == "governance.json" {
        let has_pending_forgets = v
            .get("pendingForgets")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_target_bound = v
            .get("requests")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|reqs| {
                reqs.iter().any(|r| {
                    r.get("merging")
                        .and_then(|m| m.get("targetBound"))
                        .and_then(serde_json::Value::as_bool)
                        == Some(true)
                })
            });
        return if has_pending_forgets || has_target_bound {
            2
        } else {
            1
        };
    }
    if s.name == "watches.json" {
        let watches = v
            .get("watches")
            .and_then(serde_json::Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mails_own = |w: &serde_json::Value| {
            w.get("mailOwn").and_then(serde_json::Value::as_bool) == Some(true)
        };
        let protected = |w: &serde_json::Value| {
            w.get("matches")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|ms| ms.iter().any(|m| m.get("view").is_some()))
        };
        let inferred = |w: &serde_json::Value| w.get("scope").is_some_and(|s| s == "inferred");
        if watches
            .iter()
            .any(|w| inferred(w) || mails_own(w) || protected(w))
        {
            return 3;
        }
        let has_cert_owner = watches
            .iter()
            .any(|w| w.pointer("/owner/kind").is_some_and(|k| k == "cert"));
        return if has_cert_owner { 2 } else { 1 };
    }
    settings_max_format(s, v)
}

/// Refuse `version` of `what` in a dataset that records `recorded_reader` unless
/// that is the reader of configuration history. Only activation writes the
/// versions that need it (logs 2, generation `commit.json` 2, `managed.json` 3
/// and `managed.json` 4 with `configurationHistory`, `history.json` 2 and
/// `branch.json` 2), and it raises the dataset reader first.
/// A dataset that records an older reader holds none of them, so one there is a
/// newer file that this dataset does not admit, refused as a newer release's is.
/// Callers pass the reader they already read, and bounded readers do not call it.
pub(crate) fn admit_configuration_version(
    recorded_reader: u32,
    what: &str,
    version: u32,
) -> Result<()> {
    let reader = crate::store::managed_history::READER;
    if recorded_reader < reader {
        return Err(Error::Unsupported(format!(
            "{what} has version {version}, which a dataset records only with configuration \
             history (reader {reader}); this dataset records reader {recorded_reader}"
        )));
    }
    Ok(())
}

/// Refuse `version` of `what`, a format only a store with a control keyspace writes (log
/// version 3), in a dataset that records a reader below the one that enabling the
/// keyspace raises it to (spec C26 §7).
pub(crate) fn admit_control_version(recorded_reader: u32, what: &str, version: u32) -> Result<()> {
    let reader = crate::jobs::READER;
    if recorded_reader < reader {
        return Err(Error::Unsupported(format!(
            "{what} has version {version}, which a dataset records only with a control \
             keyspace (reader {reader}); this dataset records reader {recorded_reader}"
        )));
    }
    Ok(())
}

/// The reader that the dataset in `dir` records, when it has a `dataset.json`.
fn recorded_configuration_reader(dir: &std::path::Path) -> Option<u32> {
    crate::commit::dataset_reader_requirements(dir)
        .ok()
        .flatten()
        .map(|readers| readers.configuration)
}

/// Refuse the generations of the store in `dir` that hold a log or `commit.json`
/// version that its recorded reader does not admit (see
/// [`admit_configuration_version`]), and any version that this build does not read.
/// Open and reidentification check this before they read or change a generation. Reading
/// the version takes a log's first record and a generation's small `commit.json`, as open
/// reads them.
pub(crate) fn check_configuration_versions(dir: &std::path::Path) -> Result<()> {
    use std::io::Read;
    let readers = crate::commit::dataset_reader_requirements(dir)?;
    check_origin_version(dir, readers.as_ref().map(|readers| readers.configuration))?;
    // An activated dataset admits every version that this build reads. A directory without
    // a dataset file, such as an older branch, records no reader to compare with.
    let admits = readers.filter(|r| r.configuration < crate::store::managed_history::READER);
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name
            .strip_prefix("gen-")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        // open follows a symlinked generation, so this check follows it too
        match std::fs::metadata(entry.path()) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
        let generation = entry.path();
        let wal = generation.join("wal.log");
        let mut header = [0u8; crate::store::WAL_REC];
        match std::fs::File::open(&wal) {
            Ok(file) => {
                let mut read = 0;
                let mut file = file.take(header.len() as u64);
                loop {
                    match file.read(&mut header[read..])? {
                        0 => break,
                        n => read += n,
                    }
                }
                // A log without a header record is refused as its reader refuses it. A
                // first record that a crash cut short or left as zeros is an empty log.
                if crate::store::wal::is_headerless(&header[..read]) {
                    let what = wal.display().to_string();
                    WAL.check(&what, crate::store::wal::HEADERLESS_VERSION, None)?;
                }
                if read >= 12 && header[..8] == crate::store::wal::MAGIC {
                    let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
                    // A torn header may end in zeros, and its log is empty. A complete one
                    // that records version 0 is refused like any other unknown version.
                    let torn = version == 0 && read < header.len();
                    if version != crate::store::wal::PLAIN_VERSION && !torn {
                        let what = wal.display().to_string();
                        WAL.check(&what, version, None)?;
                        match &admits {
                            Some(r) if version == WAL_CONTROL_VERSION => {
                                admit_control_version(r.minimum, &what, version)?;
                            }
                            Some(r) => {
                                admit_configuration_version(r.configuration, &what, version)?;
                            }
                            None => {}
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let commit = generation.join("commit.json");
        match read_bounded(&commit, crate::store::managed_history::MAX_BYTES as u64) {
            Ok(Some(bytes)) => {
                if let Some(format) = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|value| value.get("format").and_then(serde_json::Value::as_u64))
                    && format != 1
                {
                    let version = u32::try_from(format).unwrap_or(u32::MAX);
                    let what = commit.display().to_string();
                    GENERATION_COMMIT.check(&what, version, None)?;
                    if let Some(r) = &admits {
                        admit_configuration_version(r.configuration, &what, version)?;
                    }
                }
            }
            // its own reader reports a missing, oversized or unreadable file
            Ok(None) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Refuse an `evidence-history/origin.json` with an unknown format version or a
/// format 2 origin in a dataset whose recorded reader is below
/// [`crate::commit::IMPORTED_DESTINATION_READER`].
fn check_origin_version(dir: &std::path::Path, reader: Option<u32>) -> Result<()> {
    let origin = dir.join("evidence-history").join("origin.json");
    match read_bounded(&origin, crate::store::managed_history::MAX_BYTES as u64) {
        Ok(Some(bytes)) => {
            if let Some(format) = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|value| value.get("format").and_then(serde_json::Value::as_u64))
            {
                if !matches!(format, 1 | 2) {
                    return Err(Error::Unsupported(format!(
                        "{} has format {format}; this codec reads 1 and 2",
                        origin.display()
                    )));
                }
                if format == 2
                    && let Some(recorded) = reader
                    && recorded < crate::commit::IMPORTED_DESTINATION_READER
                {
                    return Err(Error::Unsupported(format!(
                        "{} has format 2, which requires dataset reader {}; this dataset records reader {recorded}",
                        origin.display(),
                        crate::commit::IMPORTED_DESTINATION_READER
                    )));
                }
            }
        }
        Ok(None) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// The version of a settings file's JSON object, from its member: absent is 1. A
/// version newer than this build writes is refused, since the file may mean something
/// this build would misread.
pub fn check_settings(name: &str, v: &serde_json::Value) -> Result<u32> {
    let s = registered(name);
    let member = s.member;
    let found = match v.get(member) {
        None | Some(serde_json::Value::Null) => 1,
        Some(f) => f
            .as_u64()
            .and_then(|f| u32::try_from(f).ok())
            .filter(|&f| f >= 1)
            .ok_or_else(|| Error::Corrupt(format!("{name}: {member} {f} is not a version")))?,
    };
    let max = settings_max_format(s, v);
    if found > max {
        return Err(Error::Unsupported(format!(
            "{name} has {member} {found}; Sparkles {SPARKLES_VERSION} reads {member} up to {max}. It was written by a newer release"
        )));
    }
    Ok(found)
}

/// Set the version member of a settings file's JSON object to the version this build
/// writes. A value that is not an object is left as it is.
pub fn stamp_settings(name: &str, v: &mut serde_json::Value) {
    let s = registered(name);
    let format = settings_stamp_format(s, v);
    if let Some(o) = v.as_object_mut() {
        o.insert(s.member.into(), format.into());
    }
}

/// Serialize `value` as the settings file `name`: pretty JSON with its version member.
pub fn settings_to_vec<T: Serialize + ?Sized>(name: &str, value: &T) -> Result<Vec<u8>> {
    let mut v = serde_json::to_value(value).map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
    stamp_settings(name, &mut v);
    serde_json::to_vec_pretty(&v).map_err(|e| Error::Invalid(format!("{name}: {e}")))
}

/// [`settings_to_vec`] with the version member set to `format`, for a file whose content
/// needs an older version than the one this build writes at most. A release that reads
/// only that older version can then still read the file. `format` runs from 1 up to the
/// version this build writes.
pub fn settings_to_vec_at<T: Serialize + ?Sized>(
    name: &str,
    value: &T,
    format: u32,
) -> Result<Vec<u8>> {
    let s = registered(name);
    let mut v = serde_json::to_value(value).map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
    let max = settings_max_format(s, &v);
    if format < 1 || format > max {
        return Err(Error::Invalid(format!(
            "{name}: cannot write {} {format}; this build writes 1 to {max}",
            s.member
        )));
    }
    if let Some(o) = v.as_object_mut() {
        o.insert(s.member.into(), format.into());
    }
    serde_json::to_vec_pretty(&v).map_err(|e| Error::Invalid(format!("{name}: {e}")))
}

/// Read the settings file `name` from its bytes: check its `format` with
/// [`check_settings`], then deserialize it without that member, so a type that denies
/// unknown members reads it too. Returns the value and the format found.
pub fn settings_from_slice_with_format<T: DeserializeOwned>(
    name: &str,
    bytes: &[u8],
) -> Result<(T, u32)> {
    let mut v: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| Error::Corrupt(format!("{name}: {e}")))?;
    let found = check_settings(name, &v)?;
    if let Some(o) = v.as_object_mut() {
        o.remove(registered(name).member);
    }
    let t = serde_json::from_value(v).map_err(|e| Error::Corrupt(format!("{name}: {e}")))?;
    Ok((t, found))
}

/// [`settings_from_slice_with_format`] without the format.
pub fn settings_from_slice<T: DeserializeOwned>(name: &str, bytes: &[u8]) -> Result<T> {
    settings_from_slice_with_format(name, bytes).map(|(t, _)| t)
}

/// The registry as JSON, for `GET /$/server` and `sparkles migrate --check`.
pub fn report() -> serde_json::Value {
    serde_json::json!({
        "sparkles": SPARKLES_VERSION,
        "kinds": KINDS,
        "settings": SETTINGS,
        "definitions": DEFINITIONS,
        "backupManifestFeatures": BACKUP_MANIFEST_FEATURES,
        "unmarkedSettings": UNMARKED_SETTINGS
            .iter()
            .map(|(name, reason)| serde_json::json!({"name": name, "reason": reason}))
            .collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn configuration_versions_are_admitted_only_by_the_configuration_reader() {
        for reader in [1, 5, 6, 7] {
            assert!(matches!(
                admit_configuration_version(reader, "wal", 2),
                Err(Error::Unsupported(_))
            ));
        }
        admit_configuration_version(8, "wal", 2).unwrap();
    }

    use super::*;

    /// Astra r2 10: the preflight reads `git-sync.json` as its owner does, so a FIFO
    /// does not block the open and an oversized file is not read whole.
    #[cfg(unix)]
    #[test]
    fn git_sync_config_is_read_bounded_and_regular() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("git-sync.json");
        nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        let d = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(dataset_dir_refusals(&d).len());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(20))
                .expect("a FIFO does not block the preflight"),
            0
        );
        std::fs::remove_file(&path).unwrap();
        // a newer version past the size limit is left to the owner's reader
        let mut big = br#"{"formatVersion": 99, "pad": ""#.to_vec();
        big.resize(2 << 20, b'x');
        big.extend_from_slice(br#""}"#);
        std::fs::write(&path, &big).unwrap();
        assert!(dataset_dir_refusals(dir.path()).is_empty());
        std::fs::write(&path, br#"{"formatVersion": 99}"#).unwrap();
        assert!(!dataset_dir_refusals(dir.path()).is_empty());
    }

    #[test]
    fn runtime_secret_reader_windows_are_registered() {
        let secrets = kind("runtime-secrets").expect("runtime secret files must be registered");
        assert_eq!(secrets.writes, 1);
        assert_eq!(secrets.reads, [0, 1]);
        assert_eq!(secrets.class, Class::Primary);
        let key = kind("secrets-key").expect("opaque generated keys must be registered");
        assert_eq!(key.writes, 0);
        assert_eq!(key.reads, [0]);
        assert_eq!(key.class, Class::Primary);
        assert!(settings_file("secrets.key").is_none());
        assert_eq!(
            SEALED_SECRET_PREFIX,
            format!("{SEALED_SECRET_FAMILY}{} ", secrets.writes)
        );
        assert_eq!(secret_version(b"legacy plaintext").unwrap(), 0);
        assert_eq!(secret_version(SEALED_SECRET_PREFIX.as_bytes()).unwrap(), 1);
        for version in ["0", "2", "x", "4294967296", "", "+1", "01"] {
            let bytes = format!("{SEALED_SECRET_FAMILY}{version} body");
            assert!(secret_version(bytes.as_bytes()).is_err());
        }
    }

    /// The module constants agree with the table.
    #[test]
    fn the_table_matches_the_modules() {
        assert_eq!(INDEX.writes, crate::builder::FORMAT_VERSION);
        assert!(INDEX.reads(crate::builder::FORMAT_VERSION));
        assert_eq!(DELTA_VOCAB.writes, crate::vocab::delta::VERSION);
        assert_eq!(PATTERNS.writes, crate::patterns::VERSION);
        assert_eq!(REIFIERS.writes, crate::reifiers::VERSION);
        assert_eq!(
            PLANNER_STATISTICS.writes,
            crate::builder::correlations::VERSION
        );
        assert!(PLANNER_STATISTICS.reads(crate::builder::correlations::VERSION));
        assert_eq!(VOCAB_FSST.writes, crate::vocab::fsst::VERSION);
        assert_eq!(DATASET.writes, crate::commit::DATASET_READER);
        assert_eq!(
            *DATASET.reads.last().unwrap(),
            crate::commit::DATASET_READER
        );
        assert_eq!(
            *DATASET.reads.first().unwrap(),
            crate::commit::OLDEST_DATASET_READER
        );
        assert_eq!(crate::commit::DATASET_FORMAT, 2);
        assert_eq!(VECTOR.writes, crate::vector::config::FORMAT_VERSION);
        assert_eq!(
            VECTOR_PROJECTION.writes,
            crate::vector::projection_file::FILE_VERSION
        );
        assert_eq!(GEO.writes, crate::geo::config::FORMAT_VERSION);
        assert_eq!(SPILL.writes, u32::from(crate::spill::FORMAT_VERSION));
        assert_eq!(VIEW_STATE.writes, crate::view_contract::persist::FORMAT);
        assert_eq!(VIEW_STATE.reads, crate::view_contract::persist::FORMATS);
        assert_eq!(PREWARM.writes, crate::store::prewarm::VERSION);
        let sources = kind("source-store").expect("the source store must be registered");
        assert_eq!((sources.writes, sources.reads), (2, &[2][..]));
        let kept = kind("kept-classification").expect("kept-classification must be registered");
        assert_eq!(kept.writes, 2);
        assert_eq!(kept.reads, [1, 2]);
        assert_eq!(kept.class, Class::Derived);
        for version in [1, 2] {
            kept.check("kept-classification/terminology-default.bin", version, None)
                .unwrap();
        }
        assert!(matches!(
            kept.check("kept-classification/terminology-default.bin", 3, None),
            Err(Error::Unsupported(ref msg)) if msg.contains("newer release")
        ));
        assert_eq!(
            INTERNAL_CIRCUIT_STATE.writes,
            crate::view_contract::persist::INTERNAL_FORMAT
        );
        assert_eq!(
            INTERNAL_CIRCUIT_STATE.reads,
            crate::view_contract::persist::INTERNAL_FORMATS
        );
        assert_eq!(
            crate::view_contract::views::EXTENDED_FORMAT,
            settings_file(crate::view_contract::views::FILE)
                .unwrap()
                .writes
        );
        assert_eq!(
            crate::stored::FORMAT,
            settings_file(crate::stored::FILE).unwrap().writes
        );
        for d in DEFINITIONS {
            assert!(
                settings_file(d.file).is_some(),
                "{} is not registered",
                d.file
            );
            assert!(BACKUP_DEFINITION.reads(d.writes), "{}", d.id);
        }
        let v = definition_kind("view").unwrap();
        assert_eq!(v.writes, crate::view_contract::views::EXTENDED_FORMAT);
        assert_eq!(v.paused, crate::view_contract::views::PAUSED_FORMAT);
        assert_eq!(v.format(), crate::view_contract::views::EXTENDED_FORMAT);
        let view = definition_kind("view").unwrap();
        assert_eq!(view.path("sizes"), "views/sizes/view.json");
        assert_eq!(view.name_of("views/sizes/view.json"), Some("sizes"));
        for bad in [
            "views/../view.json",
            "views/a/b/view.json",
            "views//view.json",
            "views/.x/view.json",
            "views/a/view.json/",
            "/views/a/view.json",
            "views/a/paused.json",
        ] {
            assert_eq!(view.name_of(bad), None, "{bad}");
        }
        for k in KINDS {
            assert!(k.reads(k.writes), "{} does not read what it writes", k.id);
            assert!(k.reads.is_sorted(), "{}", k.id);
        }
        let mut names: Vec<&str> = SETTINGS.iter().map(|s| s.name).collect();
        names.extend(UNMARKED_SETTINGS.iter().map(|(n, _)| *n));
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n, "a settings file is listed twice");
    }

    #[test]
    fn refusals_say_what_to_do() {
        let e = INDEX.refuse("gen-0003", 8, Some("0.4.0")).to_string();
        assert!(
            e.contains("index version 8, written by Sparkles 0.4.0"),
            "{e}"
        );
        assert!(e.contains("newer release"), "{e}");
        let e = INDEX.refuse("gen-0003", 4, Some("0.1.0")).to_string();
        assert!(
            e.contains("sparkles dump") && e.contains("Sparkles 0.1.0"),
            "{e}"
        );
        assert_eq!(WAL.readable(), "1, 2 and 3");
        assert_eq!(list(&[0, 1, 2]), "0, 1 and 2");
    }

    #[test]
    fn validation_formats_are_language_specific() {
        use serde_json::json;
        assert_eq!(settings_file("validation.json").unwrap().writes, 4);
        for language in [None, Some("shacl"), Some("shex")] {
            let mut value = json!({});
            if let Some(language) = language {
                value["language"] = language.into();
            }
            stamp_settings("validation.json", &mut value);
            assert_eq!(
                value["format"],
                if language == Some("shex") { 3 } else { 2 }
            );
            assert!(check_settings("validation.json", &value).is_ok());
            assert_eq!(
                settings_to_vec_at("validation.json", &value, 3).is_ok(),
                language == Some("shex")
            );
            for format in [1, 2, 3, 4] {
                let mut value = json!({"format": format});
                if let Some(language) = language {
                    value["language"] = language.into();
                }
                let accepted = format <= if language == Some("shex") { 3 } else { 2 };
                let result = check_settings("validation.json", &value);
                assert_eq!(result.is_ok(), accepted, "{value}: {result:?}");
                if !accepted {
                    assert!(matches!(result, Err(Error::Unsupported(_))));
                }
            }
        }
    }

    #[test]
    fn validation_format_four_is_reserved_for_composition() {
        use serde_json::json;
        for mut cfg in [
            json!({"guards": [{"language": "shacl"}, {"language": "shex"}]}),
            json!({"language": "shex", "schema": {"graphs": ["urn:schema"], "file": "validation-schema.json"}}),
        ] {
            stamp_settings("validation.json", &mut cfg);
            assert_eq!(cfg["format"], 4);
            assert!(check_settings("validation.json", &cfg).is_ok());
            cfg["format"] = json!(5);
            assert!(matches!(
                check_settings("validation.json", &cfg),
                Err(Error::Unsupported(_))
            ));
        }
    }

    #[test]
    fn memory_format_two_needs_scratch_branches() {
        use serde_json::json;
        assert_eq!(settings_file("memory.json").unwrap().writes, 5);
        let mut plain = json!({"agentGraphs": ["urn:x:a/*"]});
        stamp_settings("memory.json", &mut plain);
        assert_eq!(plain["format"], 1, "older releases keep reading it");
        let mut scratch = json!({"scratchBranches": {"ttl": "24h"}});
        stamp_settings("memory.json", &mut scratch);
        assert_eq!(scratch["format"], 2);
        let b = settings_to_vec("memory.json", &json!({"scratchBranches": {"ttl": "1d"}})).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["format"], 2);
        assert!(check_settings("memory.json", &v).is_ok());
        let e = check_settings("memory.json", &json!({"format": 6})).unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e}");
    }

    #[test]
    fn memory_format_three_needs_scratch_limits_or_warnings() {
        use serde_json::json;
        for sb in [
            json!({"maxPerPrincipal": 3}),
            json!({"notifyBefore": "6h"}),
            json!({"ttl": "1d", "maxPerPrincipal": 3, "notifyBefore": "6h"}),
        ] {
            let mut v = json!({"scratchBranches": sb});
            stamp_settings("memory.json", &mut v);
            assert_eq!(v["format"], 3, "{v}");
            assert!(check_settings("memory.json", &v).is_ok());
        }
        // item 57's member alone stays readable by the release that reads format 2
        let mut v = json!({"scratchBranches": {"ttl": "1d"}});
        stamp_settings("memory.json", &mut v);
        assert_eq!(v["format"], 2);
    }

    #[test]
    fn memory_format_four_needs_redaction() {
        use serde_json::json;
        let mut v = json!({"redaction": {"serverIngest": "refuse"}});
        stamp_settings("memory.json", &mut v);
        assert_eq!(v["format"], 4, "{v}");
        assert!(check_settings("memory.json", &v).is_ok());
    }

    #[test]
    fn memory_format_five_needs_sparql_updates_review() {
        use serde_json::json;
        let mut immediate = json!({"agents": {"a": {"sparqlUpdates": "immediate"}}});
        stamp_settings("memory.json", &mut immediate);
        assert_eq!(immediate["format"], 1, "{immediate}");
        let mut review = json!({"agents": {"a": {"sparqlUpdates": "review"}}});
        stamp_settings("memory.json", &mut review);
        assert_eq!(review["format"], 5, "{review}");
        assert!(check_settings("memory.json", &review).is_ok());
    }

    #[test]
    fn graphrag_format_two_needs_named_configurations() {
        use serde_json::json;
        let mut single = json!({"enabled": true, "principal": "p"});
        stamp_settings("graphrag.json", &mut single);
        assert_eq!(single["format"], 1, "older releases keep reading it");
        let mut named = json!({"defaultConfiguration": "a", "configurations": {"a": {}}});
        stamp_settings("graphrag.json", &mut named);
        assert_eq!(named["format"], 2);
        assert!(check_settings("graphrag.json", &named).is_ok());
        let e = check_settings("graphrag.json", &json!({"format": 3})).unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)), "{e}");
    }

    #[test]
    fn governance_format_two_needs_pending_forgets_or_target_bound_intent() {
        use serde_json::json;
        assert_eq!(settings_file("governance.json").unwrap().writes, 2);

        // Plain format-1 bodies keep format 1 so older releases still read them.
        let mut plain = json!({
            "vocabularies": [],
            "requests": [{
                "id": "r1",
                "merging": { "head": 1, "by": "user:a", "at": "2026-01-01T00:00:00.000Z", "target": 0 }
            }]
        });
        stamp_settings("governance.json", &mut plain);
        assert_eq!(plain["format"], 1, "{plain}");
        assert!(check_settings("governance.json", &plain).is_ok());

        // Non-empty pendingForgets requires format 2.
        let mut with_journal = json!({
            "vocabularies": [],
            "requests": [],
            "pendingForgets": [{ "dataset": "ds", "datasetId": "00000000-0000-0000-0000-000000000001" }]
        });
        stamp_settings("governance.json", &mut with_journal);
        assert_eq!(with_journal["format"], 2, "{with_journal}");
        assert!(check_settings("governance.json", &with_journal).is_ok());

        // A slot-bound merge intent (targetBound: true) requires format 2.
        let mut with_bound = json!({
            "vocabularies": [],
            "requests": [{
                "id": "r1",
                "merging": {
                    "head": 1,
                    "by": "user:a",
                    "at": "2026-01-01T00:00:00.000Z",
                    "target": 0,
                    "targetBound": true
                }
            }]
        });
        stamp_settings("governance.json", &mut with_bound);
        assert_eq!(with_bound["format"], 2, "{with_bound}");
        assert!(check_settings("governance.json", &with_bound).is_ok());

        // Newer versions are refused cleanly as Unsupported.
        let err = check_settings("governance.json", &json!({"format": 3})).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
    }

    #[test]
    fn settings_formats() {
        let name = "describe.json";
        let b = settings_to_vec(name, &serde_json::json!({"a": 1})).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["format"], 2);
        // absent is 1
        let (v, f): (serde_json::Value, u32) =
            settings_from_slice_with_format(name, br#"{"a": 1}"#).unwrap();
        assert_eq!((v["a"].as_u64(), f), (Some(1), 1));
        // the member is removed before deserializing
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct Strict {
            a: u32,
        }
        settings_from_slice::<Strict>(name, &b).unwrap();
        // newer is refused
        let e = settings_from_slice::<serde_json::Value>(name, br#"{"format": 9}"#)
            .unwrap_err()
            .to_string();
        assert!(e.contains("format 9") && e.contains("newer release"), "{e}");
        assert!(settings_from_slice::<serde_json::Value>(name, br#"{"format": "x"}"#).is_err());
    }
}

#[cfg(test)]
mod algo_catalog_registry_tests {
    use super::*;
    #[test]
    fn algo_catalog_writer_is_registered_once() {
        let name = crate::algo::catalog::FILE;
        let entries: Vec<_> = SETTINGS.iter().filter(|s| s.name == name).collect();
        assert_eq!(
            entries.len(),
            1,
            "the catalog must have exactly one registry entry"
        );
        assert_eq!(entries[0].writes, crate::algo::catalog::FORMAT);
        assert_eq!(entries[0].scope, Scope::Dataset);
        let inventory = report();
        let entries: Vec<_> = inventory["settings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["name"] == name)
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["writes"], 2);
    }

    #[test]
    fn catalog_and_restore_swap_marker_formats_are_registered() {
        let catalog = kind("catalog").expect("catalog format must be registered");
        assert_eq!(catalog.writes, 3);
        assert_eq!(catalog.reads, &[1, 2, 3]);
        assert_eq!(settings_file("config.json").unwrap().writes, 3);

        let marker =
            kind("restore-swap-marker").expect("restore swap marker format must be registered");
        assert_eq!(marker.writes, 1);
        assert_eq!(marker.reads, &[1]);
        assert_eq!(marker.class, Class::Config);

        let inventory = report();
        let kinds = inventory["kinds"].as_array().unwrap();
        assert!(kinds.iter().any(|k| k["id"] == "restore-swap-marker"));
        assert!(
            kinds
                .iter()
                .any(|k| k["id"] == "catalog" && k["writes"] == 3)
        );
    }
}

#[cfg(test)]
mod history_refusal_nonmutation_tests {
    use crate::{
        Error,
        store::{Store, StoreOptions},
    };
    use std::{
        collections::BTreeMap,
        path::{Path, PathBuf},
    };

    fn metadata_files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let kind = entry.file_type().unwrap();
                let path = entry.path();
                if kind.is_dir() {
                    visit(root, &path, out);
                } else {
                    assert!(kind.is_file(), "fixture contains an unexpected non-file");
                    if entry.file_name() != "sparkles.lock" {
                        out.insert(
                            path.strip_prefix(root).unwrap().to_path_buf(),
                            std::fs::read(path).unwrap(),
                        );
                    }
                }
            }
        }
        let mut files = BTreeMap::new();
        visit(root, root, &mut files);
        files
    }

    /// Activate configuration history on a closed persistent store. Only an
    /// activated dataset admits `history.json` format 2 (C25, "The newer file
    /// versions are written only after activation").
    fn activate(root: &Path) {
        let preparation =
            crate::access::Preparation::new(crate::task::Control::none(), 64 << 20).unwrap();
        crate::migrate::activate_configuration_history(root, false, &preparation).unwrap();
    }

    /// Remove `writtenBy`, so that a write-open by this build would rewrite
    /// `dataset.json` and a refusal can show that nothing was written.
    fn unstamp_writer(root: &Path) {
        let path = root.join("dataset.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("writtenBy");
        std::fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    }

    fn refused_without_writes(root: &Path) -> Error {
        let before = metadata_files(root);
        let error = match Store::open(root, StoreOptions::default()) {
            Err(error) => error,
            Ok(_) => panic!("the open must refuse"),
        };
        assert_eq!(
            metadata_files(root),
            before,
            "a refused open must not mutate any metadata file"
        );
        error
    }

    #[test]
    fn supported_corrupt_history_refuses_before_any_metadata_writer() {
        assert_eq!(super::settings_file("history.json").unwrap().writes, 3);
        // An activated dataset admits format 2, so a malformed one is corruption.
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("db");
        drop(Store::open(&root, StoreOptions::default()).unwrap());
        activate(&root);
        let original_id = crate::commit::read_dataset_file(&root).unwrap().unwrap();
        unstamp_writer(&root);
        std::fs::write(root.join("history.json"), br#"{"format":2}"#).unwrap();
        let error = refused_without_writes(&root);
        assert!(
            matches!(error, Error::Corrupt(_)),
            "current malformed history is corruption: {error}"
        );
        assert_eq!(
            crate::commit::read_dataset_file(&root).unwrap(),
            Some(original_id),
            "real dataset identity is unchanged"
        );
    }

    #[test]
    fn format_two_history_in_an_older_reader_dataset_is_a_newer_file() {
        // C25: "One of these versions in a dataset that records an older reader
        // is refused as a newer release's file."
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("db");
        drop(Store::open(&root, StoreOptions::default()).unwrap());
        old_stamp(&root);
        std::fs::write(root.join("history.json"), br#"{"format":2}"#).unwrap();
        let error = refused_without_writes(&root);
        assert!(matches!(error, Error::Unsupported(_)), "{error}");
    }

    fn write_valid_history(root: &Path, identity: uuid::Uuid, current: bool) {
        let mut pins = BTreeMap::new();
        if current {
            pins.insert(
                "kept".into(),
                crate::history::Pin {
                    seq: 0,
                    created_ms: 0,
                    note: None,
                    expires_ms: None,
                    warm: false,
                    configuration: Some(crate::history::PinnedConfiguration::legacy()),
                    text_index: None,
                    text_bytes: 0,
                },
            );
        }
        crate::history::write_file(
            root,
            identity,
            &pins,
            Default::default(),
            &[],
            Default::default(),
        )
        .unwrap();
    }

    fn old_stamp(root: &Path) {
        let path = root.join("dataset.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["minimumReader"] = 1.into();
        value.as_object_mut().unwrap().remove("writtenBy");
        std::fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    }

    #[test]
    fn corrupt_current_history_in_root_active_and_retained_branches_is_read_only() {
        for place in ["root", "active", "retained"] {
            for fault in ["foreign-identity", "noncanonical"] {
                let directory = tempfile::tempdir().unwrap();
                let root = directory.path().join("db");
                let store = Store::open(&root, StoreOptions::default()).unwrap();
                let target = if place == "root" {
                    root.clone()
                } else {
                    let info = store.create_branch("bad", &Default::default()).unwrap();
                    if place == "retained" {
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
                    root.join("branches").join(info.id.to_string())
                };
                drop(store);
                assert!(
                    target.is_dir(),
                    "real active/retained physical branch must survive"
                );
                activate(&root);
                let identity = crate::commit::read_dataset_file(&target).unwrap().unwrap();
                write_valid_history(
                    &target,
                    if fault == "foreign-identity" {
                        uuid::Uuid::new_v4()
                    } else {
                        identity
                    },
                    true,
                );
                if fault == "noncanonical" {
                    let path = target.join("history.json");
                    let mut bytes = std::fs::read(&path).unwrap();
                    bytes.push(b' ');
                    std::fs::write(path, bytes).unwrap();
                }
                unstamp_writer(&root);
                let before = metadata_files(&root);
                let plan = crate::migrate::plan(&root).unwrap();
                assert!(
                    !plan.refused.is_empty(),
                    "migration must refuse {place}/{fault}"
                );
                assert_eq!(
                    metadata_files(&root),
                    before,
                    "read-only planner changed metadata"
                );
                let error = Store::open(&root, StoreOptions::default())
                    .err()
                    .expect("supported history corruption must refuse");
                assert!(
                    matches!(error, Error::Corrupt(_)),
                    "{place}/{fault}: {error}"
                );
                assert_eq!(
                    metadata_files(&root),
                    before,
                    "{place}/{fault}: refusal mutated metadata"
                );
            }
        }
    }

    #[test]
    fn future_history_refuses_before_required_fields_or_recorded_identity() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::write(
            root.join("history.json"),
            br#"{"format":4,"futureShape":true}"#,
        )
        .unwrap();
        let before = metadata_files(root);
        assert!(matches!(
            crate::history::preflight_file(root),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            super::check_dataset_dir(root),
            Err(Error::Unsupported(_))
        ));
        assert!(!crate::migrate::plan(root).unwrap().refused.is_empty());
        assert_eq!(metadata_files(root), before);
    }

    #[test]
    fn absent_history_keeps_the_new_path_and_refuses_the_pre_release_layout() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("db");
        std::fs::create_dir(&root).unwrap();
        crate::history::preflight_file(&root).unwrap();
        let store = Store::open(&root, StoreOptions::default()).unwrap();
        assert!(store.snapshot().is_empty());
        drop(store);
        assert!(!root.join("history.json").exists());
        let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
        std::fs::remove_file(root.join(current.trim()).join("commit.json")).unwrap();
        std::fs::remove_file(root.join("dataset.json")).unwrap();
        std::fs::remove_file(root.join("commits.bin")).unwrap();
        crate::history::preflight_file(&root).unwrap();
        // The first-release format cutoff (item 479) refuses a database without
        // dataset.json instead of upgrading it, and the refusal writes nothing.
        let before = metadata_files(&root);
        match Store::open(&root, StoreOptions::default()) {
            Err(Error::Unsupported(message)) => {
                assert!(message.contains("dataset.json is missing"), "{message}")
            }
            Err(other) => panic!("expected the pre-release refusal, got {other}"),
            Ok(_) => panic!("a database without dataset.json opened"),
        }
        assert_eq!(metadata_files(&root), before);
        assert!(!root.join("dataset.json").exists());
    }

    #[test]
    fn valid_current_history_uses_its_actual_identity_without_preflight_writes() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("db");
        drop(Store::open(&root, StoreOptions::default()).unwrap());
        activate(&root);
        let identity = crate::commit::read_dataset_file(&root).unwrap().unwrap();
        write_valid_history(&root, identity, true);
        let before = metadata_files(&root);
        crate::history::preflight_file(&root).unwrap();
        super::check_dataset_tree(&root).unwrap();
        assert!(crate::migrate::plan(&root).unwrap().refused.is_empty());
        assert_eq!(metadata_files(&root), before);
        let opened = Store::open(&root, StoreOptions::default()).unwrap();
        assert!(opened.snapshot().is_empty());
    }

    #[test]
    fn supported_history_requires_real_identity_without_inventing_legacy_uuid() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("db");
        drop(Store::open(&root, StoreOptions::default()).unwrap());
        let identity = crate::commit::read_dataset_file(&root).unwrap().unwrap();
        write_valid_history(&root, identity, false);
        std::fs::remove_file(root.join("dataset.json")).unwrap();
        let before = metadata_files(&root);
        assert!(matches!(
            crate::history::preflight_file(&root),
            Err(Error::Corrupt(_))
        ));
        assert!(!crate::migrate::plan(&root).unwrap().refused.is_empty());
        assert_eq!(metadata_files(&root), before);
    }
}
