//! Write-time ShEx validation: a [`CommitGuard`] that validates the post-state of every
//! commit against a schema and a query shape map, configured per dataset in
//! `<db>/validation.json` (format 3, `"language": "shex"`).
//!
//! The decisions are those of write-time SHACL validation (`sparkles_shacl::guard`):
//!
//! * `reject`: a commit that would leave a nonconformant association is not written
//!   (the store reports [`sparkles_core::Error::Rejected`]); enabling it requires the current
//!   data to conform;
//! * `warn`: the commit is written; its receipt carries the findings.
//!
//! With `baseline: "grandfather"`, `reject` may be enabled on data that does not
//! conform, and a write is judged by the nonconformant associations it introduces: those
//! of the state after it that the state before it did not have (matched by node and
//! shape, as a multiset).
//!
//! ShEx has no severities and no threshold: every nonconformant association blocks, and
//! counts as one violation of the summary. The schema is copied into the database when
//! the configuration is set, with its imports resolved then, so a write never fetches
//! anything; the shape map is expanded again on every validated state, so new focus
//! nodes are picked up.
//!
//! The schema may instead live in named graphs of the dataset, in ShExR
//! (`schema.graphs`). It is then read from the state being validated: a write that
//! changes one of those graphs is validated in full against the schema it leaves, and
//! rejected when that schema does not parse, check or define the shape map's labels.
//! The schema graphs are never part of the data graph.
//!
//! A write is not validated when it cannot change the result map: when it touches no
//! graph of the data graph, or when every quad it changes has a predicate that no triple
//! constraint and no `{FOCUS p …}` selector mentions (a neighbourhood holds only the arcs
//! of the predicates its shape mentions; a CLOSED shape reads every outgoing arc, so a
//! schema with one is always validated).
//!
//! The guard knows the exact counts of the head's result map (after a full validation,
//! kept up to date by every validated write and persisted in `validation-status.json`).
//! A write then validates only the associations whose result it can change (see
//! [`incremental`]), in the states before and after it, and moves the counts by the
//! difference. It validates in full when the state of the head is unknown, in strict
//! `reject` mode when the head does not conform, for bulk writes, for a map with a SPARQL
//! selector, and when incremental discovery reaches its node or edge limit.

use crate::ast::Schema;
use crate::engine::PairValues;
use crate::ir::PairKind;
use crate::resolve::Resolver;
use crate::typing::Verdict;
use crate::{
    CompiledSchema, NoImports, NodeSelector, ResultMap, SchemaFormat, ShapeMap, ValidateOptions,
};
use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sparkles_core::access::{Preparation, Reservation};
use sparkles_core::commit::{CommitInfo, CommitKind};
pub use sparkles_core::guard::config::BaselinePolicy;
use sparkles_core::guard::config::{
    Baseline, CONFIG_FILE, CheckRecord, Counters, DataGraphSel, StatusFile, sha256_hex,
    write_atomic,
};
use sparkles_core::guard::generic::{
    self, Before, CheckAction, EvalContext, ExactState, GenericCommitGuard, GuardCheck, GuardEngine,
};
use sparkles_core::guard::quality::{
    Collector, Group, Listed, QualityDelta, QualityLog, QualityResult, Totals, result_key,
};
use sparkles_core::guard::{
    Candidate, Changes, CommitGuard, GuardLanguage, GuardMode, GuardStatus, SettingsFiles,
    Severity, SeverityCounts, Strategy, ValidationSummary, WriteOptions,
};
use sparkles_core::id::Id;
use sparkles_core::store::{Snapshot, Store};
use sparkles_core::validation::DataGraph;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

pub use sparkles_core::guard::config::{SHEX_SCHEMA_SHEXC_FILE, SHEX_SCHEMA_SHEXJ_FILE};

/// The `format` of a ShEx `validation.json`.
pub const CONFIG_FORMAT: u32 = 3;
/// The configuration version that allows a schema in graphs and a copied file.
pub const COMPOSED_CONFIG_FORMAT: u32 = 4;

/// Largest file source or closed schema copy, before parsing or storing it.
pub const MAX_SCHEMA_BYTES: usize = 16 << 20;
const MAX_SCHEMA_GRAPH_TRIPLES: u64 = 100_000;

/// Write-time ShEx validation of one dataset (`validation.json`, format 3; format 2 is also read).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShexValidationConfig {
    #[serde(default = "current_format")]
    pub format: u32,
    /// `shex`
    pub language: GuardLanguage,
    pub mode: GuardMode,
    pub schema: SchemaSource,
    /// a query shape map, expanded on every validated state
    pub shape_map: MapSource,
    #[serde(default)]
    pub data_graph: DataGraphSel,
    #[serde(default)]
    pub include_inferences: bool,
    /// `strict` (the default) or `grandfather`: a write is judged by the nonconformant
    /// associations it introduces
    #[serde(default, skip_serializing_if = "BaselinePolicy::is_strict")]
    pub baseline: BaselinePolicy,
    #[serde(default = "ten")]
    pub timeout_seconds: f64,
    #[serde(default = "hundred")]
    pub report_limit: usize,
    /// record the results of every validated commit (the quality record, on by default)
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub record: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
}

fn current_format() -> u32 {
    CONFIG_FORMAT
}
fn ten() -> f64 {
    10.0
}
fn hundred() -> usize {
    100
}
fn yes() -> bool {
    true
}
fn is_yes(b: &bool) -> bool {
    *b
}

/// The schema: a file copied into the database (`validation-schema.shex`, or
/// `validation-schema.json` for ShExJ and for schemas whose imports were resolved and
/// merged when the configuration was set).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SchemaSource {
    /// the copied file, in the database directory (set when the configuration is set)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// the syntax: `shexc` or `shexj` (of the copied file); of `inline`, also `shexr`
    /// (Turtle). Default: sniffed (`{` → ShExJ, otherwise ShExC)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// the base IRI the schema's relative IRIs resolve against
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// the schema's prefixes, for the shape map, when the copy is ShExJ made from a
    /// schema that had them (ShExJ has none); set when the configuration is set
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prefixes: BTreeMap<String, String>,
    /// informational: where the schema came from, and the SHA-256 of its text as given
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// SHA-256 of the exact copied bytes, after imports and syntax conversion;
    /// required for copied schemas stored in configuration format 3
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_sha256: Option<String>,
    /// schema text given when setting the configuration (not stored in the file)
    #[serde(default, skip_serializing)]
    pub inline: Option<String>,
    /// named graphs of the dataset that hold the schema in ShExR, read from the state
    /// being validated (optionally alongside a copied file)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphs: Option<Vec<String>>,
}

/// A query shape map: compact syntax, or the JSON form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MapSource {
    Compact(String),
    Json(Vec<serde_json::Value>),
}

impl ShexValidationConfig {
    /// Check the fields (not the schema or the shape map).
    pub fn check(&self) -> Result<()> {
        if !(2..=COMPOSED_CONFIG_FORMAT).contains(&self.format) {
            bail!(
                "a ShEx configuration is validation.json format 2, 3 or {COMPOSED_CONFIG_FORMAT}, not {}",
                self.format
            );
        }
        if self.language != GuardLanguage::Shex {
            bail!("language must be \"shex\"");
        }
        if !(self.timeout_seconds.is_finite() && self.timeout_seconds > 0.0) {
            bail!("timeoutSeconds must be a positive number");
        }
        if !(1..=10_000).contains(&self.report_limit) {
            bail!("reportLimit must be between 1 and 10000");
        }
        self.data_graph.check()?;
        let s = &self.schema;
        if self.mode != GuardMode::Off
            && (s.file.is_some() && s.inline.is_some()
                || s.file.is_none() && s.inline.is_none() && s.graphs.is_none())
        {
            bail!(
                "schema: give an inline schema or its stored copy, ShExR graphs, or both a file source and graphs"
            );
        }
        if let Some(gs) = &s.graphs {
            if gs.is_empty() {
                bail!("schema.graphs: name at least one graph");
            }
            for g in gs {
                oxrdf::NamedNode::new(g.as_str()).with_context(|| format!("schema graph <{g}>"))?;
            }
            if let DataGraphSel::Graphs(ds) = &self.data_graph
                && let Some(g) = ds.iter().find(|g| gs.contains(g))
            {
                bail!("<{g}> is both a schema graph and a data graph");
            }
        }
        Ok(())
    }

    /// The named graphs that hold the schema (none for a copied schema).
    pub fn schema_graphs(&self) -> &[String] {
        self.schema.graphs.as_deref().unwrap_or(&[])
    }
}

/// `GET /$/validation/{ds}` status of a ShEx guard.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShexValidationStatus {
    pub mode: GuardMode,
    /// shape declarations of the schema (imports included)
    pub shape_count: usize,
    /// associations of the last validated state's fixed map
    pub associations: Option<u64>,
    pub baseline: Option<Baseline>,
    pub last_full_millis: Option<u64>,
    pub counters: Counters,
    pub warnings: Vec<String>,
    /// the last validated write
    pub last_check: Option<CheckRecord>,
    /// the last rejected writes, newest first
    pub recent_rejections: Vec<CheckRecord>,
}

mod incremental;
mod persist;

/// Affected nodes past which a write is validated in full (the walk that finds them
/// stops there).
const MAX_FOCUS: usize = 50_000;
/// Independent scan allowance across predicates, snapshots and propagation rounds.
const MAX_READER_EDGES: usize = 16 * MAX_FOCUS;
/// One write may retain many shape labels per node across both states.
const MAX_DEPENDENCIES: usize = 16 * MAX_FOCUS;

/// The outcome of propagating the typings a write changes.
enum Propagation {
    Done(Box<Checked>),
    /// reader discovery reached its node, edge or dependency allowance
    Budget,
    /// the typing of the head is not known (or misses a pair it should have)
    Unknown,
}

/// A validated write whose diagnostics can be recorded once its controls pass.
struct Checked {
    summary: ValidationSummary,
    exact: Exact,
    typing: TypingUpdate,
    full_warnings: Option<Vec<String>>,
    quality: Option<QualityDelta>,
}

/// The schema, the shape map and the configuration a guard validates with at one moment.
/// States that are validated with the same one can be compared, whatever the guard reads
/// later.
#[doc(hidden)]
#[derive(Clone)]
pub struct QualityModel {
    config: String,
    model: Arc<Model>,
}

impl QualityModel {
    pub fn config(&self) -> &str {
        &self.config
    }

    /// Whether the two are of one configuration and one reading of its schema.
    pub fn same(&self, other: &QualityModel) -> bool {
        self.config == other.config && Arc::ptr_eq(&self.model, &other.model)
    }
}

struct FullValidation {
    summary: ValidationSummary,
    /// every result, when they are recorded
    quality: Option<Listed>,
    typing: PairValues,
    warnings: Vec<String>,
}

/// The exact counts of the result map of a commit.
#[derive(Clone, Copy, Debug)]
struct Exact {
    commit: u64,
    nonconformant: u64,
    total: u64,
}

impl ExactState for Exact {
    fn commit(&self) -> u64 {
        self.commit
    }

    fn with_commit(&self, seq: u64) -> Self {
        Self {
            commit: seq,
            ..*self
        }
    }
}

/// The schema a guard validates against, with what it reads: replaced when a write
/// changes the schema graphs.
pub(crate) struct Model {
    pub(crate) schema: Arc<CompiledSchema>,
    pub(crate) map: ShapeMap,
    shape_count: usize,
    /// what a write can affect
    plan: incremental::Plan,
    /// the SHA-256 of the schema copy's text, which identifies the schema the typing
    /// file belongs to
    pub(crate) digest: String,
}

impl Model {
    fn new(loaded: Loaded, map: ShapeMap, opts: &WriteOptions) -> sparkles_core::Result<Model> {
        Ok(Model {
            plan: incremental::Plan::new(loaded.compiled.ir(), &map, opts)?,
            digest: sha256_hex(loaded.source.as_ref().map_or(&[], |s| s.text.as_bytes())),
            schema: Arc::new(loaded.compiled),
            map,
            shape_count: loaded.shape_count,
        })
    }

    /// Whether the guard keeps the typing of the head: when references follow arcs.
    fn keeps_typing(&self) -> bool {
        // A failing schema start action changes association results independently
        // of their pair verdicts. Those results cannot be reconstructed from typing.
        self.plan.refers() && self.schema.ir().start_acts.is_empty()
    }
}

// The guard callbacks for publication, close and rekey have no caller
// memory handle. Bound this optional cache independently per guard,
// including live reader pins, replacement storage and persistence scratch.
const TYPING_BYTES: u64 = 256 << 20;

fn typing_memory() -> sparkles_core::Result<Preparation> {
    Preparation::new(sparkles_core::task::Control::none(), TYPING_BYTES)
}

type NodePairs = smallvec::SmallVec<[(PairKind, Verdict); 2]>;

/// The typing of the head is exact and closed under pair dependencies.
/// On admission refusal the guard drops the entire optional typing.
struct HeadTyping {
    commit: u64,
    generation: u64,
    // Sorted by full-width pair kind in persistent wire order.
    by_node: FxHashMap<Id, NodePairs>,
    charge: Reservation,
}

impl HeadTyping {
    fn try_new(
        memory: &Preparation,
        commit: u64,
        generation: u64,
        values: PairValues,
    ) -> Option<Self> {
        let mut t = Self {
            commit,
            generation,
            by_node: FxHashMap::default(),
            charge: memory
                .reserve((size_of::<Self>() + 2 * size_of::<usize>()) as u64)
                .ok()?,
        };
        t.apply(values)?;
        Some(t)
    }

    fn get(&self, (n, k): (Id, PairKind)) -> Option<Verdict> {
        let pairs = self.by_node.get(&n)?;
        let index = pairs.binary_search_by_key(&k, |p| p.0).ok()?;
        Some(pairs[index].1)
    }

    // Like typing::map_table_bytes, allow a full control group after
    // the buckets. Entries are never removed from a published typing.
    fn table_bytes(items: usize) -> Option<u64> {
        let buckets = match items {
            0 => return Some(0),
            1..=3 => 4,
            4..=7 => 8,
            n => n.checked_mul(8)?.div_ceil(7).checked_next_power_of_two()?,
        };
        let bytes = buckets
            .checked_mul(size_of::<(Id, NodePairs)>() + 1)?
            .checked_add(16)?;
        u64::try_from(bytes).ok()
    }

    fn insert(&mut self, n: Id, k: PairKind, v: Verdict) -> Option<()> {
        if n.tag() == sparkles_core::id::Tag::Local {
            return Some(());
        }
        let cap = self.by_node.capacity();
        if self.by_node.len() == cap && !self.by_node.contains_key(&n) {
            let old = Self::table_bytes(cap)?;
            let replacement = Self::table_bytes(cap.checked_add(1)?)?;
            self.charge.grow_by(replacement).ok()?;
            self.by_node.try_reserve(1).ok()?;
            debug_assert_eq!(
                Self::table_bytes(self.by_node.capacity()),
                Some(replacement)
            );
            self.charge.release_to(self.charge.bytes() - old);
        }
        let pairs = self.by_node.entry(n).or_default();
        match pairs.binary_search_by_key(&k, |p| p.0) {
            Ok(i) => pairs[i].1 = v,
            Err(i) => {
                if pairs.len() == pairs.capacity() {
                    let cap = pairs.capacity();
                    let old = if pairs.spilled() { cap } else { 0 };
                    let width = size_of::<(PairKind, Verdict)>();
                    let bytes = cap.checked_mul(2)?.checked_mul(width)?;
                    self.charge.grow_by(bytes as u64).ok()?;
                    pairs.try_reserve_exact(cap).ok()?;
                    self.charge
                        .release_to(self.charge.bytes() - (old * width) as u64);
                }
                pairs.insert(i, (k, v));
            }
        }
        Some(())
    }

    fn apply(&mut self, values: PairValues) -> Option<()> {
        for ((n, k), v) in values {
            self.insert(n, k, v)?;
        }
        Some(())
    }

    /// A reader may pin the previous head. Admit its replacement before
    /// copying, and install only once every changed pair has been applied.
    fn advance(
        mut current: Arc<Self>,
        memory: &Preparation,
        seq: u64,
        values: PairValues,
    ) -> Option<Arc<Self>> {
        if let Some(t) = Arc::get_mut(&mut current) {
            t.apply(values)?;
            t.commit = seq;
            return Some(current);
        }
        let mut next = Self::try_new(memory, seq, current.generation, Vec::new())?;
        for (&n, pairs) in &current.by_node {
            for &(k, v) in pairs {
                next.insert(n, k, v)?;
            }
        }
        next.apply(values)?;
        Some(Arc::new(next))
    }
}

/// What a commit does to the typing of the head.
enum TypingUpdate {
    /// nothing changes (a write no validation reads)
    Keep,
    /// the typing of a full validation, over the generation with this uid
    Replace(u64, PairValues),
    /// the pairs a write changed or added
    Delta { generation: u64, values: PairValues },
    /// unknown from now on
    Drop,
}

struct ShexEngine {
    cfg: ShexValidationConfig,
    typing: Mutex<Option<Arc<HeadTyping>>>,
    typing_memory: Preparation,
    /// the commit whose typing `validation-typing.bin` holds (see [`persist`]), while it
    /// is there
    saved: Mutex<Option<u64>>,
    /// associations of the last validation (`u64::MAX`: none yet)
    associations: AtomicU64,
    /// the last validation's warnings (semantic actions not run, …)
    warnings: Mutex<Vec<String>>,
    /// the schema copy an in-memory dataset keeps for backups (a persistent one has
    /// it in its directory)
    copy: Option<String>,
    graph_file: Option<Arc<Schema>>,
    /// A bypass may have changed the graphs that the active model came from.
    graph_dirty: AtomicBool,
}

/// Write-time ShEx validation of one store.
pub struct ShexGuard {
    inner: GenericCommitGuard<ShexEngine>,
}

impl ShexGuard {
    fn new(
        cfg: ShexValidationConfig,
        loaded: Loaded,
        map: ShapeMap,
        persist: Option<(PathBuf, String)>,
    ) -> Result<ShexGuard> {
        let graph_file = cfg
            .schema
            .graphs
            .as_ref()
            .and(loaded.source.as_ref())
            .map(|s| Arc::new(s.schema.clone()));
        let model = Arc::new(Model::new(loaded, map, &WriteOptions::default())?);
        let engine = ShexEngine {
            cfg,
            typing: Mutex::new(None),
            typing_memory: typing_memory()?,
            saved: Mutex::new(None),
            associations: AtomicU64::new(u64::MAX),
            warnings: Mutex::new(Vec::new()),
            copy: None,
            graph_file,
            graph_dirty: AtomicBool::new(false),
        };
        Ok(ShexGuard {
            inner: GenericCommitGuard::new(engine, model, persist),
        })
    }

    /// An independent guard for a memory branch with its own validation state.
    pub fn fork_for_store(&self, store: &Store) -> Result<Arc<Self>> {
        let fork = self.fork_detached(&store.snapshot())?;
        store.set_guard(Some(fork.clone()));
        store.set_guard_required(true);
        Ok(fork)
    }

    #[doc(hidden)]
    pub fn fork_detached(&self, snap: &Snapshot) -> Result<Arc<Self>> {
        let eng = self.inner.engine();
        let model = if eng.cfg.schema.graphs.is_some() {
            Arc::new(eng.load_graph_model(snap, &WriteOptions::default())?)
        } else {
            self.model()
        };
        let engine = ShexEngine {
            cfg: eng.cfg.clone(),
            typing: Mutex::new(None),
            typing_memory: typing_memory()?,
            saved: Mutex::new(None),
            associations: AtomicU64::new(u64::MAX),
            warnings: Mutex::new(Vec::new()),
            copy: eng.copy.clone(),
            graph_file: eng.graph_file.clone(),
            graph_dirty: AtomicBool::new(false),
        };
        let inner = self.inner.fork_with(engine, model);
        if let Some(q) = self.inner.quality() {
            inner.attach_quality(Arc::new(q.fork(snap.commit)), &self.quality_config());
        }
        Ok(Arc::new(Self { inner }))
    }

    /// Keep the results of every commit in the quality record, unless the configuration
    /// turns it off: the record of `previous`, the guard this one replaces, or else the
    /// one in `root`.
    #[doc(hidden)]
    pub fn attach_quality(
        &self,
        previous: Option<&dyn CommitGuard>,
        root: Option<&Path>,
        head: u64,
    ) {
        if !self.config().record || self.quality().is_some() {
            return;
        }
        let config = self.quality_config();
        let log = previous
            .and_then(|g| g.quality(GuardLanguage::Shex))
            .unwrap_or_else(|| {
                Arc::new(QualityLog::open(GuardLanguage::Shex, root, head, &config))
            });
        self.inner.attach_quality(log, &config);
    }

    /// The languages whose quality record this guard keeps.
    #[doc(hidden)]
    pub fn recorded(&self) -> &'static [GuardLanguage] {
        if self.config().record {
            &[GuardLanguage::Shex]
        } else {
            &[]
        }
    }

    /// Identifies what the results depend on: the schema, the shape map and the data.
    fn quality_config(&self) -> String {
        let c = self.config();
        sha256_hex(
            serde_json::json!([
                c.schema.graphs,
                c.schema.copy_sha256,
                c.schema.base,
                c.schema.prefixes,
                c.shape_map,
                c.data_graph,
                c.include_inferences,
            ])
            .to_string()
            .as_bytes(),
        )
    }

    /// The quality record, unless the configuration turns it off.
    pub fn quality(&self) -> Option<&Arc<QualityLog>> {
        self.inner.quality()
    }

    /// What the guard validates with now.
    #[doc(hidden)]
    pub fn quality_model(&self) -> QualityModel {
        QualityModel {
            config: self.quality_config(),
            model: self.inner.model(),
        }
    }

    /// The results of `snap` for the quality record under the schema of `model`, for the
    /// associations of the nodes `focus` names or for all of them.
    pub fn quality_results(
        &self,
        model: &QualityModel,
        snap: &Arc<Snapshot>,
        focus: Option<&[oxrdf::Term]>,
        o: &WriteOptions,
    ) -> sparkles_core::Result<(Listed, Totals)> {
        let model = &model.model;
        let engine = self.inner.engine();
        let deadline = engine.deadline(Instant::now(), o);
        let mut rm = ResultMap::default();
        if let Some(vo) = engine.options(snap, o, deadline) {
            let part = focus
                .map(|nodes| {
                    let data = DataGraph::new(
                        snap.clone(),
                        vo.data_graph.as_deref(),
                        &vo.extra_graphs,
                        &vo.exclude_graphs,
                    )?;
                    crate::shapemap::focus_map(&model.map, nodes, &data).map_err(engine_error)
                })
                .transpose()?;
            let map = part.as_ref().unwrap_or(&model.map);
            if !map.0.is_empty() {
                (rm, _) = crate::engine::validate_typed(snap, &model.schema, map, &vo, None, &[])
                    .map_err(engine_error)?;
            }
        }
        let counts = SeverityCounts {
            violation: rm.nonconformant as u64,
            ..Default::default()
        };
        Ok((
            quality_results(&rm.results, true),
            Totals::new(rm.nonconformant == 0, counts, false),
        ))
    }

    pub fn config(&self) -> &ShexValidationConfig {
        &self.inner.engine().cfg
    }

    /// The schema and shape map every write is validated against now.
    pub(crate) fn model(&self) -> Arc<Model> {
        self.inner.model()
    }

    /// What a validation of `snap` under this guard reads: the compiled schema, the shape
    /// map, and the data graph as validation options without limits (`None` when the
    /// configuration lists data graphs none of which exists in `snap`).
    pub fn validation_inputs(
        &self,
        snap: &Snapshot,
    ) -> (Arc<CompiledSchema>, ShapeMap, Option<ValidateOptions>) {
        let m = self.model();
        let cfg = self.config();
        let opts = cfg
            .data_graph
            .graphs(snap, cfg.include_inferences, cfg.schema_graphs())
            .map(|g| ValidateOptions {
                data_graph: g.data_graph,
                extra_graphs: g.extra_graphs,
                exclude_graphs: g.exclude_graphs,
                ..Default::default()
            });
        (m.schema.clone(), m.map.clone(), opts)
    }

    /// The schema copy of an in-memory dataset: its file name in a database directory
    /// (`schema.file` of the configuration) and its text. `None` for a persistent
    /// dataset, whose copy is in its directory.
    pub fn schema_copy(&self) -> Option<(&str, &str)> {
        let eng = self.inner.engine();
        Some((eng.cfg.schema.file.as_deref()?, eng.copy.as_deref()?))
    }

    pub fn status(&self) -> ShexValidationStatus {
        let eng = self.inner.engine();
        let last = self.inner.last_full_millis();
        let associations = eng.associations.load(Ordering::Relaxed);
        let mut warnings = eng.warnings.lock().clone();
        if associations == 0 {
            warnings.push("the shape map selects no nodes".to_string());
        }
        if let Some(ms) = last
            && ms > 1000
        {
            warnings.push(format!(
                "full validation took {ms} ms; every write waits for it"
            ));
        }
        ShexValidationStatus {
            mode: eng.cfg.mode,
            shape_count: self.model().shape_count,
            associations: (associations != u64::MAX).then_some(associations),
            baseline: self.inner.baseline(),
            last_full_millis: last,
            counters: self.inner.counters(),
            warnings,
            last_check: self.inner.history().last(),
            recent_rejections: self.inner.history().rejected(),
        }
    }

    fn validate_baseline(
        &self,
        model: &Model,
        snapshot: &Arc<Snapshot>,
    ) -> sparkles_core::Result<(ValidationSummary, PairValues)> {
        let engine = self.inner.engine();
        let FullValidation {
            summary,
            quality,
            typing,
            warnings,
        } = engine.validate_state(model, snapshot, Before::Establish, &WriteOptions::default())?;
        engine.record_diagnostics(
            &summary,
            Some(warnings),
            |ms| self.inner.record_full_millis(ms),
            || Ok(()),
        )?;
        if let Some(results) = quality {
            self.inner
                .establish_quality(snapshot.commit, results, Totals::of(&summary));
        }
        Ok((summary, typing))
    }

    #[cfg(test)]
    fn typing(&self) -> &Mutex<Option<Arc<HeadTyping>>> {
        &self.inner.engine().typing
    }
}

impl ShexEngine {
    fn load_graph_model(&self, snap: &Snapshot, opts: &WriteOptions) -> Result<Model> {
        let schema = schema_from_graphs(&self.cfg, snap, opts)?;
        let merged = compose_config(&self.cfg, self.graph_file.as_deref(), Some(schema))?;
        let loaded = compile_schema(&merged, None)?;
        let map = parse_map(&self.cfg.shape_map, &loaded.compiled)?;
        Ok(Model::new(loaded, map, opts)?)
    }

    fn grandfather(&self) -> bool {
        self.cfg.baseline == BaselinePolicy::Grandfather
    }

    fn limit(&self, o: &WriteOptions) -> usize {
        generic::report_limit(self.cfg.report_limit, o)
    }

    /// The result map of all of `snap` under `m`, and its typing when the guard keeps
    /// it.
    fn validate_map(
        &self,
        m: &Model,
        snap: &Arc<Snapshot>,
        o: &WriteOptions,
        deadline: Instant,
    ) -> sparkles_core::Result<(ResultMap, PairValues)> {
        match self.options(snap, o, deadline) {
            Some(vo) => {
                let (rm, mut values) =
                    crate::engine::validate_typed(snap, &m.schema, &m.map, &vo, None, &[])
                        .map_err(engine_error)?;
                if !m.keeps_typing() {
                    values = Vec::new();
                }
                Ok((rm, values))
            }
            // none of the listed data graphs exists: nothing to validate
            None => Ok((
                ResultMap {
                    conforms: true,
                    ..Default::default()
                },
                Vec::new(),
            )),
        }
    }

    /// Validate all of `view` under `m` and summarize under this configuration. In
    /// grandfather mode `before` (the state before the write, with the schema it was
    /// validated against) is validated too, and the nonconformant associations `view`
    /// adds decide; without it none counts as added.
    fn validate_state(
        &self,
        m: &Model,
        view: &Arc<Snapshot>,
        before: Before<'_, Model>,
        o: &WriteOptions,
    ) -> sparkles_core::Result<FullValidation> {
        let t0 = Instant::now();
        let deadline = self.deadline(t0, o);
        let opts = WriteOptions {
            deadline: Some(deadline),
            ..o.clone()
        };
        opts.check()?;
        let (mut rm, typing) = self.validate_map(m, view, &opts, deadline)?;
        let introduced = match before {
            Before::Known(base, bm) if self.grandfather() => {
                #[cfg(test)]
                let opts =
                    tests::validation_checkpoint(opts.clone(), tests::ValidationCheckpoint::Before);
                opts.check()?;
                let (pre, _) = self.validate_map(bm, base, &opts, deadline)?;
                Some(new_nonconformant(&rm.results, &pre.results))
            }
            Before::Establish if self.grandfather() => Some(vec![false; rm.results.len()]),
            Before::Unproven if self.grandfather() => Some(vec![true; rm.results.len()]),
            _ => None,
        };
        opts.check()?;
        let ms = t0.elapsed().as_millis() as u64;
        let warnings = std::mem::take(&mut rm.warnings);
        let quality = self
            .records(&opts)
            .then(|| quality_results(&rm.results, true));
        let summary = self.summarize(rm, introduced, self.limit(&opts), ms);
        #[cfg(test)]
        let opts = tests::validation_checkpoint(opts, tests::ValidationCheckpoint::Finish);
        opts.check()?;
        Ok(FullValidation {
            summary,
            quality,
            typing,
            warnings,
        })
    }

    /// Whether the results of a write go into the quality record.
    fn records(&self, o: &WriteOptions) -> bool {
        self.cfg.record && o.dry_run.is_none()
    }

    fn record_diagnostics(
        &self,
        summary: &ValidationSummary,
        full_warnings: Option<Vec<String>>,
        record_full: impl FnOnce(u64),
        check: impl FnOnce() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<()> {
        let full = full_warnings.map(|warnings| (self.warnings.lock(), warnings));
        check()?;
        self.associations.store(summary.total, Ordering::Relaxed);
        if let Some((mut previous, warnings)) = full {
            record_full(summary.millis);
            *previous = warnings;
        }
        Ok(())
    }

    fn finish_candidate(
        &self,
        checked: Checked,
        model: Option<Arc<Model>>,
        opts: &WriteOptions,
        ctx: &EvalContext<'_>,
    ) -> sparkles_core::Result<CheckAction<Arc<Model>, Exact, TypingUpdate>> {
        #[cfg(test)]
        let opts =
            &tests::validation_checkpoint(opts.clone(), tests::ValidationCheckpoint::Publish);
        if ctx.live() {
            self.record_diagnostics(
                &checked.summary,
                checked.full_warnings,
                |ms| ctx.record_full_millis(ms),
                || opts.check(),
            )?;
        } else {
            opts.check()?;
        }
        Ok(CheckAction::Checked(Box::new(GuardCheck {
            summary: checked.summary,
            exact: Some(checked.exact),
            model,
            extra: checked.typing,
            quality: checked.quality.filter(|_| ctx.records()).map(Box::new),
        })))
    }

    fn deadline(&self, t0: Instant, o: &WriteOptions) -> Instant {
        generic::deadline(self.cfg.timeout_seconds, t0, o)
    }

    /// Validation options over `snap` (`None`: none of the listed data graphs exists).
    fn options(
        &self,
        snap: &Snapshot,
        o: &WriteOptions,
        deadline: Instant,
    ) -> Option<ValidateOptions> {
        let graphs = self.cfg.data_graph.graphs(
            snap,
            self.cfg.include_inferences,
            self.cfg.schema_graphs(),
        )?;
        Some(ValidateOptions {
            data_graph: graphs.data_graph,
            extra_graphs: graphs.extra_graphs,
            exclude_graphs: graphs.exclude_graphs,
            timeout: None,
            deadline: o.deadline.into_iter().chain([deadline]).min(),
            cancellation: crate::merge_cancellation(o.cancel.as_ref(), o.cancellation.as_ref()),
            only_nonconformant: true,
            // a guard never runs SERVICE
            selector_query: Some(sparkles_core::sparql::QueryOptions {
                forbid_service: true,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    /// Validate in full under `m`, saying why it is not incremental. In grandfather mode
    /// the state before the write is judged under `before` (the schema it had).
    fn full(
        &self,
        m: &Model,
        before: Option<&Model>,
        c: &Candidate<'_>,
        reason: &str,
    ) -> sparkles_core::Result<Checked> {
        let base = Arc::new(c.base.clone());
        let before = before.map_or(Before::Unproven, |model| Before::Known(&base, model));
        let FullValidation {
            summary: mut s,
            quality,
            typing,
            warnings,
        } = self.validate_state(m, &c.view, before, c.opts)?;
        s.fallback = Some(reason.to_string());
        s.focus_nodes = Some(s.total);
        let exact = Exact {
            commit: c.base.commit + 1,
            nonconformant: s.blocking,
            total: s.total,
        };
        let typing = if m.keeps_typing() {
            TypingUpdate::Replace(c.view.generation.uid, typing)
        } else {
            TypingUpdate::Drop
        };
        Ok(Checked {
            summary: s,
            exact,
            typing,
            full_warnings: Some(warnings),
            quality: quality.map(|after| QualityDelta {
                full: true,
                after,
                ..Default::default()
            }),
        })
    }

    /// Validate a write by propagating the typings it changes (see the module
    /// documentation of `incremental`), when the guard knows the typing of the head.
    ///
    /// The region starts with the nodes whose neighbourhood the write changed. Its
    /// pairs are typed in the state after the write, with every other pair the typing
    /// of the head has as `true` read as `true`; other pairs (`false`, or not typed
    /// before) are typed too. A pair whose value changed adds its node and the nodes
    /// that read it, transitively, to the region, and the region is typed again, until
    /// no value outside it changes. The typing of every pair the region does not reach
    /// is then the head's, so the associations of the region's nodes are the only ones
    /// whose results the write can change.
    #[allow(clippy::too_many_arguments)]
    fn propagated(
        &self,
        m: &Model,
        c: &Candidate<'_>,
        r: &incremental::Resolved,
        direct: &[Id],
        exact: &Exact,
        post: &Option<(ValidateOptions, DataGraph)>,
        pre: &Option<(ValidateOptions, DataGraph)>,
        t0: Instant,
        walk: &mut incremental::Walk<'_>,
    ) -> sparkles_core::Result<Propagation> {
        let typing = self.typing.lock().clone();
        let Some(t) =
            typing.filter(|t| t.commit == c.base.commit && t.generation == c.base.generation.uid)
        else {
            return Ok(Propagation::Unknown);
        };
        let (Some((vo, post_data)), Some((_, pre_data))) = (post, pre) else {
            return Ok(Propagation::Unknown);
        };
        let output = crate::shapemap::output_root(&c.view, vo, vo.deadline)?;
        let check = || c.opts.check();
        // A negative reader may change when a previously absent match appears.
        // Invalidate its potential readers in both states before fixing pairs.
        let mut queue = Vec::with_capacity(direct.len());
        let invalidate = m.plan.negative;
        for &n in direct {
            check()?;
            queue.push(n);
        }
        if invalidate
            && !walk.expand(r, [Some(post_data), Some(pre_data)], direct.to_vec(), |n| {
                queue.push(n)
            })?
        {
            return Ok(Propagation::Budget);
        }
        let mut seeds = crate::typing::AdmittedVec::default();
        // each member is decoded and associated once, when it joins the region
        let mut members = incremental::Region::new(&output);
        let (after, values) = loop {
            check()?;
            if !members.join(&m.map, &c.view, post_data, queue.iter().copied(), walk)? {
                return Ok(Propagation::Budget);
            }
            let mut roots = FxHashSet::default();
            let mut flips = crate::typing::AdmittedVec::default();
            let mut stack = Vec::new();
            for n in queue.drain(..) {
                check()?;
                if let Some(ks) = t.by_node.get(&n) {
                    for &(k, _) in ks {
                        check()?;
                        if !walk.take_pair() {
                            return Ok(Propagation::Budget);
                        }
                        seeds.push((n, k), |bytes| output.budget().reserve(bytes))?;
                    }
                }
                if !invalidate {
                    // An unrelated cached kind at this node says nothing about
                    // the pair a reader needs. Follow readers without waiting
                    // for a verdict comparison when any such pair is missing.
                    for &kind in &m.plan.reader_kinds {
                        check()?;
                        if t.get((n, kind)).is_none() {
                            roots.insert(n);
                            stack.push(n);
                            break;
                        }
                    }
                }
            }
            let map = members.map(&m.map, walk)?;
            // outside the region: what conformed, and what fails whatever it reads
            let admitted = walk.admitted();
            let fixed = |n: Id, k: PairKind| -> Option<bool> {
                if admitted.contains(&n) {
                    return None;
                }
                match t.get((n, k))? {
                    Verdict::True => Some(true),
                    Verdict::AlwaysFalse => Some(false),
                    Verdict::False => None,
                }
            };
            let (after, values) = crate::engine::validate_typed_with_output(
                &c.view,
                &m.schema,
                &map.map,
                vo,
                Some(&fixed),
                &seeds.values,
                Some(&output),
            )
            .map_err(engine_error)?;
            if invalidate {
                // The region already includes the transitive closure of readers.
                break (after, values);
            }
            // a changed value is read by the pair's node and the nodes that refer to it;
            // those reached from them backwards join at once, so a change that runs
            // along a chain takes one more typing, not one per link
            for &((n, k), v) in &values {
                check()?;
                if t.get((n, k)).is_some_and(|old| old.holds() != v.holds()) && !roots.contains(&n)
                {
                    match walk.admit(n) {
                        Some(true) => queue.push(n),
                        Some(false) => {
                            flips.push((n, k), |n| output.budget().reserve(n))?;
                            continue;
                        }
                        None => return Ok(Propagation::Budget),
                    }
                    roots.insert(n);
                    stack.push(n);
                }
            }
            if !walk.expand_from(
                r,
                [Some(post_data), Some(pre_data)],
                &mut stack,
                &flips.values,
                |n| queue.push(n),
            )? {
                return Ok(Propagation::Budget);
            }
            if queue.is_empty() {
                break (after, values);
            }
        };
        // the results before the write at the region's nodes, from the head's typing
        let mut selectors = members.take_selectors();
        let Some(before_map) = incremental::indexed_associations(
            &m.map,
            &c.view,
            Some(pre_data),
            members.nodes(),
            walk,
            output.budget(),
            &mut selectors,
        )?
        else {
            return Ok(Propagation::Budget);
        };
        let mut before: Vec<crate::ShapeResult> = Vec::new();
        let mut before_total = 0usize;
        for a in &before_map.map.0 {
            check()?;
            let NodeSelector::Term(node) = &a.node else {
                return Ok(Propagation::Unknown);
            };
            let (Some(id), Ok(kind)) = (
                c.view.lookup_term(node),
                crate::shapemap::label_kind(&m.schema, &a.shape),
            ) else {
                return Ok(Propagation::Unknown);
            };
            match t.get((id, kind)).map(|v| v.holds()) {
                Some(true) => {}
                Some(false) => before.push(crate::ShapeResult {
                    node: output.term(id)?.ok_or_else(|| {
                        sparkles_core::Error::invalid("validated incremental node is missing")
                    })?,
                    shape: a.shape.clone(),
                    status: crate::Status::Nonconformant,
                    reason: None,
                    failures: Vec::new(),
                    prints: Vec::new(),
                }),
                None => return Ok(Propagation::Unknown),
            }
            before_total += 1;
        }
        check()?;
        let Some(mut checked) =
            self.moved(c, exact, after, &before, (before.len(), before_total), t0)
        else {
            return Ok(Propagation::Unknown);
        };
        checked.typing = TypingUpdate::Delta {
            generation: t.generation,
            values,
        };
        Ok(Propagation::Done(Box::new(checked)))
    }

    /// Move the counts of `exact` by the results of the associations validated in the
    /// states after (`after`) and before (`before`, with its nonconformant and total
    /// counts) the write, and summarize; `None` when the counts of the head cannot hold
    /// them (they are wrong).
    fn moved(
        &self,
        c: &Candidate<'_>,
        exact: &Exact,
        after: ResultMap,
        before: &[crate::ShapeResult],
        (before_nc, before_total): (usize, usize),
        t0: Instant,
    ) -> Option<Checked> {
        // the associations elsewhere are unchanged: move the counts by the difference
        let move_by =
            |n: u64, minus: usize, plus: usize| (n + plus as u64).checked_sub(minus as u64);
        let nonconformant = move_by(exact.nonconformant, before_nc, after.nonconformant)?;
        let total = move_by(
            exact.total,
            before_total,
            after.conformant + after.nonconformant,
        )?;
        let focus = (after.conformant + after.nonconformant) as u64;
        let introduced = self
            .grandfather()
            .then(|| new_nonconformant(&after.results, before));
        let quality = self.records(c.opts).then(|| QualityDelta {
            before: quality_results(before, false),
            after: quality_results(&after.results, true),
            ..Default::default()
        });
        let mut s = self.summarize(
            after,
            introduced,
            self.limit(c.opts),
            t0.elapsed().as_millis() as u64,
        );
        s.strategy = Strategy::Incremental;
        s.blocking = nonconformant;
        s.total = total;
        s.by_severity.violation = nonconformant;
        s.conforms = nonconformant == 0;
        s.status = generic::decide_status(self.cfg.mode, nonconformant, s.introduced);
        s.focus_nodes = Some(focus);
        let exact = Exact {
            commit: c.base.commit + 1,
            nonconformant,
            total,
        };
        Some(Checked {
            summary: s,
            exact,
            typing: TypingUpdate::Drop,
            full_warnings: None,
            quality,
        })
    }

    /// Validate a write to the data graph: the associations it can affect when the
    /// counts of the head are known, everything otherwise.
    fn check_data(
        &self,
        m: &Model,
        c: &Candidate<'_>,
        exact: Option<Exact>,
        t0: Instant,
    ) -> sparkles_core::Result<Checked> {
        let check = || c.opts.check();
        let full = |reason| {
            check()?;
            self.full(m, Some(m), c, reason)
        };
        check()?;
        let Changes::Log(log) = c.changes else {
            return full("bulk");
        };
        if m.plan.sparql {
            return full("sparql");
        }
        let Some(exact) = exact else {
            return full("baseline");
        };
        if self.cfg.mode == GuardMode::Reject && !self.grandfather() && exact.nonconformant > 0 {
            // the report must show the associations that block every write
            return full("baseline");
        }
        let r = m.plan.resolve(&c.view, &check)?;
        let max_focus = MAX_FOCUS;
        #[cfg(test)]
        let max_focus = tests::walk_focus_limit(max_focus);
        let mut walk = incremental::Walk::new(max_focus, MAX_READER_EDGES, &check);
        // The walk deduplicates nodes. Keep only the most recent graph eligibility
        // result so discovery can stop without copying or indexing the write log.
        let mut graph = None;
        let direct = walk.direct(&r, log.iter().map(|(_, q)| *q), |g| {
            if let Some((last, accepts)) = graph
                && g == last
            {
                return accepts;
            }
            let accepts = self.touches_data(&c.view, g);
            graph = Some((g, accepts));
            accepts
        })?;
        let Some(direct) = direct else {
            return full("budget");
        };
        let deadline = c.opts.deadline.expect("guard evaluation sets its deadline");
        let base = Arc::new(c.base.clone());
        let state =
            |snap: &Arc<Snapshot>| -> sparkles_core::Result<Option<(ValidateOptions, DataGraph)>> {
                let Some(vo) = self.options(snap, c.opts, deadline) else {
                    return Ok(None);
                };
                let data = DataGraph::new(
                    snap.clone(),
                    vo.data_graph.as_deref(),
                    &vo.extra_graphs,
                    &vo.exclude_graphs,
                )?;
                Ok(Some((vo, data)))
            };
        let post = state(&c.view)?;
        let pre = state(&base)?;
        match self.propagated(m, c, &r, &direct, &exact, &post, &pre, t0, &mut walk)? {
            Propagation::Done(checked) => return Ok(*checked),
            Propagation::Budget => return full("budget"),
            Propagation::Unknown => {}
        }
        // Keep spent edge and association credit when the typing was incomplete.
        // Rebuild the conservative region from the direct seeds alone.
        walk.restart();
        let affected = walk.affected(
            &r,
            [post.as_ref().map(|s| &s.1), pre.as_ref().map(|s| &s.1)],
            direct,
        )?;
        if !affected {
            return full("budget");
        };
        let Some((vo, _)) = &post else {
            return full("baseline");
        };
        let output = crate::shapemap::output_root(&c.view, vo, vo.deadline)?;
        let mut nodes = crate::typing::AdmittedVec::default();
        for &id in walk.admitted() {
            check()?;
            let term = incremental::decode(&output, id)?;
            nodes.push((id, term), |bytes| output.budget().reserve(bytes))?;
        }
        let mut selectors = None;
        let mut run = |snap: &Arc<Snapshot>,
                       st: &Option<(ValidateOptions, DataGraph)>|
         -> sparkles_core::Result<Option<ResultMap>> {
            let Some(map) = incremental::indexed_associations(
                &m.map,
                &c.view,
                st.as_ref().map(|s| &s.1),
                nodes.values.iter().map(|(id, term)| (*id, term.as_term())),
                &mut walk,
                output.budget(),
                &mut selectors,
            )?
            else {
                return Ok(None);
            };
            let result = match st {
                Some((vo, _)) if !map.map.0.is_empty() => {
                    crate::engine::validate_typed_with_output(
                        snap,
                        &m.schema,
                        &map.map,
                        vo,
                        None,
                        &[],
                        Arc::ptr_eq(snap, &c.view).then_some(&output),
                    )
                    .map_err(engine_error)?
                    .0
                }
                _ => ResultMap {
                    conforms: true,
                    ..Default::default()
                },
            };
            Ok(Some(result))
        };
        let Some(after) = run(&c.view, &post)? else {
            return full("budget");
        };
        let Some(before) = run(&base, &pre)? else {
            return full("budget");
        };
        let counts = (
            before.nonconformant,
            before.conformant + before.nonconformant,
        );
        check()?;
        match self.moved(c, &exact, after, &before.results, counts, t0) {
            Some(checked) => Ok(checked),
            None => full("baseline"),
        }
    }

    /// A write that changes a schema graph: the schema it leaves is read from the state
    /// after it, and that state is validated in full against it (in grandfather mode the
    /// state before is judged under the old schema). A schema that does not load, or
    /// does not define the shape map's labels, rejects the write.
    fn schema_write(
        &self,
        c: &Candidate<'_>,
        old: Option<&Model>,
        ctx: &EvalContext<'_>,
    ) -> sparkles_core::Result<CheckAction<Arc<Model>, Exact, TypingUpdate>> {
        let opts = WriteOptions {
            deadline: Some(self.deadline(Instant::now(), c.opts)),
            ..c.opts.clone()
        };
        let candidate = Candidate {
            base: c.base,
            view: c.view.clone(),
            kind: c.kind,
            changes: c.changes,
            opts: &opts,
        };
        let c = &candidate;
        opts.check()?;
        let loaded = self.load_graph_model(&c.view, &opts);
        opts.check()?;
        let new = match loaded {
            Ok(m) => Arc::new(m),
            Err(e) => return Ok(CheckAction::ShapesError(format!("{e:#}"))),
        };
        let checked = self.full(&new, old, c, "schema")?;
        self.finish_candidate(checked, Some(new), c.opts, ctx)
    }

    /// Count and bound the results, and decide: every nonconformant association blocks,
    /// or in grandfather mode (`introduced`: which results are new) every new one. New
    /// results are listed first.
    fn summarize(
        &self,
        mut rm: ResultMap,
        introduced: Option<Vec<bool>>,
        limit: usize,
        millis: u64,
    ) -> ValidationSummary {
        let blocking = rm.nonconformant as u64;
        let introduced_n = introduced
            .as_ref()
            .map(|v| v.iter().filter(|x| **x).count() as u64);
        if let Some(new) = &introduced {
            let mut ranked: Vec<(bool, crate::ShapeResult)> = new
                .iter()
                .copied()
                .zip(std::mem::take(&mut rm.results))
                .collect();
            // stable: map order within each group
            ranked.sort_by_key(|(n, _)| !*n);
            rm.results = ranked.into_iter().map(|(_, r)| r).collect();
        }
        let status = generic::decide_status(self.cfg.mode, blocking, introduced_n);
        let truncated = rm.results.len() > limit;
        rm.results.truncate(limit);
        let results = match rm.to_json()["results"].take() {
            serde_json::Value::Array(a) => a,
            _ => Vec::new(),
        };
        ValidationSummary {
            language: GuardLanguage::Shex,
            status,
            mode: self.cfg.mode,
            strategy: Strategy::Full,
            threshold: Severity::Violation,
            conforms: rm.conforms,
            blocking,
            total: (rm.conformant + rm.nonconformant) as u64,
            by_severity: SeverityCounts {
                violation: blocking,
                ..Default::default()
            },
            limit,
            truncated,
            millis,
            results,
            shapes_error: None,
            introduced: introduced_n,
            focused: None,
            focus_nodes: None,
            fallback: None,
            report_turtle: None,
            guards: Vec::new(),
        }
    }

    fn touches_data(&self, view: &Snapshot, graph: u64) -> bool {
        self.cfg.data_graph.touches(
            view,
            graph,
            self.cfg.include_inferences,
            self.cfg.schema_graphs(),
        )
    }

    /// Whether a change can change the result map: a changed quad in a graph of the
    /// data graph, with a predicate a validation reads (any, when it may read any); and
    /// whether it changes a schema graph.
    fn relevant(
        &self,
        m: &Model,
        view: &Snapshot,
        changes: &Changes<'_>,
        o: &WriteOptions,
    ) -> sparkles_core::Result<(bool, bool)> {
        let mut schema_graphs = FxHashSet::default();
        for g in self.cfg.schema_graphs() {
            o.check()?;
            if let Some(id) = view.lookup_iri(g) {
                schema_graphs.insert(id.0);
            }
        }
        let (log, bulk) = match changes {
            Changes::Log(log) => (*log, &[][..]),
            Changes::Rebuilt { log, bulk } => (*log, *bulk),
            Changes::Unknown => return Ok((true, !self.cfg.schema_graphs().is_empty())),
        };
        let mut preds = FxHashSet::default();
        let reads = m.plan.reads();
        let restricted = reads.is_some();
        if let Some(ps) = reads {
            for p in ps {
                o.check()?;
                if let Some(id) = view.lookup_iri(p) {
                    preds.insert(id);
                }
            }
        }
        let (mut data, mut schema) = (false, false);
        for q in log.iter().map(|(_, q)| q).chain(bulk) {
            o.check()?;
            let g = q[3].0;
            if schema_graphs.contains(&g) {
                schema = true;
                continue;
            }
            if data || (restricted && !preds.contains(&q[1])) {
                continue;
            }
            data |= self.touches_data(view, g);
            if data && schema_graphs.is_empty() {
                break;
            }
        }
        Ok((data, schema))
    }
}

/// An error of the validation engine as a store error: timeouts, cancellation and
/// budgets keep their kind.
fn engine_error(e: anyhow::Error) -> sparkles_core::Error {
    match e.downcast::<sparkles_core::Error>() {
        Ok(e) => e,
        Err(e) => sparkles_core::Error::Invalid(format!("ShEx validation failed: {e:#}")),
    }
}

impl GuardEngine for ShexEngine {
    type Model = Arc<Model>;
    type Exact = Exact;
    type Extra = TypingUpdate;

    const LANGUAGE: GuardLanguage = GuardLanguage::Shex;
    const SPECULATIVE: bool = false;

    fn mode(&self) -> GuardMode {
        self.cfg.mode
    }

    fn baseline_policy(&self) -> BaselinePolicy {
        self.cfg.baseline
    }

    fn timeout_seconds(&self) -> f64 {
        self.cfg.timeout_seconds
    }

    fn report_limit(&self) -> usize {
        self.cfg.report_limit
    }

    fn skip_extra(&self) -> Self::Extra {
        TypingUpdate::Keep
    }

    fn evaluate(
        &self,
        c: &Candidate<'_>,
        ctx: &EvalContext<'_>,
        published_model: &Arc<Model>,
        _base_baseline: Option<&Baseline>,
        base_exact: Option<Exact>,
    ) -> sparkles_core::Result<CheckAction<Arc<Model>, Exact, TypingUpdate>> {
        let t0 = Instant::now();
        let opts = WriteOptions {
            deadline: Some(self.deadline(t0, c.opts)),
            ..c.opts.clone()
        };
        let candidate = Candidate {
            view: c.view.clone(),
            opts: &opts,
            ..*c
        };
        let c = &candidate;
        opts.check()?;
        // Replay predecessors are private transaction views. Their graph schema can
        // differ from the live cached model without any publication callback.
        // Rebuilt candidates can use a post-log base that already contains this write's
        // schema edits. Their old-model comparison must retain the committed cache.
        let model = if !ctx.live()
            && !c.base.cacheable
            && matches!(c.changes, Changes::Log(_))
            && self.cfg.schema.graphs.is_some()
            && !self.graph_dirty.load(Ordering::Relaxed)
        {
            c.opts.check()?;
            let loaded = self.load_graph_model(c.base, c.opts);
            c.opts.check()?;
            match loaded {
                Ok(model) => Arc::new(model),
                Err(error) => return Ok(CheckAction::ShapesError(format!("{error:#}"))),
            }
        } else {
            published_model.clone()
        };
        // A rebuild renumbers terms in its candidate. Its log and bulk IDs still
        // belong to the pre-rebuild view, which contains every encoded input term.
        let change_view = match c.changes {
            Changes::Rebuilt { .. } => c.base,
            _ => &c.view,
        };
        // A fixed target becomes active as soon as its data graph is available,
        // even when no changed predicate is read by the shape.
        let mut selection_changed = false;
        if let DataGraphSel::Graphs(graphs) = &self.cfg.data_graph {
            for g in graphs {
                c.opts.check()?;
                if g != sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI
                    && c.base.lookup_iri(g).is_some() != c.view.lookup_iri(g).is_some()
                {
                    selection_changed = true;
                    break;
                }
            }
        }
        let (relevant, schema_changed) = self.relevant(&model, change_view, &c.changes, c.opts)?;
        if self.graph_dirty.load(Ordering::Relaxed) {
            // After a bypass the old cache is no longer evidence of the previous
            // schema. A repair can proceed even if the previous schema is unusable.
            let before = if self.grandfather() && matches!(c.changes, Changes::Log(_)) {
                c.opts.check()?;
                let loaded = self.load_graph_model(c.base, c.opts);
                c.opts.check()?;
                loaded.ok()
            } else {
                None
            };
            return self.schema_write(c, before.as_ref(), ctx);
        }
        if schema_changed {
            return self.schema_write(c, Some(&model), ctx);
        }
        if selection_changed {
            let checked = self.full(&model, Some(&model), c, "baseline")?;
            return self.finish_candidate(checked, None, c.opts, ctx);
        }
        if !relevant {
            return Ok(CheckAction::Skipped);
        }
        let checked = self.check_data(&model, c, base_exact, t0)?;
        self.finish_candidate(checked, None, c.opts, ctx)
    }

    fn on_committed(
        &self,
        seq: u64,
        typing_update: TypingUpdate,
        model_updated: bool,
        persist: Option<&(PathBuf, String)>,
    ) {
        self.forget_saved_typing(persist);
        if model_updated {
            self.graph_dirty.store(false, Ordering::Relaxed);
        }
        let mut typing = self.typing.lock();
        let previous = typing.take();
        *typing = match typing_update {
            TypingUpdate::Keep => previous
                .filter(|t| t.commit + 1 == seq)
                .and_then(|t| HeadTyping::advance(t, &self.typing_memory, seq, Vec::new())),
            TypingUpdate::Replace(generation, values) => {
                drop(previous);
                HeadTyping::try_new(&self.typing_memory, seq, generation, values).map(Arc::new)
            }
            TypingUpdate::Delta { generation, values } => previous
                .filter(|t| t.commit + 1 == seq && t.generation == generation)
                .and_then(|t| HeadTyping::advance(t, &self.typing_memory, seq, values)),
            TypingUpdate::Drop => None,
        };
    }

    fn on_committed_unknown(&self, _seq: u64, persist: Option<&(PathBuf, String)>) {
        self.forget_saved_typing(persist);
        *self.typing.lock() = None;
    }

    fn on_bypassed(&self, _seq: u64, persist: Option<&(PathBuf, String)>) {
        if !self.cfg.schema_graphs().is_empty() {
            self.graph_dirty.store(true, Ordering::Relaxed);
        }
        self.forget_saved_typing(persist);
        *self.typing.lock() = None;
    }

    fn on_close(
        &self,
        head: &CommitInfo,
        snapshot: &Snapshot,
        persist: Option<&(PathBuf, String)>,
        model: &Arc<Model>,
    ) {
        self.save_typing(head, snapshot, persist, model);
    }

    fn on_rekey(&self, old: &Snapshot, new: &Snapshot) {
        self.rekey_typing(old, new);
    }
}

impl CommitGuard for ShexGuard {
    fn check(&self, c: &Candidate<'_>) -> sparkles_core::Result<ValidationSummary> {
        self.inner.check(c)
    }

    fn committed(&self, seq: u64) {
        self.inner.committed(seq);
    }

    fn close(&self, head: &CommitInfo, snapshot: &Snapshot) {
        self.inner.close(head, snapshot);
    }

    fn rekey(&self, old: &Snapshot, new: &Snapshot) {
        self.inner.rekey(old, new);
    }

    fn bypassed(&self, seq: u64) {
        self.inner.bypassed(seq);
    }

    fn settings_files(&self) -> sparkles_core::Result<Option<SettingsFiles>> {
        let config = serde_json::to_vec_pretty(self.config()).map_err(|e| {
            sparkles_core::Error::invalid(format!("cannot copy the ShEx configuration: {e}"))
        })?;
        let mut files = vec![(CONFIG_FILE.to_string(), config)];
        if let Some((file, text)) = self.schema_copy() {
            files.push((file.to_string(), text.as_bytes().to_vec()));
        }
        Ok(Some(files))
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }

    fn language(&self) -> GuardLanguage {
        self.inner.language()
    }

    fn quality(&self, language: GuardLanguage) -> Option<Arc<QualityLog>> {
        CommitGuard::quality(&self.inner, language)
    }
}

/// The nonconformant associations of a result map for the quality record, with their JSON
/// when `full`. A result is the pair of node and shape. It is counted under the kind of
/// its first failure and the predicate of that failure.
fn quality_results(results: &[crate::ShapeResult], full: bool) -> Listed {
    let mut out = Collector::default();
    for r in results {
        if r.status == crate::Status::Nonconformant {
            let shape = match &r.shape {
                crate::ShapeLabel::Iri(i) => i.clone(),
                // a label the parser may choose differently after a restart
                crate::ShapeLabel::BNode(_) => String::new(),
                crate::ShapeLabel::Start => "START".to_string(),
            };
            let focus = r.node.to_string();
            let key = result_key(&[Some("shex"), Some(&focus), Some(&shape)]);
            let json = if full {
                crate::report::result(r)
            } else {
                serde_json::Value::Null
            };
            let first = &json["appinfo"]["failures"][0];
            let result = QualityResult {
                key,
                group: Arc::new(Group {
                    shape,
                    component: first["kind"].as_str().unwrap_or_default().to_string(),
                    path: first["predicate"].as_str().map(str::to_string),
                }),
                root: Arc::default(),
                severity: Severity::Violation,
                focus,
                json: String::new(),
            };
            out.push(result, || {
                if full {
                    json.to_string()
                } else {
                    String::new()
                }
            });
        }
    }
    out.finish()
}

/// For each result of `after`: whether it is nonconformant and not among `before`
/// (associations, by node and shape, are matched as a multiset).
fn new_nonconformant(after: &[crate::ShapeResult], before: &[crate::ShapeResult]) -> Vec<bool> {
    generic::new_blocking_multiset(
        after,
        before,
        |r| (r.node.to_string(), format!("{:?}", r.shape)),
        |r| r.status == crate::Status::Nonconformant,
        |r| r.status == crate::Status::Nonconformant,
    )
}

// ------------------------------------------------------------ the schema ---------

/// A schema ready for the guard, and the copy the database keeps of it.
struct Loaded {
    compiled: CompiledSchema,
    /// shape declarations, imports included
    shape_count: usize,
    source: Option<SchemaCopy>,
}

struct SchemaCopy {
    schema: Schema,
    file: &'static str,
    format: &'static str,
    text: String,
}

/// Read at most one file source, including for callers that configure the guard locally.
pub fn read_schema_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_SCHEMA_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    check_schema_size(bytes.len())?;
    Ok(String::from_utf8(bytes)?)
}

fn check_schema_size(bytes: usize) -> Result<()> {
    anyhow::ensure!(
        bytes <= MAX_SCHEMA_BYTES,
        "schema text exceeds the limit of {MAX_SCHEMA_BYTES} bytes"
    );
    Ok(())
}

/// Close the file over its own imports, before it meets any graph declarations.
fn source(text: String, cfg: &SchemaSource, resolver: &dyn Resolver) -> Result<SchemaCopy> {
    check_schema_size(text.len())?;
    let format = match cfg.format.as_deref() {
        Some(f) => SchemaFormat::from_name(f)
            .with_context(|| format!("schema.format must be shexc, shexj or shexr, not {f:?}"))?,
        None if text.trim_start().starts_with('{') => SchemaFormat::ShExJ,
        None => SchemaFormat::ShExC,
    };
    let parsed = crate::parse_schema(&text, cfg.base.as_deref(), Some(format))
        .map_err(|e| anyhow!("schema: {e}"))?;
    let mut schema =
        crate::resolve::close(&parsed, resolver).map_err(|e| anyhow!("schema: {e}"))?;
    let verbatim = parsed.imports.is_empty() && schema == parsed;
    schema.imports.clear();
    let (file, format, text) = match format {
        SchemaFormat::ShExC if verbatim => (SHEX_SCHEMA_SHEXC_FILE, "shexc", text),
        SchemaFormat::ShExJ if verbatim => (SHEX_SCHEMA_SHEXJ_FILE, "shexj", text),
        _ => match schema.to_shexj_exact() {
            Ok(json) => (
                SHEX_SCHEMA_SHEXJ_FILE,
                "shexj",
                serde_json::to_string(&json)?,
            ),
            Err(_) => (SHEX_SCHEMA_SHEXC_FILE, "shexc", exact_shexc(&schema)?),
        },
    };
    check_schema_size(text.len())?;
    Ok(SchemaCopy {
        schema,
        file,
        format,
        text,
    })
}

/// The ShExC of a schema with a numeric bound that ShExJ would change. The next open of the
/// store reads this copy instead of the original, so it must have the same bounds.
fn exact_shexc(schema: &Schema) -> Result<String> {
    let text = schema.to_shexc();
    let back = Schema::parse_shexc(&text, None);
    let same = back.is_ok_and(|back| {
        let (a, b) = (schema.numeric_bounds(), back.numeric_bounds());
        a.len() == b.len()
            && a.iter()
                .zip(&b)
                .all(|((facet, x), (other, y))| facet == other && x.same_bound(y))
            && back.to_shexc() == text
    });
    anyhow::ensure!(
        same,
        "schema: a numeric facet bound does not survive the copy of the schema in the database; give the schema as ShExC or ShExJ without imports"
    );
    Ok(text)
}

/// Combine the published declarations before structural checks so references can run
/// in either direction. The ordinary compiler checks shape and triple label uniqueness.
fn compose(file: Option<&Schema>, graph: Option<Schema>) -> Result<Schema> {
    match (file, graph) {
        (Some(file), Some(mut graph)) => {
            anyhow::ensure!(
                file.start.is_none() || graph.start.is_none(),
                "schema: the file and the schema graphs both define START"
            );
            let mut merged = file.clone();
            if merged.start.is_none() {
                merged.start = graph.start.take();
            }
            merged.start_acts.append(&mut graph.start_acts);
            merged.shapes.append(&mut graph.shapes);
            Ok(merged)
        }
        (Some(file), None) => Ok(file.clone()),
        (None, Some(graph)) => Ok(graph),
        (None, None) => bail!("schema: no schema source"),
    }
}

fn compile_schema(schema: &Schema, source: Option<SchemaCopy>) -> Result<Loaded> {
    if let Some(d) = schema
        .shapes
        .iter()
        .find(|d| matches!(d.expr, crate::ShapeExpr::External))
    {
        bail!("schema: the EXTERNAL shape {} has no definition", d.label);
    }
    let checked = crate::check::check(schema).map_err(|e| anyhow!("schema: {e}"))?;
    let compiled = crate::compile::compile(schema, &checked).map_err(|e| anyhow!("schema: {e}"))?;
    Ok(Loaded {
        compiled,
        shape_count: schema.shapes.len(),
        source,
    })
}

/// Materialize only the configured ShExR graphs. Bound the rows and the decoded
/// lexical data, including repeated quads, before retaining them in the graph.
fn graphs_of(snap: &Snapshot, graphs: &[String], opts: &WriteOptions) -> Result<oxrdf::Graph> {
    use sparkles_core::index::Perm;
    use sparkles_core::store::Chunk;
    let mut g = oxrdf::Graph::new();
    let mut rows = 0;
    let mut bytes = 0usize;
    for iri in graphs {
        opts.check()?;
        let Some(id) = snap.lookup_iri(iri) else {
            continue;
        };
        snap.scan_checked(
            Perm::Gspo,
            &[id.0],
            || opts.check(),
            |c| {
                let mut add = |k: &sparkles_core::index::Key| -> sparkles_core::Result<()> {
                    opts.check()?;
                    rows += 1;
                    if rows > MAX_SCHEMA_GRAPH_TRIPLES {
                        return Err(sparkles_core::Error::invalid(format!(
                            "schema graphs exceed the limit of {MAX_SCHEMA_GRAPH_TRIPLES} triples"
                        )));
                    }
                    let q = snap.quad_to_terms(&Perm::Gspo.to_quad(k)).ok_or_else(|| {
                        sparkles_core::Error::invalid("cannot decode schema graph triple")
                    })?;
                    let s = match &q.subject {
                        oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str(),
                        oxrdf::NamedOrBlankNode::BlankNode(n) => n.as_str(),
                    };
                    bytes = bytes
                        .saturating_add(s.len())
                        .saturating_add(q.predicate.as_str().len())
                        .saturating_add(sparkles_core::explain::term_bytes(&q.object));
                    if bytes > MAX_SCHEMA_BYTES {
                        return Err(sparkles_core::Error::invalid(format!(
                            "schema graphs exceed the limit of {MAX_SCHEMA_BYTES} term bytes"
                        )));
                    }
                    g.insert(&oxrdf::Triple::from(q));
                    Ok(())
                };
                match c {
                    Chunk::Block(b, s, e) => {
                        for i in s..e {
                            add(&b.key(i))?;
                        }
                    }
                    Chunk::Row(k) => add(&k)?,
                }
                Ok(true)
            },
        )?;
    }
    Ok(g)
}

fn schema_from_graphs(
    cfg: &ShexValidationConfig,
    snap: &Snapshot,
    opts: &WriteOptions,
) -> Result<Schema> {
    let g = graphs_of(snap, cfg.schema_graphs(), opts)?;
    if g.is_empty() {
        bail!(
            "schema: the schema graphs {} hold no triples",
            cfg.schema_graphs()
                .iter()
                .map(|g| format!("<{g}>"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let mut schema = crate::shexr::from_graph(&g, cfg.schema.base.as_deref())
        .map_err(|e| anyhow!("schema: {e}"))?;
    if !schema.imports.is_empty() {
        bail!("schema: a schema in graphs cannot import other schemas");
    }
    schema.prefixes = cfg
        .schema
        .prefixes
        .iter()
        .map(|(p, ns)| (p.clone(), ns.clone()))
        .collect();
    Ok(schema)
}

fn load(cfg: &ShexValidationConfig, snap: &Snapshot, source: Option<SchemaCopy>) -> Result<Loaded> {
    let graph = cfg
        .schema
        .graphs
        .as_ref()
        .map(|_| schema_from_graphs(cfg, snap, &WriteOptions::default()))
        .transpose()?;
    let schema = compose_config(cfg, source.as_ref().map(|s| &s.schema), graph)?;
    compile_schema(&schema, source)
}

fn compose_config(
    cfg: &ShexValidationConfig,
    file: Option<&Schema>,
    graph: Option<Schema>,
) -> Result<Schema> {
    let mut schema = compose(file, graph)?;
    // The shape map sees declared file prefixes plus configured map prefixes.
    for (p, ns) in &cfg.schema.prefixes {
        if let Some((_, old)) = schema.prefixes.iter().find(|(name, _)| name == p) {
            anyhow::ensure!(old == ns, "schema: conflicting prefix {p:?}");
        } else {
            schema.prefixes.push((p.clone(), ns.clone()));
        }
    }
    Ok(schema)
}

/// Load the copy of the schema a configuration names. The copy already holds its imports.
fn load_copy(cfg: &ShexValidationConfig, root: &Path) -> Result<SchemaCopy> {
    let file = cfg.schema.file.as_deref().unwrap_or_default();
    let format = match file {
        SHEX_SCHEMA_SHEXC_FILE => "shexc",
        SHEX_SCHEMA_SHEXJ_FILE => "shexj",
        _ => bail!(
            "schema.file must be {SHEX_SCHEMA_SHEXC_FILE} or {SHEX_SCHEMA_SHEXJ_FILE} (the copy in the database), not {file:?}"
        ),
    };
    let text = read_schema_file(&root.join(file)).with_context(|| format!("reading {file}"))?;
    match cfg.schema.copy_sha256.as_deref() {
        Some(expected) if sha256_hex(text.as_bytes()) != expected => bail!(
            "schema.copySha256 does not match {file}; restore the configured copy or set the schema again"
        ),
        None if cfg.format >= 3 => bail!(
            "schema.copySha256 is required for a copied schema in validation.json format {}",
            cfg.format
        ),
        _ => {}
    }
    let src = SchemaSource {
        format: Some(format.into()),
        ..cfg.schema.clone()
    };
    source(text, &src, &NoImports)
}

/// Parse a configuration's shape map against the schema: labels it does not define,
/// START without a start shape, and SPARQL selectors (which every validated write would
/// run) are errors.
fn parse_map(src: &MapSource, schema: &CompiledSchema) -> Result<ShapeMap> {
    let map = match src {
        MapSource::Compact(s) => ShapeMap::parse(s, schema.prefixes(), schema.base()),
        MapSource::Json(v) => ShapeMap::from_json(&serde_json::to_string(v)?),
    }
    .map_err(|e| anyhow!("shapeMap: {e}"))?;
    if map.0.is_empty() {
        bail!("shapeMap: the shape map has no associations");
    }
    for a in &map.0 {
        if matches!(a.node, NodeSelector::Sparql(_)) {
            bail!(
                "shapeMap: SPARQL node selectors are not allowed in write-time validation; use {{FOCUS p o}} selectors or nodes"
            );
        }
        crate::shapemap::label_kind(schema, &a.shape).map_err(|e| anyhow!("shapeMap: {e}"))?;
    }
    Ok(map)
}

// ------------------------------------------------------------ configuration ------

/// The ShEx configuration of a database, if `validation.json` is one (`None` without a
/// file; an error for a SHACL configuration or one that does not parse).
pub fn read_config(root: &Path) -> Result<Option<ShexValidationConfig>> {
    Ok(read_config_hashed(root)?.map(|(c, _)| c))
}

/// [`read_config`], and the SHA-256 of the file.
fn read_config_hashed(root: &Path) -> Result<Option<(ShexValidationConfig, String)>> {
    generic::read_config_hashed(root, |path, bytes| {
        let raw = serde_json::from_slice(bytes).with_context(|| format!("{}", path.display()))?;
        sparkles_core::formats::check_settings(CONFIG_FILE, &raw)?;
        let cfg: ShexValidationConfig = serde_json::from_value(raw)?;
        cfg.check()?;
        if cfg.schema.graphs.is_some() && cfg.schema.file.is_some() {
            anyhow::ensure!(
                cfg.format == COMPOSED_CONFIG_FORMAT,
                "a graph and file schema requires format {COMPOSED_CONFIG_FORMAT}"
            );
        }
        Ok(cfg)
    })
}

/// Validate a staged ShEx configuration, its copied schema, and its shape map from `dir`
/// without mutating any live store, constructing the candidate [`ShexGuard`] before live
/// settings files are replaced (spec F10 §4.6; P1-4).
pub fn validate_staged(dir: &Path, snap: &Arc<Snapshot>) -> Result<Option<Arc<ShexGuard>>> {
    let Some((cfg, hash)) = read_config_hashed(dir)? else {
        return Ok(None);
    };
    if cfg.mode == GuardMode::Off {
        return Ok(None);
    }
    let legacy_copy = cfg.schema.graphs.is_none() && cfg.schema.copy_sha256.is_none();
    let source = cfg
        .schema
        .file
        .as_ref()
        .map(|_| load_copy(&cfg, dir))
        .transpose()?;
    let loaded = load(&cfg, snap, source)?;
    let map = parse_map(&cfg.shape_map, &loaded.compiled)?;
    let g = Arc::new(ShexGuard::new(
        cfg,
        loaded,
        map,
        Some((dir.to_path_buf(), hash)),
    )?);
    if legacy_copy {
        let model = g.model();
        g.validate_baseline(&model, snap)?;
    }
    Ok(Some(g))
}

/// Install the guard of a persistent store from its ShEx `validation.json` (after
/// [`Store::open`]): the schema is read from its copy in the database, without
/// resolving anything. Without a configuration nothing happens. A configuration that
/// cannot be loaded is an error, and the store keeps refusing writes (fail closed).
pub fn install(store: &Store) -> Result<Option<Arc<ShexGuard>>> {
    let Some(root) = store.root() else {
        return Ok(None);
    };
    let enabled_config = || -> Result<_> {
        let Some((cfg, hash)) = read_config_hashed(root)? else {
            return Ok(None);
        };
        if cfg.mode == GuardMode::Off {
            store.set_guard_required(false);
            return Ok(None);
        }
        Ok(Some((cfg, hash)))
    };
    // Missing or disabled validation needs no cold ranges. Recheck the
    // settings after releasing the writer to pin the head.
    {
        let _settings = store.guard_settings_lock()?;
        if enabled_config()?.is_none() {
            return Ok(None);
        }
    }
    let txn = store.guard_config_writer()?;
    let Some((cfg, hash)) = enabled_config()? else {
        return Ok(None);
    };
    let snap = Arc::new(txn.view());
    let legacy_copy = cfg.schema.graphs.is_none() && cfg.schema.copy_sha256.is_none();
    let source = cfg
        .schema
        .file
        .as_ref()
        .map(|_| load_copy(&cfg, root))
        .transpose()?;
    let loaded = load(&cfg, &snap, source)?;
    let map = parse_map(&cfg.shape_map, &loaded.compiled)?;
    let g = Arc::new(ShexGuard::new(
        cfg,
        loaded,
        map,
        Some((root.to_path_buf(), hash.clone())),
    )?);
    // the state of the head, when the status file records it for this configuration
    // The transaction already owns the writer. Read metadata for its exact
    // committed view without reentering Store::head_commit's writer lock.
    let head = snap.commit;
    let head_commit = store
        .commit(head)
        .context("cannot install ShEx validation: current commit metadata is unavailable")?;
    if legacy_copy {
        // Format 2 has only the original source's informational hash, which may
        // legitimately differ from a converted or import-closed copy. Establish the
        // current copy's state without trusting either persisted baseline or typing.
        let model = g.model();
        let (summary, typing) = g.validate_baseline(&model, &snap)?;
        g.inner.set_exact(Some(Exact {
            commit: head,
            nonconformant: summary.blocking,
            total: summary.total,
        }));
        g.inner
            .set_baseline(Some(generic::baseline_of(&summary, head)));
        if model.keeps_typing() {
            let engine = g.inner.engine();
            *engine.typing.lock() =
                HeadTyping::try_new(&engine.typing_memory, head, snap.generation.uid, typing)
                    .map(Arc::new);
        }
    } else if let Some(b) = StatusFile::read(root, head, &hash) {
        g.inner.set_exact(Some(Exact {
            commit: head,
            nonconformant: b.blocking,
            total: b.total,
        }));
        g.inner
            .engine()
            .associations
            .store(b.total, Ordering::Relaxed);
        g.inner.set_baseline(Some(b));
        // the typing of the head, when the last close kept it
        let model = g.model();
        g.inner
            .engine()
            .restore_typing(&snap, &head_commit, g.inner.persist(), &model);
    }
    // what a crash left of a record that was turned off
    sparkles_core::guard::quality::remove_unused(Some(root), g.recorded());
    g.attach_quality(None, Some(root), head);
    store.set_guard(Some(g.clone()));
    store.set_guard_required(true);
    drop(txn);
    Ok(Some(g))
}

/// The configuration that verifies a reused schema copy. The copy is trusted only as
/// the stored `validation.json` describes it, so its format and `copySha256` come from
/// the stored file and the caller's values for them are ignored. A stored format 2
/// copy without a digest is accepted as installation accepts it, and the new
/// configuration then records the digest of that copy.
fn stored_copy_check(cfg: &ShexValidationConfig, root: &Path) -> Result<ShexValidationConfig> {
    let stored = read_config_hashed(root)?
        .map(|(c, _)| c)
        .filter(|c| c.schema.file.is_some())
        .context("schema: the database keeps no schema copy to reuse; give the schema inline")?;
    if stored.schema.file != cfg.schema.file {
        bail!(
            "schema.file must name the stored copy {:?}, not {:?}",
            stored.schema.file.as_deref().unwrap_or_default(),
            cfg.schema.file.as_deref().unwrap_or_default()
        );
    }
    let mut check = cfg.clone();
    check.format = stored.format;
    check.schema.copy_sha256 = stored.schema.copy_sha256;
    Ok(check)
}

/// The outcome of [`set_config`].
pub enum SetOutcome {
    /// installed; the validation of the current state
    Installed(Arc<ShexGuard>, ValidationSummary),
    /// `reject` was refused: the current state has nonconformant associations
    NotConforming(ValidationSummary),
    /// validation is off
    Removed,
}

/// Set (or with `None` / mode `off`, remove) the write-time ShEx validation of a store.
/// The schema is parsed from `cfg.schema.inline` (or, without it, read from the copy an
/// earlier configuration left in the database and verified against the stored
/// configuration's copy digest), its imports resolved through
/// `resolver` and checked, and copied into the database with the configuration. Runs
/// under the writer lock: the current state is validated with the new configuration,
/// and `reject` is refused when an association does not conform, so no write can commit
/// between the check and the switch.
pub fn set_config(
    store: &Store,
    cfg: Option<ShexValidationConfig>,
    resolver: &dyn Resolver,
) -> Result<SetOutcome> {
    set_config_with(store, cfg, resolver, |_| {})
}

/// [`set_config`] that hands the guard to `installed` while it is published. An error after
/// that says that the configuration may not survive a crash, and the guard stays in force.
#[doc(hidden)]
pub fn set_config_with(
    store: &Store,
    cfg: Option<ShexValidationConfig>,
    resolver: &dyn Resolver,
    installed: impl FnOnce(&Arc<ShexGuard>),
) -> Result<SetOutcome> {
    let root = store.root().map(Path::to_path_buf);
    let Some(cfg) = cfg.filter(|c| c.mode != GuardMode::Off) else {
        let _txn = store.write_as(CommitKind::Transaction);
        generic::remove_guard_config(store, root.as_deref())?;
        return Ok(SetOutcome::Removed);
    };
    let txn = store.guard_config_writer()?;
    let view = Arc::new(txn.view());
    let (mut guard, summary) = prepare(cfg, root.as_deref(), &view, resolver, true)?;
    if guard.rejects_initial(&summary) {
        return Ok(SetOutcome::NotConforming(summary));
    }
    let previous = store.guard();
    let recorded = guard.recorded();
    // a record that is turned on again starts anew, or the configuration is refused
    sparkles_core::guard::quality::clear_unused(root.as_deref(), previous.as_deref(), recorded)?;
    let mut written = None;
    if let Some(r) = &root {
        let mut files = vec![CONFIG_FILE.to_string()];
        if let Some((file, text)) = guard.schema_copy() {
            files.push(file.to_string());
            write_atomic(&r.join(file), text.as_bytes())?;
        }
        let bytes = serde_json::to_vec_pretty(guard.config())?;
        if guard.config().schema.file.is_some() {
            guard.inner.engine_mut().copy = None;
        }
        let hash = sha256_hex(&bytes);
        let status = StatusFile::of(&generic::baseline_of(&summary, view.commit), &hash);
        guard.inner.set_persist(Some((r.clone(), hash)));
        written = Some((r, bytes, files, status));
    }
    let guard = Arc::new(guard);
    let publish = || {
        // the record of another language ends with its configuration, and so does that of
        // one that turns the record off
        sparkles_core::guard::quality::retire_unused(previous.as_deref(), recorded);
        guard.attach_quality(previous.as_deref(), root.as_deref(), view.commit);
        store.set_guard(Some(guard.clone()));
        store.set_guard_required(true);
        installed(&guard);
    };
    match written {
        Some((r, bytes, files, status)) => {
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            sparkles_core::guard::config::install_config(
                r, &bytes, &files, recorded, &status, publish,
            )?;
        }
        None => publish(),
    }
    drop(txn);
    Ok(SetOutcome::Installed(guard, summary))
}

/// Build a guard on a caller-owned writer snapshot without changing the store.
#[doc(hidden)]
pub fn prepare_detached(
    cfg: ShexValidationConfig,
    snap: &Arc<Snapshot>,
    resolver: &dyn Resolver,
    establish: bool,
) -> Result<(Arc<ShexGuard>, ValidationSummary)> {
    anyhow::ensure!(
        cfg.schema.file.is_none(),
        "schema: give the file source inline"
    );
    let (guard, summary) = prepare(cfg, None, snap, resolver, establish)?;
    Ok((Arc::new(guard), summary))
}

fn prepare(
    mut cfg: ShexValidationConfig,
    root: Option<&Path>,
    snap: &Arc<Snapshot>,
    resolver: &dyn Resolver,
    establish: bool,
) -> Result<(ShexGuard, ValidationSummary)> {
    cfg.check()?;
    let file = match cfg.schema.inline.take() {
        Some(text) => {
            let digest = sha256_hex(text.as_bytes());
            if !establish {
                anyhow::ensure!(
                    cfg.schema.copy_sha256.as_deref() == Some(digest.as_str()),
                    "schema.copySha256 does not match the embedded schema copy"
                );
            } else {
                cfg.schema.sha256 = Some(digest);
            }
            Some(source(text, &cfg.schema, resolver)?)
        }
        None if cfg.schema.file.is_some() => {
            let root = root.context("schema: give the schema inline")?;
            Some(load_copy(&stored_copy_check(&cfg, root)?, root)?)
        }
        None => None,
    };
    let loaded = load(&cfg, snap, file)?;
    let map = parse_map(&cfg.shape_map, &loaded.compiled)?;
    cfg.format = if cfg.schema.graphs.is_some() && loaded.source.is_some() {
        COMPOSED_CONFIG_FORMAT
    } else {
        CONFIG_FORMAT
    };
    if establish {
        cfg.updated = Some(sparkles_core::guard::config::now_rfc3339());
    }
    cfg.schema.copy_sha256 = loaded
        .source
        .as_ref()
        .map(|source| sha256_hex(source.text.as_bytes()));
    let copy = loaded.source.as_ref().map(|source| {
        cfg.schema.file = Some(source.file.to_string());
        cfg.schema.format = Some(source.format.to_string());
        if source.file == SHEX_SCHEMA_SHEXJ_FILE {
            for (prefix, iri) in &source.schema.prefixes {
                cfg.schema.prefixes.insert(prefix.clone(), iri.clone());
            }
            if cfg.schema.base.is_none() {
                cfg.schema.base = source.schema.base.clone();
            }
        }
        source.text.clone()
    });
    let mut guard = ShexGuard::new(cfg, loaded, map, None)?;
    guard.inner.engine_mut().copy = copy;
    let summary = if establish {
        let model = guard.model();
        let (summary, typing) = guard.validate_baseline(&model, snap)?;
        let head = snap.commit;
        guard.inner.set_exact(Some(Exact {
            commit: head,
            nonconformant: summary.blocking,
            total: summary.total,
        }));
        guard
            .inner
            .set_baseline(Some(generic::baseline_of(&summary, head)));
        if model.keeps_typing() {
            let engine = guard.inner.engine();
            *engine.typing.lock() =
                HeadTyping::try_new(&engine.typing_memory, head, snap.generation.uid, typing)
                    .map(Arc::new);
        }
        summary
    } else {
        ValidationSummary::empty(
            GuardStatus::Skipped,
            guard.config().mode,
            Severity::Violation,
        )
    };
    Ok((guard, summary))
}

impl ShexGuard {
    /// Promote a detached guard under the drained store writer, after its standalone
    /// configuration has been published. Move its typing without copying the cache.
    #[doc(hidden)]
    pub fn retain_persistent(
        &self,
        root: &Path,
        hash: String,
        head: u64,
    ) -> (Arc<Self>, Option<StatusFile>) {
        let eng = self.inner.engine();
        let engine = ShexEngine {
            cfg: eng.cfg.clone(),
            typing: Mutex::new(eng.typing.lock().take()),
            typing_memory: eng.typing_memory.clone(),
            saved: Mutex::new(None),
            associations: AtomicU64::new(eng.associations.load(Ordering::Relaxed)),
            warnings: Mutex::new(eng.warnings.lock().clone()),
            copy: None,
            graph_file: eng.graph_file.clone(),
            graph_dirty: AtomicBool::new(eng.graph_dirty.load(Ordering::Relaxed)),
        };
        let (inner, status) = self.inner.retain_persistent(engine, root, hash, head);
        (Arc::new(Self { inner }), status)
    }

    /// Discard a candidate's state when a different guard refused it.
    #[doc(hidden)]
    pub fn discard_pending(&self, seq: u64) {
        self.inner.discard_pending(seq);
    }

    #[doc(hidden)]
    pub fn rejects_initial(&self, summary: &ValidationSummary) -> bool {
        self.inner.rejects_initial(summary)
    }
}

#[cfg(test)]
mod tests;
